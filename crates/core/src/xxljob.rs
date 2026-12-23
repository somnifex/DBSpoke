use reqwest::{
    Method,
    header::{COOKIE, HeaderValue, SET_COOKIE},
};
use serde::Deserialize;
use serde_json::Value;

use crate::admin_http::{self as http, pair};
use crate::meilisearch::{
    Index, Page, Search, SearchClient, SearchEngine, SearchPage, validate_limit,
};
use crate::{Error, ObjectColumn, Result};

const SERVICE: &str = "XXL-JOB";
const EXECUTORS: &str = "执行器";
const LOGS: &str = "执行日志";
const JOBS: &str = "任务";
const JOB_FIELDS: &[&str] = &[
    "jobDesc",
    "name",
    "author",
    "alarmEmail",
    "scheduleType",
    "scheduleConf",
    "misfireStrategy",
    "executorRouteStrategy",
    "executorHandler",
    "executorParam",
    "executorBlockStrategy",
    "executorTimeout",
    "executorFailRetryCount",
    "glueType",
    "glueSource",
    "glueRemark",
    "childJobId",
];
const GROUP_FIELDS: &[&str] = &["appname", "title", "name", "addressType", "addressList"];

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobAction {
    Start,
    Stop,
    Trigger,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Api {
    Classic,
    Sso,
    Modern,
    Renamed,
}

impl Api {
    fn parse(value: &str) -> Result<Self> {
        match value {
            "" | "2" => Ok(Self::Classic),
            "3.2" => Ok(Self::Sso),
            "3.3" => Ok(Self::Modern),
            "3.5" => Ok(Self::Renamed),
            _ => Err(invalid("请选择适用的 XXL-JOB API 版本")),
        }
    }
    fn modern(self) -> bool {
        matches!(self, Self::Modern | Self::Renamed)
    }
    fn name(self, old: &'static str) -> &'static str {
        if self == Self::Renamed { "name" } else { old }
    }
    fn id_key(self) -> &'static str {
        if self.modern() { "ids[]" } else { "id" }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AdminPage {
    #[serde(default)]
    total: Option<u64>,
    #[serde(default)]
    records_total: Option<u64>,
    #[serde(default)]
    records_filtered: Option<u64>,
    data: Vec<Value>,
}

pub(crate) fn validate_version(value: &str) -> Result<()> {
    Api::parse(value).map(|_| ())
}

pub(crate) fn parse_group(value: &str) -> Result<Option<i32>> {
    if value.is_empty() {
        return Ok(None);
    }
    value
        .parse::<i32>()
        .ok()
        .filter(|id| *id > 0 && id.to_string() == value)
        .map(Some)
        .ok_or_else(|| invalid("请输入有效的 XXL-JOB 执行器组 ID"))
}

impl SearchClient {
    fn xxl_sections(&self) -> &'static [&'static str] {
        if self.namespace.is_empty() {
            &[EXECUTORS, JOBS, LOGS]
        } else {
            &[JOBS, LOGS]
        }
    }

    fn check_job_group(&self, row: &Value) -> Result<()> {
        if let Some(group) = parse_group(&self.namespace)?
            && row.get("jobGroup").and_then(Value::as_i64) != Some(i64::from(group))
        {
            return Err(invalid("记录与连接指定的 XXL-JOB 执行器组不匹配"));
        }
        Ok(())
    }

    async fn xxl_session(&self, api: Api) -> Result<HeaderValue> {
        let (user, password) = self.service_credentials();
        if user.is_empty() {
            return Err(invalid("请输入 XXL-JOB 管理账号"));
        }
        let path: &[&str] = if api == Api::Classic {
            &["login"]
        } else {
            &["auth", "doLogin"]
        };
        let request = http::form(
            self.raw_request(Method::POST, path)?,
            &[pair("userName", user), pair("password", password)],
        );
        let response = http::response(request, SERVICE, false).await?;
        let cookies: Vec<_> = response
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|value| {
                let (cookie, _) = value
                    .to_str()
                    .ok()?
                    .split_once(';')
                    .unwrap_or((value.to_str().ok()?, ""));
                let (name, token) = cookie.split_once('=')?;
                (!token.is_empty()
                    && matches!(
                        name,
                        "XXL_JOB_LOGIN_IDENTITY" | "xxl_job_login_token" | "JSESSIONID"
                    ))
                .then(|| cookie.to_owned())
            })
            .collect();
        let result: Value = http::json(response, false).await?;
        if result.get("code").and_then(Value::as_i64) != Some(200) || cookies.is_empty() {
            return Err(invalid("XXL-JOB 登录失败，请核对凭据与接口版本"));
        }
        let mut header =
            HeaderValue::from_str(&cookies.join("; ")).map_err(|_| Error::ConnectionLost)?;
        header.set_sensitive(true);
        Ok(header)
    }

    async fn xxl_call(
        &self,
        cookie: &HeaderValue,
        area: &str,
        action: &str,
        params: &[(String, String)],
        write: bool,
    ) -> Result<Value> {
        let request = self
            .raw_request(Method::POST, &[area, action])?
            .header(COOKIE, cookie.clone());
        let result: Value = http::json(
            http::response(http::form(request, params), SERVICE, write).await?,
            write,
        )
        .await?;
        if let Some(code) = result.get("code").and_then(Value::as_i64) {
            if code != 200 {
                if area == "jobgroup" && action == "remove" && code == 500 {
                    return Err(invalid(
                        "XXL-JOB 拒绝删除执行器组，请检查组内是否仍有任务，以及删除后是否至少保留一个执行器组（错误码 500）",
                    ));
                }
                return Err(invalid(format!("XXL-JOB 拒绝操作（错误码 {code}）")));
            }
            Ok(result
                .get("content")
                .filter(|value| !value.is_null())
                .or_else(|| result.get("data"))
                .cloned()
                .unwrap_or(Value::Null))
        } else if write {
            Err(Error::SearchWriteUnknown)
        } else {
            Ok(result)
        }
    }

    pub(crate) async fn xxl_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let api = Api::parse(&self.database)?;
        let cookie = self.xxl_session(api).await?;
        let sections = self.xxl_sections();
        self.xxl_page(&cookie, api, sections[0], 0, 1, "").await?;
        let results = sections
            .iter()
            .copied()
            .skip(offset as usize)
            .take(limit as usize)
            .map(index)
            .collect();
        Ok(Page {
            results,
            total: sections.len() as u64,
            offset,
            limit,
        })
    }

    pub(crate) fn xxl_structure(&self, name: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        if !self.xxl_sections().contains(&name) {
            return Err(invalid("请选择此连接可用的 XXL-JOB 工作区"));
        }
        let api = Api::parse(&self.database)?;
        let fields = match name {
            EXECUTORS => GROUP_FIELDS,
            JOBS => JOB_FIELDS,
            _ => &[
                "jobGroup",
                "jobId",
                "triggerTime",
                "triggerCode",
                "handleTime",
                "handleCode",
                "handleMsg",
            ],
        };
        let columns = std::iter::once("id")
            .chain(
                ["jobGroup", "triggerStatus"]
                    .into_iter()
                    .filter(|_| name == JOBS),
            )
            .chain(fields.iter().copied())
            .filter(|field| match *field {
                "name" => api == Api::Renamed,
                "jobDesc" | "title" => api != Api::Renamed,
                _ => true,
            })
            .map(|name| ObjectColumn {
                name: name.into(),
                declared_type: "JSON".into(),
            })
            .collect();
        Ok((index(name), columns))
    }

    pub(crate) async fn xxl_agent_structure(
        &self,
        name: &str,
    ) -> Result<(Index, Vec<ObjectColumn>)> {
        let structure = self.xxl_structure(name)?;
        let api = Api::parse(&self.database)?;
        let cookie = self.xxl_session(api).await?;
        self.xxl_page(&cookie, api, name, 0, 1, "").await?;
        Ok(structure)
    }

    async fn xxl_page(
        &self,
        cookie: &HeaderValue,
        api: Api,
        section: &str,
        offset: u32,
        limit: u32,
        text: &str,
    ) -> Result<AdminPage> {
        if !self.xxl_sections().contains(&section) {
            return Err(invalid("请选择此连接可用的 XXL-JOB 工作区"));
        }
        let group = parse_group(&self.namespace)?.unwrap_or(0);
        let mut params = if api.modern() {
            vec![pair("offset", offset), pair("pagesize", limit)]
        } else {
            vec![pair("start", offset), pair("length", limit)]
        };
        match section {
            EXECUTORS => params.extend([pair("appname", ""), pair(api.name("title"), text)]),
            JOBS => params.extend([
                pair("jobGroup", group),
                pair("triggerStatus", -1),
                pair("executorHandler", ""),
                pair("author", ""),
                pair(api.name("jobDesc"), text),
            ]),
            LOGS => {
                let job = if text.is_empty() { 0 } else { parse_id(text)? };
                params.extend([
                    pair("jobGroup", group),
                    pair("jobId", job),
                    pair("logStatus", -1),
                    pair("filterTime", ""),
                ]);
            }
            _ => return Err(invalid("请选择 XXL-JOB 工作区")),
        }
        let page: AdminPage = http::value(
            self.xxl_call(cookie, area(section)?, "pageList", &params, false)
                .await?,
            SERVICE,
        )?;
        for row in &page.data {
            self.check_job_group(row)?;
        }
        Ok(page)
    }

    pub(crate) async fn xxl_search(&self, section: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        if search.filter.is_some() || search.fields.is_some() {
            return Err(invalid("请输入执行器或任务名称，日志可按任务 ID 筛选"));
        }
        let api = Api::parse(&self.database)?;
        let cookie = self.xxl_session(api).await?;
        let page = self
            .xxl_page(
                &cookie,
                api,
                section,
                search.offset,
                search.limit,
                search.text.trim(),
            )
            .await?;
        let estimated_total_hits = page
            .records_filtered
            .or(page.total)
            .or(page.records_total)
            .unwrap_or(page.data.len() as u64);
        Ok(SearchPage {
            hits: page.data,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits,
        })
    }

    pub(crate) async fn xxl_document(&self, section: &str, id: &str) -> Result<Value> {
        area(section)?;
        let id = parse_id(id)?;
        let api = Api::parse(&self.database)?;
        let cookie = self.xxl_session(api).await?;
        self.xxl_record(&cookie, api, section, id).await
    }

    async fn xxl_record(
        &self,
        cookie: &HeaderValue,
        api: Api,
        section: &str,
        id: u64,
    ) -> Result<Value> {
        if !self.xxl_sections().contains(&section) {
            return Err(invalid("请选择此连接可用的 XXL-JOB 工作区"));
        }
        if section == EXECUTORS {
            return self
                .xxl_call(cookie, "jobgroup", "loadById", &[pair("id", id)], false)
                .await
                .and_then(|record| {
                    if record.get("id").and_then(Value::as_u64) == Some(id) {
                        Ok(record)
                    } else {
                        Err(invalid("找不到 XXL-JOB 执行器"))
                    }
                });
        }
        if section == LOGS {
            if !self.namespace.is_empty() {
                self.xxl_find_row(cookie, api, section, id).await?;
            }
            return self
                .xxl_call(
                    cookie,
                    "joblog",
                    "logDetailCat",
                    &[pair("logId", id), pair("fromLineNum", 1)],
                    false,
                )
                .await;
        }
        self.xxl_find_row(cookie, api, section, id).await
    }

    async fn xxl_find_row(
        &self,
        cookie: &HeaderValue,
        api: Api,
        section: &str,
        id: u64,
    ) -> Result<Value> {
        for offset in (0..10_000).step_by(100) {
            let page = self.xxl_page(cookie, api, section, offset, 100, "").await?;
            let count = page.data.len();
            if let Some(row) = page
                .data
                .into_iter()
                .find(|row| row.get("id").and_then(Value::as_u64) == Some(id))
            {
                return Ok(row);
            }
            if count < 100 {
                return Err(invalid(format!("找不到 XXL-JOB {section}")));
            }
        }
        Err(invalid(format!("已达到 XXL-JOB {section}查找上限")))
    }

    pub async fn job_action(
        &self,
        section: &str,
        original: &Value,
        action: JobAction,
    ) -> Result<()> {
        if self.engine() != SearchEngine::Xxljob || section != JOBS {
            return Err(invalid("调度操作只适用于 XXL-JOB 任务"));
        }
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let api = Api::parse(&self.database)?;
        let id = record_id(original)?;
        let cookie = self.xxl_session(api).await?;
        let current = self.xxl_record(&cookie, api, JOBS, id).await?;
        verify_original(JOBS, original, &current)?;
        let (route, params) = match action {
            JobAction::Start => ("start", vec![pair(api.id_key(), id)]),
            JobAction::Stop => ("stop", vec![pair(api.id_key(), id)]),
            JobAction::Trigger => (
                "trigger",
                vec![
                    pair("id", id),
                    pair("executorParam", scalar(&current, "executorParam")?),
                    pair("addressList", ""),
                ],
            ),
        };
        self.xxl_call(&cookie, area(JOBS)?, route, &params, true)
            .await?;
        Ok(())
    }

    pub(crate) async fn xxl_edit(
        &self,
        section: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        if !matches!(section, EXECUTORS | JOBS) || !self.xxl_sections().contains(&section) {
            return Err(invalid("请选择执行器或任务"));
        }
        if let Some(next) = &replacement {
            self.check_job_group(next)?;
        }
        let api = Api::parse(&self.database)?;
        let cookie = self.xxl_session(api).await?;
        let id = original.map(record_id).transpose()?;
        if let (Some(previous), Some(id)) = (original, id) {
            let current = self.xxl_record(&cookie, api, section, id).await?;
            verify_original(section, previous, &current)?;
        }
        let (action, params) = match (id, replacement) {
            (Some(id), None) => (
                if api.modern() { "delete" } else { "remove" },
                vec![pair(api.id_key(), id)],
            ),
            (None, None) => return Err(invalid("请输入调度对象")),
            (id, Some(value)) => mutation(api, section, id, original, &value)?,
        };
        self.xxl_call(&cookie, area(section)?, action, &params, true)
            .await
            .map(|_| ())
    }
}

