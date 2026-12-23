use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Method, RequestBuilder, header::HeaderValue};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::agent::{
    ObjectGrant, RecordsPage, RecordsRequest, SearchIdentity, byte_cell, denied, exact_read,
    single_record,
};
use crate::meilisearch::{Index, Page, Search, SearchClient, SearchPage, validate_limit};
use crate::{Cell, Error, ObjectColumn, Result, http_client, redis_store::Bytes};

const KEYSPACE: &str = "键空间";
const MAX_OFFSET: u32 = 10_000;

#[derive(Deserialize)]
struct Login {
    token: String,
}

#[derive(Deserialize)]
struct Header {
    cluster_id: String,
}

#[derive(Deserialize)]
struct Range {
    header: Header,
    #[serde(default)]
    kvs: Vec<KeyValue>,
    #[serde(default)]
    count: String,
    #[serde(default)]
    more: bool,
}

#[derive(Deserialize)]
struct KeyValue {
    key: String,
    #[serde(default)]
    value: String,
    #[serde(default)]
    create_revision: String,
    mod_revision: String,
    #[serde(default)]
    lease: String,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    key: Bytes,
    value: Bytes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cluster_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mod_revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lease: Option<String>,
}

impl SearchClient {
    fn etcd_key(&self, key: &str) -> Result<Vec<u8>> {
        let key = lookup_key(key)?;
        self.etcd_check_prefix(&key)?;
        Ok(key)
    }

    fn etcd_prefix(&self) -> Result<Vec<u8>> {
        if self.namespace.is_empty() {
            Ok(Vec::new())
        } else {
            lookup_key(&self.namespace)
        }
    }

    fn etcd_check_prefix(&self, key: &[u8]) -> Result<()> {
        if !key.starts_with(&self.etcd_prefix()?) {
            return Err(invalid("键在连接配置的前缀范围之外"));
        }
        Ok(())
    }

    async fn etcd_request(&self, route: &[&str], payload: Value) -> Result<RequestBuilder> {
        let (user, password) = self.service_credentials();
        let mut request = self.raw_request(Method::POST, route)?.json(&payload);
        if !user.is_empty() {
            let login: Login = receive(
                self.raw_request(Method::POST, &["v3", "auth", "authenticate"])?
                    .json(&json!({"name": user, "password": password})),
            )
            .await?;
            let mut auth =
                HeaderValue::from_str(&login.token).map_err(|_| Error::ConnectionLost)?;
            auth.set_sensitive(true);
            request = request.header("Authorization", auth);
        } else if !password.is_empty() {
            return Err(invalid("etcd 密码需要同时指定用户名"));
        }
        Ok(request)
    }

    async fn etcd_range(&self, payload: Value) -> Result<Range> {
        receive(self.etcd_request(&["v3", "kv", "range"], payload).await?).await
    }

