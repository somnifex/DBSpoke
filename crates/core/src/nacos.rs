use reqwest::{Method, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::admin_http::pair;
use crate::meilisearch::{Index, Page, Search, SearchClient, SearchPage, validate_limit};
use crate::{Error, ObjectColumn, Result, admin_http as http};

const SERVICE: &str = "Nacos";
const PUBLIC_LABEL: &str = "public";
// 无工作区的独立客户端仍需串行预读和新增，Nacos 2.5.1 对缺失键可能两次都确认成功。
static CREATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Copy, PartialEq, Eq)]
enum Api {
    V1,
    V2,
    V3,
}

impl Api {
    fn parse(version: &str) -> Result<Self> {
        match version {
            "1" => Ok(Self::V1),
            "" | "2" => Ok(Self::V2),
            "3" => Ok(Self::V3),
            _ => Err(invalid("请选择 Nacos 1.x、2.x 或 3.x")),
        }
    }

    fn namespaces(self) -> &'static [&'static str] {
        match self {
            Self::V1 => &["v1", "console", "namespaces"],
            Self::V2 => &["v2", "console", "namespace", "list"],
            Self::V3 => &["v3", "admin", "core", "namespace", "list"],
        }
    }

    fn config(self, list: bool) -> &'static [&'static str] {
        match (self, list) {
            (Self::V1, _) => &["v1", "cs", "configs"],
            (Self::V2, false) => &["v2", "cs", "config"],
            (Self::V2, true) => &["v2", "cs", "config", "searchDetail"],
            (Self::V3, false) => &["v3", "admin", "cs", "config"],
            (Self::V3, true) => &["v3", "admin", "cs", "config", "list"],
        }
    }

    fn group(self) -> &'static str {
        if self == Self::V3 {
            "groupName"
        } else {
            "group"
        }
    }

    fn namespace(self, list: bool) -> &'static str {
        match (self, list) {
            (Self::V1, _) | (Self::V2, true) => "tenant",
            _ => "namespaceId",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Token {
    access_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Namespace {
    #[serde(default)]
    namespace: String,
    #[serde(default)]
    namespace_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigPage {
    total_count: u64,
    page_items: Vec<Value>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    #[serde(default)]
    data_id: String,
    #[serde(default, alias = "groupName")]
    group: String,
    content: String,
    #[serde(default, rename = "type", deserialize_with = "config_format")]
    format: String,
    #[serde(default)]
    app_name: Option<String>,
    #[serde(default)]
    desc: Option<String>,
    #[serde(default)]
    md5: Option<String>,
}

fn config_format<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<String, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.unwrap_or_default())
}

pub(crate) fn validate_version(value: &str) -> Result<()> {
    Api::parse(value).map(|_| ())
}

impl SearchClient {
    async fn nacos_token(&self, api: Api) -> Result<Option<Zeroizing<String>>> {
        let (user, password) = self.service_credentials();
        if user.is_empty() {
            if !password.is_empty() {
                return Err(invalid("Nacos 密码需要对应用户名"));
            }
            return Ok(None);
        }
        let paths: &[&[&str]] = match api {
            Api::V3 => &[&["v3", "auth", "user", "login"]],
            _ => &[&["v1", "auth", "users", "login"], &["v1", "auth", "login"]],
        };
        for (attempt, path) in paths.iter().enumerate() {
            let request = self
                .raw_request(Method::POST, path)?
                .query(&[("username", user)]);
            let response = http::form(request, &[pair("password", password)])
                .send()
                .await
                .map_err(|_| Error::ConnectionLost)?;
            if attempt + 1 < paths.len() && matches!(response.status().as_u16(), 404 | 405) {
                continue;
            }
            if !response.status().is_success() {
                return Err(invalid("Nacos 登录失败，请核对凭据与接口版本"));
            }
            let token: Token = http::json(response, false).await?;
            if !token.access_token.is_empty() {
                return Ok(Some(Zeroizing::new(token.access_token)));
            }
            break;
        }
        Err(invalid("Nacos 登录响应缺少访问令牌"))
    }

    fn nacos_request(
        &self,
        method: Method,
        path: &[&str],
        token: Option<&str>,
    ) -> Result<RequestBuilder> {
        let request = self.raw_request(method, path)?;
        Ok(match token {
            Some(token) => request.query(&[("accessToken", token)]),
            None => request,
        })
    }

    pub(crate) async fn nacos_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let api = Api::parse(&self.database)?;
        let token = self.nacos_token(api).await?;
        let request = self.nacos_request(
            Method::GET,
            api.namespaces(),
            token.as_ref().map(|value| value.as_str()),
        )?;
        let response = request.send().await.map_err(|_| Error::ConnectionLost)?;
        if api == Api::V3 && token.is_some() && response.status() == StatusCode::FORBIDDEN {
            return Err(invalid(
                "Nacos 已登录，但命名空间目录访问被拒绝。请联系管理员核对 /v3/admin/core/namespace 的读取权限（r）。配置读取和写入权限需单独配置",
            ));
        }
        let payload =
            envelope(http::json(http::check_status(response, SERVICE, false)?, false).await?)?;
        let namespaces: Vec<Namespace> = http::value(payload, SERVICE)?;
        let mut ids: Vec<_> = namespaces
            .into_iter()
            .map(|ns| match (ns.namespace_id, ns.namespace) {
                (id, _) if !id.is_empty() => id,
                (_, id) if !id.is_empty() => id,
                _ => PUBLIC_LABEL.into(),
            })
            .collect();
        ids.sort_unstable();
        ids.dedup();
        Ok(Page {
            total: ids.len() as u64,
            results: ids
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .map(index)
                .collect(),
            offset,
            limit,
        })
    }

    pub(crate) fn nacos_structure(&self, name: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        check_id(name)?;
        let columns = [
            "dataId", "group", "content", "type", "appName", "desc", "md5",
        ]
        .into_iter()
        .map(|name| ObjectColumn {
            name: name.into(),
            declared_type: "文本".into(),
        })
        .collect();
        Ok((index(name.into()), columns))
    }

    pub(crate) async fn nacos_search(&self, namespace: &str, search: Search) -> Result<SearchPage> {
        check_id(namespace)?;
        validate_limit(search.limit)?;
        if !search.offset.is_multiple_of(search.limit) || search.fields.is_some() {
            return Err(invalid("请按 Nacos 页边界分页"));
        }
        let api = Api::parse(&self.database)?;
        let token = self.nacos_token(api).await?;
        let group = match &search.filter {
            None => "",
            Some(Value::String(group)) => group.trim(),
            _ => return Err(invalid("请输入 Nacos 配置组名称")),
        };
        let mut params = vec![
            pair("search", "blur"),
            pair("dataId", search.text.trim()),
            pair(api.group(), group),
            pair(api.namespace(true), namespace_value(namespace)),
            pair("appName", ""),
            pair("pageNo", search.offset / search.limit + 1),
            pair("pageSize", search.limit),
        ];
        if api != Api::V1 {
            params.push(pair(
                if api == Api::V2 {
                    "config_detail"
                } else {
                    "configDetail"
                },
                "",
            ));
        }
        let request = self
            .nacos_request(
                Method::GET,
                api.config(true),
                token.as_ref().map(|value| value.as_str()),
            )?
            .query(&params);
        let payload =
            envelope(http::json(http::response(request, SERVICE, false).await?, false).await?)?;
        let page: ConfigPage = http::value(payload, SERVICE)?;
        let hits = page
            .page_items
            .into_iter()
            .map(|item| {
                // Nacos 3 lists only metadata. The workbench loads details on demand.
                if api == Api::V3 {
                    return Ok(serde_json::json!({
                        "dataId": item["dataId"], "group": item["groupName"],
                        "type": item["type"], "appName": item["appName"], "md5": item["md5"]
                    }));
                }
                to_value(http::value(item, SERVICE)?)
            })
            .collect::<Result<_>>()?;
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: page.total_count,
        })
    }

    pub(crate) async fn nacos_document(&self, namespace: &str, identity: &str) -> Result<Value> {
        let (group, id) = identity
            .split_once('/')
            .unwrap_or(("DEFAULT_GROUP", identity));
        let api = Api::parse(&self.database)?;
        let token = self.nacos_token(api).await?;
        to_value(
            self.nacos_detail(
                api,
                token.as_ref().map(|value| value.as_str()),
                namespace,
                group,
                id,
            )
            .await?
            .ok_or_else(|| invalid("配置不存在，请刷新列表"))?,
        )
    }

    async fn nacos_detail(
        &self,
        api: Api,
        token: Option<&str>,
        namespace: &str,
        group: &str,
        id: &str,
    ) -> Result<Option<Config>> {
        // V2's content endpoint is cached and omits the description and app name.
        let detail = if api == Api::V2 { Api::V1 } else { api };
        let mut params = keys(detail, namespace, group, id)?;
        if detail == Api::V1 {
            params.push(pair("show", "all"));
        }
        let request = self
            .nacos_request(Method::GET, detail.config(false), token)?
            .query(&params);
        let response = request.send().await.map_err(|_| Error::ConnectionLost)?;
        if detail == Api::V3 && response.status() == StatusCode::NOT_FOUND {
            let error: Value = http::json(response, false).await?;
            if error["code"] == 20004 {
                return Ok(None);
            }
            return Err(invalid("Nacos 配置详情接口不可用"));
        }
        let response = http::check_status(response, SERVICE, false)?;
        // show=all returns HTTP 200 with an empty JSON body for a missing key.
        if detail == Api::V1
            && response.status() == StatusCode::OK
            && response.content_length() == Some(0)
            && response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("application/json"))
        {
            return Ok(None);
        }
        let payload = envelope(http::json(response, false).await?)?;
        let config: Config = http::value(payload, SERVICE)?;
        if config.data_id != id || config.group != group {
            return Err(invalid("Nacos 返回的配置标识与请求不一致"));
        }
        Ok(Some(config))
    }

    pub(crate) async fn nacos_edit(
        &self,
        namespace: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let original: Option<Config> = original
            .cloned()
            .map(|value| http::value(value, SERVICE))
            .transpose()?;
        let replacement: Option<Config> = replacement
            .map(|value| http::value(value, SERVICE))
            .transpose()?;
        let input = original
            .as_ref()
            .or(replacement.as_ref())
            .ok_or_else(|| invalid("请输入 Nacos 配置"))?;
        let api = Api::parse(&self.database)?;
        let mut params = keys(api, namespace, &input.group, &input.data_id)?;
        let token = self.nacos_token(api).await?;
        let token = token.as_ref().map(|value| value.as_str());
        if replacement
            .as_ref()
            .is_some_and(|next| next.data_id != input.data_id || next.group != input.group)
        {
            return Err(invalid("修改须保留原配置组与 Data ID"));
        }
        // 不同连接和 API 版本可能操作同一份配置。保护原值核对到写入回执的整个区间。
        let _write_guard = if let Some(workspace) = &self.workspace {
            let endpoint = self.service_endpoint().as_str().trim_end_matches('/');
            let key = serde_json::to_string(&(
                endpoint,
                namespace_value(namespace),
                &input.group,
                &input.data_id,
            ))?;
            Some(crate::store::lock_write(
                workspace,
                "nacos-locks",
                &key,
                "此 Nacos 配置正在另一个窗口中提交，本次未写入。请等提交结束后重新读取。",
            )?)
        } else {
            None
        };
        let _create_guard = if self.workspace.is_none() && original.is_none() {
            Some(CREATE_LOCK.lock().await)
        } else {
            None
        };
        let current = self
            .nacos_detail(api, token, namespace, &input.group, &input.data_id)
            .await?;
        if original.is_none() && current.is_some() {
            return Err(invalid("同名配置已存在，请打开原配置编辑"));
        }
        if current != original {
            return Err(invalid("配置已变更，请重新读取"));
        }
        let request = if let Some(next) = replacement {
            params.push(pair("content", next.content));
            for (name, value) in [
                ("type", Some(next.format)),
                ("appName", next.app_name),
                ("desc", next.desc),
            ] {
                if let Some(value) = value {
                    params.push(pair(name, value));
                }
            }
            // Ask CAS to reject an existing digest even on the create path.
            let expected = match current.as_ref() {
                None => "dbspoke-create-only",
                Some(config) => config
                    .md5
                    .as_deref()
                    .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                    .ok_or_else(|| invalid("缺少有效的配置版本，请重新读取"))?,
            };
            http::form(
                self.nacos_request(Method::POST, api.config(false), token)?
                    .header("casMd5", expected),
                &params,
            )
        } else {
            self.nacos_request(Method::DELETE, api.config(false), token)?
                .query(&params)
        };
        let response = request
            .send()
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        if response.status() == StatusCode::INTERNAL_SERVER_ERROR {
            let error: Value = http::json(response, true).await?;
            if error["code"] == 20005 {
                return Err(invalid("配置已变更，请重新读取"));
            }
            return Err(Error::SearchWriteUnknown);
        }
        let data = envelope(http::json(http::check_status(response, SERVICE, true)?, true).await?)?;
        if data == Value::Bool(true) {
            Ok(())
        } else if data == Value::Bool(false) {
            Err(invalid("Nacos 拒绝配置变更，请重新读取"))
        } else {
            Err(Error::SearchWriteUnknown)
        }
    }
}