fn configuration_field<'a>(record: &'a Value, field: &str) -> Option<&'a Value> {
    let value = record.get(field)?;
    // With no registered workers, XXL-JOB 2.4 refreshes the empty list from "" to null.
    if field == "addressList" && record["addressType"] == 0 && value == "" {
        return Some(&Value::Null);
    }
    Some(value)
}

fn verify_original(section: &str, previous: &Value, current: &Value) -> Result<()> {
    let fields = if section == JOBS {
        JOB_FIELDS
    } else {
        GROUP_FIELDS
    };
    if fields
        .iter()
        .any(|field| configuration_field(current, field) != configuration_field(previous, field))
        || (section == JOBS
            && (current.get("jobGroup") != previous.get("jobGroup")
                || current.get("triggerStatus") != previous.get("triggerStatus")))
    {
        return Err(invalid("调度对象已变更，请重新读取"));
    }
    Ok(())
}

fn mutation(
    api: Api,
    section: &str,
    id: Option<u64>,
    original: Option<&Value>,
    value: &Value,
) -> Result<(&'static str, Vec<(String, String)>)> {
    let mut params = Vec::new();
    if value.get("operation").is_some()
        || (section == JOBS
            && value.get("triggerStatus").is_some()
            && value.get("triggerStatus")
                != original.and_then(|record| record.get("triggerStatus")))
    {
        return Err(invalid("请通过任务操作按钮启停调度或触发一次"));
    }
    if let Some(id) = id {
        if record_id(value)? != id {
            return Err(invalid("修改须保留原 XXL-JOB 对象 ID"));
        }
        params.push(pair("id", id));
    }
    if section == JOBS {
        let group = value
            .get("jobGroup")
            .and_then(Value::as_u64)
            .filter(|group| *group > 0)
            .ok_or_else(|| invalid("请输入执行器 ID jobGroup"))?;
        let name = api.name("jobDesc");
        required(value, name)?;
        required(value, "scheduleType")?;
        params.extend([
            pair("jobGroup", group),
            pair(
                "triggerStatus",
                original
                    .and_then(|record| record.get("triggerStatus"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0),
            ),
        ]);
        for &field in JOB_FIELDS
            .iter()
            .filter(|&&field| !matches!(field, "jobDesc" | "name") || field == name)
        {
            params.push(pair(field, scalar(value, field)?));
        }
    } else {
        let name = api.name("title");
        required(value, name)?;
        required(value, "appname")?;
        for &field in GROUP_FIELDS
            .iter()
            .filter(|&&field| !matches!(field, "title" | "name") || field == name)
        {
            params.push(pair(field, scalar(value, field)?));
        }
    }
    let action = match (section, id.is_some(), api.modern()) {
        (_, false, true) => "insert",
        (JOBS, false, false) => "add",
        (EXECUTORS, false, false) => "save",
        _ => "update",
    };
    Ok((action, params))
}

fn required(value: &Value, key: &str) -> Result<()> {
    if scalar(value, key)?.trim().is_empty() {
        Err(invalid(format!("请输入 {key}")))
    } else {
        Ok(())
    }
}

fn scalar(value: &Value, key: &str) -> Result<String> {
    match value.get(key) {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(value)) => Ok(value.clone()),
        Some(Value::Number(value)) => Ok(value.to_string()),
        _ => Err(invalid(format!("{key} 须为文本或数字"))),
    }
}