    pub(crate) async fn etcd_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        if offset == 0 {
            let prefix = self.etcd_prefix()?;
            self.etcd_range(json!({
                "key": STANDARD.encode(if prefix.is_empty() { &[0][..] } else { &prefix }),
                "range_end": STANDARD.encode(prefix_end(prefix)), "limit": "1", "keys_only": true
            }))
            .await?;
        }
        Ok(Page {
            results: if offset == 0 {
                vec![index()]
            } else {
                Vec::new()
            },
            offset,
            limit,
            total: 1,
        })
    }

    pub(crate) fn etcd_structure(&self, name: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        check_keyspace(name)?;
        Ok((
            index(),
            [
                ("key", "字节"),
                ("value", "字节"),
                ("modRevision", "版本"),
                ("lease", "租约"),
            ]
            .into_iter()
            .map(|(name, kind)| ObjectColumn {
                name: name.into(),
                declared_type: kind.into(),
            })
            .collect(),
        ))
    }

    pub(crate) async fn etcd_document(&self, name: &str, key: &str) -> Result<Value> {
        check_keyspace(name)?;
        let key = self.etcd_key(key)?;
        let range = self
            .etcd_range(json!({"key": STANDARD.encode(key)}))
            .await?;
        let record = range
            .kvs
            .into_iter()
            .next()
            .ok_or_else(|| invalid("找不到该键"))?;
        as_record(&range.header.cluster_id, record)
    }

    async fn etcd_agent_key(
        &self,
        name: &str,
        keys_only: bool,
    ) -> Result<Option<(Index, KeyValue)>> {
        let key = STANDARD.encode(self.etcd_key(name)?);
        let range = self
            .etcd_range(json!({ "key": key, "keys_only": keys_only }))
            .await?;
        let Some(kv) = range.kvs.into_iter().next() else {
            return Ok(None);
        };
        if kv.key != key
            || !kv
                .create_revision
                .parse::<u64>()
                .is_ok_and(|revision| revision > 0)
            || !range
                .header
                .cluster_id
                .parse::<u64>()
                .is_ok_and(|id| id > 0)
        {
            return Err(denied());
        }
        let index = Index {
            uid: name.into(),
            created_at: format!("{}:{}", range.header.cluster_id, kv.create_revision),
            ..index()
        };
        Ok(Some((index, kv)))
    }

    pub(crate) async fn etcd_agent_structure(
        &self,
        name: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        let Some((index, _)) = self.etcd_agent_key(name, true).await? else {
            return Ok(None);
        };
        Ok(Some((index, self.etcd_structure(KEYSPACE)?.1)))
    }

    pub(crate) async fn etcd_agent_read(
        &self,
        scope: &ObjectGrant,
        identity: &SearchIdentity,
        request: &RecordsRequest,
    ) -> Result<RecordsPage> {
        exact_read(scope, request)?;
        let keys_only = !request.fields.iter().any(|field| field == "value");
        let (_, kv) = self
            .etcd_agent_key(&scope.name, keys_only)
            .await?
            .filter(|(index, _)| identity.matches(index))
            .ok_or_else(denied)?;
        single_record(request, |field| match field {
            "key" => Ok(byte_cell(from_base64(&kv.key)?)),
            "value" => Ok(byte_cell(from_base64(&kv.value)?)),
            "modRevision" => Ok(Cell::Integer(kv.mod_revision.clone())),
            "lease" if !kv.lease.is_empty() && kv.lease != "0" => {
                Ok(Cell::Integer(kv.lease.clone()))
            }
            "lease" => Ok(Cell::Null),
            _ => Err(denied()),
        })
    }

    pub(crate) async fn etcd_search(&self, name: &str, search: Search) -> Result<SearchPage> {
        check_keyspace(name)?;
        validate_limit(search.limit)?;
        if search.offset >= MAX_OFFSET || search.filter.is_some() || search.fields.is_some() {
            return Err(invalid("请使用键前缀缩小范围，最多浏览前 10000 个键"));
        }
        let prefix = if search.text.is_empty() {
            self.etcd_prefix()?
        } else {
            self.etcd_key(&search.text)?
        };
        let start = if prefix.is_empty() {
            &[0][..]
        } else {
            prefix.as_slice()
        };
        let limit = search.limit.min(MAX_OFFSET - search.offset);
        let range = self.etcd_range(json!({
            "key": STANDARD.encode(start), "range_end": STANDARD.encode(prefix_end(prefix)),
            "limit": (search.offset + limit).to_string(), "keys_only": true, "sort_order": "ASCEND", "sort_target": "KEY"
        })).await?;
        let total = range
            .count
            .parse()
            .unwrap_or(range.kvs.len() as u64)
            .max(range.kvs.len() as u64 + u64::from(range.more));
        let mut hits = Vec::new();
        // 键扫描只返回键名。逐键详情通过精确读取取得值与编辑版本。
        for key in range
            .kvs
            .into_iter()
            .skip(search.offset as usize)
            .take(limit as usize)
        {
            hits.push(json!({"key": Bytes::encode(from_base64(&key.key)?)}));
        }
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit,
            estimated_total_hits: total.min(u64::from(MAX_OFFSET)),
        })
    }

    pub(crate) async fn etcd_edit(
        &self,
        name: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        check_keyspace(name)?;
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let decode_record = |value: Value| {
            serde_json::from_value::<Record>(value)
                .map_err(|_| invalid("请输入有效的键和值，字节编码使用 utf8 或 hex"))
        };
        let original = original.cloned().map(decode_record).transpose()?;
        let replacement = replacement.map(decode_record).transpose()?;
        let record = original
            .as_ref()
            .or(replacement.as_ref())
            .ok_or_else(|| invalid("请选择键"))?;
        let key = key_bytes(&record.key)?;
        self.etcd_check_prefix(&key)?;
        let encoded = STANDARD.encode(&key);
        let (compare, lease) = if let Some(original) = &original {
            let version = original
                .mod_revision
                .as_deref()
                .ok_or_else(|| invalid("请先重新读取该键"))?;
            let current = self
                .etcd_range(json!({"key": &encoded, "limit": "1"}))
                .await?;
            if original.cluster_id.as_deref() != Some(current.header.cluster_id.as_str())
                || current
                    .kvs
                    .first()
                    .is_none_or(|kv| kv.mod_revision != version)
            {
                return Err(invalid("原集群或键版本已更改，请重新读取"));
            }
            (
                json!({"key": &encoded, "target": "MOD", "result": "EQUAL", "mod_revision": version}),
                current
                    .kvs
                    .into_iter()
                    .next()
                    .map_or_else(String::new, |kv| kv.lease),
            )
        } else {
            (
                json!({"key": &encoded, "target": "VERSION", "result": "EQUAL", "version": "0"}),
                String::new(),
            )
        };
        let operation = if let Some(replacement) = replacement {
            if key_bytes(&replacement.key)? != key {
                return Err(invalid("修改须保留原键名"));
            }
            let mut put =
                json!({"key": &encoded, "value": STANDARD.encode(replacement.value.decode()?)});
            if !lease.is_empty() && lease != "0" {
                put["lease"] = json!(lease);
            }
            json!({"request_put": put})
        } else {
            json!({"request_delete_range": {"key": encoded}})
        };
        let request = self
            .etcd_request(
                &["v3", "kv", "txn"],
                json!({"compare": [compare], "success": [operation]}),
            )
            .await?;
        let response = request
            .send()
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        if response.status().is_server_error() {
            return Err(Error::SearchWriteUnknown);
        }
        if !response.status().is_success() {
            return Err(invalid(format!(
                "etcd 拒绝写入（HTTP {}）",
                response.status().as_u16()
            )));
        }
        #[derive(Deserialize)]
        struct Txn {
            header: Header,
            #[serde(default)]
            succeeded: bool,
        }
        let body = http_client::bounded_body(response, 1024 * 1024)
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        let result: Txn = serde_json::from_slice(&body).map_err(|_| Error::SearchWriteUnknown)?;
        if original
            .as_ref()
            .and_then(|record| record.cluster_id.as_deref())
            .is_some_and(|cluster| cluster != result.header.cluster_id)
        {
            return Err(Error::SearchWriteUnknown);
        }
        if !result.succeeded {
            return Err(invalid("键已存在或版本已更改，请重新读取"));
        }
        Ok(())
    }
}

