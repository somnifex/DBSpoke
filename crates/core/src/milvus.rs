use reqwest::{Method, RequestBuilder};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{
    Error, ObjectColumn, Result, http_client,
    meilisearch::{Index, Page, Search, SearchClient, SearchPage, validate_limit},
};

impl SearchClient {
    fn milvus_request(
        &self,
        resource: &str,
        action: &str,
        mut body: Value,
    ) -> Result<RequestBuilder> {
        body["dbName"] = json!(if self.database.is_empty() {
            "default"
        } else {
            &self.database
        });
        Ok(self
            .request(Method::POST, &["v2", "vectordb", resource, action])?
            .json(&body))
    }

    async fn milvus_data<T: DeserializeOwned>(
        &self,
        resource: &str,
        action: &str,
        body: Value,
    ) -> Result<T> {
        let response: Response<T> = self
            .receive(self.milvus_request(resource, action, body)?)
            .await?;
        response.data()
    }

    pub(crate) async fn milvus_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let mut names: Vec<String> = self.milvus_data("collections", "list", json!({})).await?;
        names.sort_unstable();
        let len = names.len() as u64;
        let mut results = Vec::new();
        for name in names.into_iter().skip(offset as usize).take(limit as usize) {
            results.push(Index {
                uid: name,
                primary_key: Some("集合主键".into()),
                created_at: String::new(),
                updated_at: String::new(),
            });
        }
        Ok(Page {
            results,
            offset,
            limit,
            total: len,
        })
    }

    async fn milvus_collection(&self, name: &str) -> Result<Collection> {
        let info: Collection = self
            .milvus_data("collections", "describe", json!({"collectionName": name}))
            .await?;
        if info.name != name {
            return Err(invalid("请选择具体集合"));
        }
        Ok(info)
    }

    pub(crate) async fn milvus_structure(&self, name: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        let collection = self.milvus_collection(name).await?;
        collection.structure()
    }

    pub(crate) async fn milvus_agent_structure(
        &self,
        name: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        let response: Option<Response<Collection>> = self
            .receive_catalog(self.milvus_request(
                "collections",
                "describe",
                json!({"collectionName": name}),
            )?)
            .await?;
        let Some(response) = response else {
            return Ok(None);
        };
        if matches!(response.code.as_i64(), Some(100 | 1800)) {
            return Ok(None);
        }
        let collection = response.data()?;
        if collection.name != name || collection.id.filter(|id| *id > 0).is_none() {
            return Ok(None);
        }
        collection.structure().map(Some)
    }
}

impl Collection {
    fn structure(self) -> Result<(Index, Vec<ObjectColumn>)> {
        let index = Index {
            primary_key: Some(self.primary()?.name.clone()),
            uid: self.name,
            created_at: self.id.map_or_else(String::new, |id| id.to_string()),
            updated_at: String::new(),
        };
        let fields = self
            .fields
            .into_iter()
            .map(|field| ObjectColumn {
                name: field.name,
                declared_type: field.kind,
            })
            .collect();
        Ok((index, fields))
    }
}

impl SearchClient {
    pub(crate) async fn milvus_document(&self, name: &str, text: &str) -> Result<Value> {
        let collection = self.milvus_collection(name).await?;
        let id = if collection.primary()?.kind.eq_ignore_ascii_case("Int64") {
            json!(
                text.parse::<i64>()
                    .map_err(|_| invalid("请输入有效的整数 ID"))?
            )
        } else {
            json!(text)
        };
        self.milvus_get(name, &id)
            .await?
            .ok_or_else(|| invalid("找不到记录"))
    }

    async fn milvus_get(&self, name: &str, id: &Value) -> Result<Option<Value>> {
        let rows: Vec<Value> = self.milvus_data("entities", "get", json!({"collectionName": name, "id": [id], "outputFields": ["*"], "consistencyLevel": "Strong"})).await?;
        Ok(rows.into_iter().next())
    }