fn index(uid: String) -> Index {
    Index {
        uid,
        primary_key: Some("dataId".into()),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn keys(api: Api, namespace: &str, group: &str, id: &str) -> Result<Vec<(String, String)>> {
    check_id(namespace)?;
    check_id(group)?;
    check_id(id)?;
    Ok(vec![
        pair("dataId", id),
        pair(api.group(), group),
        pair(api.namespace(false), namespace_value(namespace)),
    ])
}

fn namespace_value(namespace: &str) -> &str {
    if namespace == PUBLIC_LABEL {
        ""
    } else {
        namespace
    }
}

fn check_id(value: &str) -> Result<()> {
    if value.is_empty() || value.trim() != value || value.chars().any(char::is_control) {
        return Err(invalid("请输入有效的 Nacos 命名空间、配置组或 Data ID"));
    }
    Ok(())
}

fn envelope(value: Value) -> Result<Value> {
    if let Some(code) = value.get("code").and_then(Value::as_i64) {
        // 1.x 的 RestResult 使用 200，2.x/3.x 的 OpenAPI 使用 0。
        if !matches!(code, 0 | 200) {
            return Err(invalid(format!("Nacos 拒绝请求（错误码 {code}）")));
        }
        return Ok(value.get("data").cloned().unwrap_or_default());
    }
    Ok(value.get("data").cloned().unwrap_or(value))
}

fn to_value(value: Config) -> Result<Value> {
    serde_json::to_value(value).map_err(|_| invalid("无法显示 Nacos 配置"))
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