fn as_record(cluster_id: &str, kv: KeyValue) -> Result<Value> {
    Ok(serde_json::to_value(Record {
        key: Bytes::encode(from_base64(&kv.key)?),
        value: Bytes::encode(from_base64(&kv.value)?),
        cluster_id: Some(cluster_id.to_owned()),
        mod_revision: Some(kv.mod_revision),
        lease: (!kv.lease.is_empty()).then_some(kv.lease),
    })?)
}

fn lookup_key(input: &str) -> Result<Vec<u8>> {
    let key = if let Some(hex) = input.strip_prefix("hex:") {
        Bytes::Hex(hex.into())
    } else {
        Bytes::Utf8(input.strip_prefix("utf8:").unwrap_or(input).into())
    };
    key_bytes(&key)
}

fn key_bytes(key: &Bytes) -> Result<Vec<u8>> {
    let bytes = key.decode()?;
    if bytes.is_empty() {
        Err(invalid("键名不能为空"))
    } else {
        Ok(bytes)
    }
}

fn prefix_end(mut prefix: Vec<u8>) -> Vec<u8> {
    if let Some(index) = prefix.iter().rposition(|byte| *byte != u8::MAX) {
        prefix[index] += 1;
        prefix.truncate(index + 1);
        prefix
    } else {
        vec![0]
    }
}

fn from_base64(value: &str) -> Result<Vec<u8>> {
    STANDARD.decode(value).map_err(|_| Error::ConnectionLost)
}

fn index() -> Index {
    Index {
        uid: KEYSPACE.into(),
        primary_key: Some("key".into()),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn check_keyspace(name: &str) -> Result<()> {
    if name == KEYSPACE {
        Ok(())
    } else {
        Err(invalid("请选择 etcd 键空间"))
    }
}

async fn receive<T: DeserializeOwned>(request: RequestBuilder) -> Result<T> {
    let response = request.send().await.map_err(|_| Error::ConnectionLost)?;
    if !response.status().is_success() {
        return Err(invalid(format!(
            "etcd 请求失败（HTTP {}）",
            response.status().as_u16()
        )));
    }
    let body = http_client::bounded_body(response, 8 * 1024 * 1024).await?;
    serde_json::from_slice(&body).map_err(|_| Error::ConnectionLost)
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