fn record_id(record: &Value) -> Result<u64> {
    record
        .get("id")
        .and_then(Value::as_u64)
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("XXL-JOB 记录缺少有效 ID"))
}

fn parse_id(text: &str) -> Result<u64> {
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| invalid("请输入有效的 XXL-JOB 对象 ID"))
}

fn area(section: &str) -> Result<&'static str> {
    match section {
        EXECUTORS => Ok("jobgroup"),
        JOBS => Ok("jobinfo"),
        LOGS => Ok("joblog"),
        _ => Err(invalid("请选择执行器、任务或日志")),
    }
}

fn index(name: &str) -> Index {
    Index {
        uid: name.into(),
        primary_key: (name != LOGS).then(|| "id".into()),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meilisearch::Target;
    use serde_json::json;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        time::{Duration, timeout},
    };

    #[test]
    fn empty_auto_registry_refresh_preserves_the_executor_draft() {
        let draft = json!({"addressType":0,"addressList":"","title":"batch"});
        let mut current = draft.clone();
        current["addressList"] = Value::Null;
        verify_original(EXECUTORS, &draft, &current).unwrap();
        current["addressList"] = json!("http://worker:9999");
        assert!(verify_original(EXECUTORS, &draft, &current).is_err());
        current["addressList"] = Value::Null;
        current["addressType"] = json!(1);
        assert!(verify_original(EXECUTORS, &draft, &current).is_err());
        let manual = json!({"addressType":1,"addressList":"","title":"batch"});
        assert!(verify_original(EXECUTORS, &manual, &current).is_err());
    }

    #[test]
    fn versioned_mutations_keep_task_edits_separate_from_actions() {
        for (version, name, title, add, save, key) in [
            ("2", "jobDesc", "title", "add", "save", "id"),
            ("3.2", "jobDesc", "title", "add", "save", "id"),
            ("3.3", "jobDesc", "title", "insert", "insert", "ids[]"),
            ("3.5", "name", "name", "insert", "insert", "ids[]"),
        ] {
            let api = Api::parse(version).unwrap();
            assert_eq!(api.id_key(), key);
            let group = json!({"appname":"worker",(title):"test"});
            assert_eq!(
                mutation(api, EXECUTORS, None, None, &group).unwrap().0,
                save
            );
            let mut job = json!({"jobGroup":3,(name):"report","scheduleType":"NONE"});
            assert_eq!(mutation(api, JOBS, None, None, &job).unwrap().0, add);
            job["id"] = json!(9);
            job["triggerStatus"] = json!(0);
            let edit = |value: &Value| mutation(api, JOBS, Some(9), Some(&job), value);
            let (route, fields) = edit(&job).unwrap();
            assert_eq!(route, "update");
            assert!(fields.contains(&pair(name, "report")));
            let mut other = job.clone();
            other["triggerStatus"] = json!(1);
            assert!(edit(&other).is_err());
            assert!(verify_original(JOBS, &job, &other).is_err());
            let mut action = job.clone();
            action["operation"] = json!("trigger");
            assert!(edit(&action).is_err());
        }
    }

    #[tokio::test]
    async fn group_scope_limits_catalog_and_mutations() {
        use crate::meilisearch::import_uri;
        let import = |query: &str| {
            import_uri(
                &format!("http://fixture@127.0.0.1:1/xxl-job-admin?version=2{query}"),
                SearchEngine::Xxljob,
            )
        };
        for bad in ["", "0", "03", "-2", "2147483648", "3&jobGroup=4"] {
            assert!(import(&format!("&jobGroup={bad}")).is_err());
        }
        let all =
            SearchClient::new(&import("").unwrap().target, String::new().into(), false).unwrap();
        assert_eq!(all.xxl_sections(), &[EXECUTORS, JOBS, LOGS]);
        let target = import("&jobGroup=3").unwrap().target;
        assert_eq!(target.namespace, "3");
        let scoped = SearchClient::new(&target, String::new().into(), false).unwrap();
        assert_eq!(scoped.xxl_sections(), &[JOBS, LOGS]);
        assert!(scoped.xxl_structure(EXECUTORS).is_err());
        assert!(scoped.check_job_group(&json!({"jobGroup":3})).is_ok());
        for row in [json!({}), json!({"jobGroup":4})] {
            assert!(scoped.check_job_group(&row).is_err());
            let err = scoped
                .edit_sync_document(JOBS, None, Some(row))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("执行器组不匹配"));
        }
    }

    async fn request(
        listener: &TcpListener,
    ) -> (tokio::net::TcpStream, String, Vec<(String, String)>) {
        let (stream, _) = listener.accept().await.unwrap();
        let mut input = BufReader::new(stream);
        let mut line = String::new();
        input.read_line(&mut line).await.unwrap();
        let route = line
            .strip_prefix("POST /xxl-job-admin/")
            .unwrap()
            .strip_suffix(" HTTP/1.1\r\n")
            .unwrap()
            .to_owned();
        let mut len = None;
        loop {
            line.clear();
            assert_ne!(input.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':')
                && key.eq_ignore_ascii_case("content-length")
            {
                len = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut body = vec![0; len.unwrap()];
        input.read_exact(&mut body).await.unwrap();
        let params = url::form_urlencoded::parse(&body).into_owned().collect();
        (input.into_inner(), route, params)
    }

    async fn reply(mut stream: tokio::net::TcpStream, route: &str, page: &str) {
        let (cookie, data) = match route {
            "login" => (
                "Set-Cookie: XXL_JOB_LOGIN_IDENTITY=fixture; Path=/\r\n",
                r#"{"code":200}"#,
            ),
            "jobinfo/pageList" => ("", page),
            _ => panic!("unexpected request {route}"),
        };
        let reply = format!(
            "HTTP/1.1 200 OK\r\n{cookie}Connection: close\r\nContent-Length: {}\r\n\r\n{data}",
            data.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
    }

    #[test]
    fn changing_job_group_revokes_existing_structure_grant() {
        // Windows 调试构建中，跨驱动的配对和结构读取会超出默认测试线程栈。
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap()
                    .block_on(Box::pin(group_change_workflow()));
            })
            .unwrap()
            .join()
            .unwrap();
    }

    async fn group_change_workflow() {
        use crate::{
            SearchInput, Store,
            agent::{ObjectGrant, Session},
        };
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/xxl-job-admin", listener.local_addr().unwrap());
        let input = |group: &str| SearchInput {
            name: "XXL-JOB".into(),
            target: Target {
                engine: SearchEngine::Xxljob,
                endpoint: endpoint.clone(),
                user: "fixture".into(),
                database: "2".into(),
                namespace: group.into(),
                ca_file: None,
            },
            api_key: None,
            read_only: true,
        };
        let expected = std::cell::Cell::new(3);
        let server = async {
            loop {
                let (stream, route, params) = request(&listener).await;
                if route == "jobinfo/pageList" {
                    assert!(params.contains(&pair("jobGroup", expected.get())));
                }
                let page = json!({"recordsTotal":1,"data":[{"id":12,"jobGroup":expected.get()}]});
                reply(stream, &route, &page.to_string()).await;
            }
        };
        let workflow = async {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("workspace.sqlite3");
            let first = Store::open(path.clone())
                .unwrap()
                .save_search(None, input("3"))
                .await
                .unwrap();
            let store = Store::open(path).unwrap();
            let id = first.id;
            assert_eq!(store.get(&id).unwrap().meilisearch.unwrap().namespace, "3");
            let pair_and_describe = || async {
                let grant = ObjectGrant {
                    name: JOBS.into(),
                    schema: None,
                    fields: vec!["jobDesc".into()],
                    query: false,
                };
                let pairing = store
                    .pair_agent_with_binding("Structure".into(), id.clone(), vec![grant], true)
                    .await
                    .unwrap();
                let session = Session::new(store.clone(), pairing.grant.id, pairing.token.into());
                let fields = session.describe(&id, None, JOBS).await.unwrap();
                assert_eq!(fields.len(), 1);
                assert_eq!(fields[0].name, "jobDesc");
                session
            };
            let old = pair_and_describe().await;
            expected.set(4);
            let changed = store
                .save_search(Some(id.clone()), input("4"))
                .await
                .unwrap();
            assert_ne!(first.search_revision, changed.search_revision);
            assert!(store.agent_grants().unwrap().is_empty());
            assert!(old.describe(&id, None, JOBS).await.is_err());
            pair_and_describe().await;
            assert!(old.describe(&id, None, JOBS).await.is_err());
        };
        tokio::select! {
            () = server => unreachable!(),
            result = timeout(Duration::from_secs(10), workflow) => result.unwrap(),
        }
    }

    #[tokio::test]
    async fn lost_trigger_reply_returns_unknown_without_resending() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Target {
            engine: SearchEngine::Xxljob,
            endpoint: format!("http://{}/xxl-job-admin", listener.local_addr().unwrap()),
            user: "fixture".into(),
            database: "2".into(),
            namespace: "3".into(),
            ca_file: None,
        };
        let client = SearchClient::new(&target, String::new().into(), false).unwrap();
        let task = json!({"id":12,"jobGroup":3,"triggerStatus":0,"executorParam":"a & 中文"});
        let page = json!({"recordsTotal":1,"data":[task]}).to_string();
        let server = async {
            for route in ["login", "jobinfo/pageList", "jobinfo/trigger"] {
                let (stream, received, params) = request(&listener).await;
                assert_eq!(received, route);
                if route == "jobinfo/pageList" {
                    assert!(params.contains(&pair("jobGroup", 3)));
                }
                if route == "jobinfo/trigger" {
                    assert_eq!(
                        params,
                        [
                            pair("id", 12),
                            pair("executorParam", "a & 中文"),
                            pair("addressList", "")
                        ]
                    );
                    drop(stream);
                    break;
                }
                reply(stream, route, &page).await;
            }
            assert!(
                timeout(Duration::from_millis(300), listener.accept())
                    .await
                    .is_err()
            );
        };
        timeout(Duration::from_secs(5), async {
            let (result, ()) =
                tokio::join!(client.job_action(JOBS, &task, JobAction::Trigger), server);
            assert!(matches!(result, Err(Error::SearchWriteUnknown)));
        })
        .await
        .unwrap();
    }
}