    pub(crate) async fn milvus_search(&self, name: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        let end = search.offset.saturating_add(search.limit);
        if end > 10_000 {
            return Err(invalid("最多浏览前 10,000 条结果"));
        }
        let filter = search
            .filter
            .as_ref()
            .map(|value| {
                value
                    .as_str()
                    .ok_or_else(|| invalid("请输入 Milvus 过滤表达式"))
            })
            .transpose()?
            .unwrap_or("");
        let fields = search.fields.unwrap_or_else(|| vec!["*".into()]);
        let limit = search.limit + u32::from(end < 10_000);
        let mut body = json!({"collectionName": name, "filter": filter, "outputFields": fields, "offset": search.offset, "limit": limit, "consistencyLevel": "Strong"});
        let action = if search.text.trim().is_empty() {
            "query"
        } else {
            let query: VectorQuery = serde_json::from_str(&search.text)
                .map_err(|_| invalid("请输入带 vector 字段的 JSON 对象"))?;
            if query.vector.is_empty() || query.vector.iter().any(|value| !value.is_finite()) {
                return Err(invalid("向量无效"));
            }
            let using = match query.using {
                Some(field) => field,
                None => {
                    self.milvus_collection(name)
                        .await?
                        .fields
                        .into_iter()
                        .find(|field| field.kind.eq_ignore_ascii_case("FloatVector"))
                        .ok_or_else(|| invalid("请选择 float 向量字段"))?
                        .name
                }
            };
            body["data"] = json!([query.vector]);
            body["annsField"] = json!(using);
            "search"
        };
        let mut hits: Vec<Value> = self.milvus_data("entities", action, body).await?;
        let total = u64::from(search.offset) + hits.len() as u64;
        hits.truncate(search.limit as usize);
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: total,
        })
    }

    pub(crate) async fn milvus_edit(
        &self,
        name: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let collection = self.milvus_collection(name).await?;
        let primary = collection.primary()?;
        let key = original
            .or(replacement.as_ref())
            .and_then(|record| record.get(&primary.name));
        if let Some(id) = key {
            if !(id.is_string() || id.as_i64().is_some()) {
                return Err(invalid("主键须为字串或 64 位整数"));
            }
            if self.milvus_get(name, id).await?.as_ref() != original {
                return Err(invalid("记录已变更或主键已存在，请刷新"));
            }
        } else if original.is_some() || !collection.auto_id {
            return Err(invalid("记录缺少主键"));
        }
        let (action, body) = match (replacement.as_ref(), key) {
            (Some(record), _) if original.is_none() && record.is_object() => {
                ("insert", json!({"collectionName": name, "data": [record]}))
            }
            (Some(record), Some(key))
                if record.get(&primary.name) == Some(key) && !collection.auto_id =>
            {
                ("upsert", json!({"collectionName": name, "data": [record]}))
            }
            (None, Some(key)) => {
                if !primary
                    .name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                {
                    return Err(invalid("主键字段名超出 Milvus 表达式范围"));
                }
                (
                    "delete",
                    json!({"collectionName": name, "filter": format!("{} in [{}]", primary.name, key)}),
                )
            }
            _ => {
                return Err(invalid(
                    "修改须保留原主键。自动分配主键的集合支持新增与删除",
                ));
            }
        };
        let response = self
            .milvus_request("entities", action, body)?
            .send()
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        if response.status().is_server_error() {
            return Err(Error::SearchWriteUnknown);
        }
        if !response.status().is_success() {
            return Err(invalid(format!(
                "Milvus 写入失败（HTTP {}）",
                response.status().as_u16()
            )));
        }
        let body = http_client::bounded_body(response, 64 * 1024)
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        let ack: Response<Value> =
            serde_json::from_slice(&body).map_err(|_| Error::SearchWriteUnknown)?;
        let data = ack.data()?;
        if action != "delete" {
            let count_key = if action == "insert" {
                "insertCount"
            } else {
                "upsertCount"
            };
            if data[count_key].as_u64() != Some(1) {
                return Err(Error::SearchWriteUnknown);
            }
        } else if self
            .milvus_get(name, key.ok_or(Error::SearchWriteUnknown)?)
            .await
            .map_err(|_| Error::SearchWriteUnknown)?
            .is_some()
        {
            return Err(Error::SearchWriteUnknown);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Response<T> {
    code: Value,
    data: Option<T>,
}
impl<T> Response<T> {
    fn data(self) -> Result<T> {
        if self.code.as_i64() != Some(0) && self.code.as_str() != Some("0") {
            return Err(invalid("Milvus 拒绝请求，请核对参数和权限"));
        }
        self.data.ok_or_else(|| invalid("Milvus 响应缺少 data"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Collection {
    #[serde(rename = "collectionName")]
    name: String,
    #[serde(rename = "collectionID", alias = "collectionId")]
    id: Option<i64>,
    #[serde(rename = "autoId", alias = "autoID", default)]
    auto_id: bool,
    fields: Vec<Field>,
}
impl Collection {
    fn primary(&self) -> Result<&Field> {
        self.fields
            .iter()
            .find(|field| field.primary)
            .ok_or_else(|| invalid("集合缺少主键元数据"))
    }
}

#[derive(Deserialize)]
struct Field {
    #[serde(alias = "fieldName")]
    name: String,
    #[serde(rename = "type", alias = "dataType")]
    kind: String,
    #[serde(
        rename = "primaryKey",
        alias = "isPrimary",
        alias = "isPrimaryKey",
        default
    )]
    primary: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VectorQuery {
    vector: Vec<f32>,
    using: Option<String>,
}
fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
