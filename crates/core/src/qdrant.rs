use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Error, ObjectColumn, Result, http_client,
    meilisearch::{Index, Page, Search, SearchClient, SearchPage, validate_limit},
};

impl SearchClient {
    pub(crate) async fn qdrant_agent_structure(
        &self,
        collection: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        if !self.qdrant_collection_exists(collection).await? {
            return Ok(None);
        }
        let structure = self.qdrant_structure(collection).await?;
        if !self.qdrant_collection_exists(collection).await? {
            return Ok(None);
        }
        Ok(Some(structure))
    }

    async fn qdrant_collection_exists(&self, collection: &str) -> Result<bool> {
        let response: Response<Collections> = self
            .receive(self.request(Method::GET, &["collections"])?)
            .await?;
        if !response
            .result
            .collections
            .iter()
            .any(|item| item.name == collection)
        {
            return Ok(false);
        }
        let aliases: Response<Aliases> = self
            .receive(self.request(Method::GET, &["aliases"])?)
            .await?;
        Ok(!aliases
            .result
            .aliases
            .iter()
            .any(|alias| alias.alias_name == collection))
    }

    pub(crate) async fn qdrant_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let response: Response<Collections> = self
            .receive(self.request(Method::GET, &["collections"])?)
            .await?;
        let mut names = response.result.collections;
        names.sort_by(|left, right| left.name.cmp(&right.name));
        let total = names.len() as u64;
        let results = names
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|collection| index(collection.name))
            .collect();
        Ok(Page {
            results,
            offset,
            limit,
            total,
        })
    }

    pub(crate) async fn qdrant_structure(
        &self,
        collection: &str,
    ) -> Result<(Index, Vec<ObjectColumn>)> {
        let response: Response<Value> = self
            .receive(self.request(Method::GET, &["collections", collection])?)
            .await?;
        let mut columns = vec![ObjectColumn {
            name: "id".into(),
            declared_type: "uint64 / UUID".into(),
        }];
        if let Some(vectors) = response.result.pointer("/config/params/vectors") {
            let mut add_vector = |name: &str, definition: &Value| {
                if let Some(size) = definition.get("size").and_then(Value::as_u64) {
                    columns.push(ObjectColumn {
                        name: name.into(),
                        declared_type: format!("vector({size})"),
                    });
                }
            };
            add_vector("vector", vectors);
            if let Some(vectors) = vectors.as_object() {
                for (name, definition) in vectors {
                    add_vector(name, definition);
                }
            }
        }
        if let Some(payload) = response
            .result
            .get("payload_schema")
            .and_then(Value::as_object)
        {
            for (name, field) in payload {
                let kind = field
                    .get("data_type")
                    .and_then(Value::as_str)
                    .unwrap_or("JSON");
                columns.push(ObjectColumn {
                    name: format!("payload.{name}"),
                    declared_type: kind.into(),
                });
            }
        }
        Ok((index(collection.into()), columns))
    }

    pub(crate) async fn qdrant_document(&self, collection: &str, id: &str) -> Result<Value> {
        if id.parse::<u64>().is_err() && uuid::Uuid::parse_str(id).is_err() {
            return Err(invalid("Qdrant ID 须为无符号整数或 UUID"));
        }
        let response: Response<Value> = self
            .receive(
                self.request(Method::GET, &["collections", collection, "points", id])?
                    .query(&[("with_vector", true), ("with_payload", true)]),
            )
            .await?;
        Ok(response.result)
    }

    pub(crate) async fn qdrant_search(
        &self,
        collection: &str,
        search: Search,
    ) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        if search.offset >= 10_000 {
            return Err(invalid("最多浏览前 10,000 条结果，请缩小筛选范围"));
        }
        let filter = search
            .filter
            .map(|filter| match filter {
                Value::String(text) => serde_json::from_str::<Value>(&text)
                    .map_err(|_| invalid("请输入有效的 JSON 过滤对象")),
                other => Ok(other),
            })
            .transpose()?;
        if filter.as_ref().is_some_and(|value| !value.is_object()) {
            return Err(invalid("请输入 JSON 过滤对象"));
        }
        let total: Response<Count> = self
            .receive(
                self.request(
                    Method::POST,
                    &["collections", collection, "points", "count"],
                )?
                .json(&json!({"filter": filter, "exact": true})),
            )
            .await?;
        let mut body = json!({"limit": search.limit, "with_payload": true, "with_vector": true, "filter": filter});
        let hits = if search.text.trim().is_empty() {
            let mut skipped = 0;
            if search.offset > 0 {
                let mut cursor = None;
                while skipped < search.offset {
                    let limit = (search.offset - skipped).min(1_000);
                    let scanned: Response<Scroll> = self.receive(self.request(Method::POST, &["collections", collection, "points", "scroll"])?
                        .json(&json!({"limit": limit, "offset": cursor, "filter": filter, "with_payload": false, "with_vector": false}))).await?;
                    skipped += scanned.result.points.len() as u32;
                    cursor = scanned.result.next_page_offset;
                    if cursor.is_none() || scanned.result.points.is_empty() {
                        return Ok(SearchPage {
                            hits: Vec::new(),
                            offset: search.offset,
                            limit: search.limit,
                            estimated_total_hits: total.result.count,
                        });
                    }
                }
                body["offset"] = cursor.unwrap_or(Value::Null);
            }
            let response: Response<Scroll> = self
                .receive(
                    self.request(
                        Method::POST,
                        &["collections", collection, "points", "scroll"],
                    )?
                    .json(&body),
                )
                .await?;
            response.result.points
        } else {
            let query: VectorQuery = serde_json::from_str(&search.text)
                .map_err(|_| invalid("请输入带 vector 字段的 JSON 对象"))?;
            if query.vector.is_empty()
                || query.vector.len() > 65_536
                || query.vector.iter().any(|number| !number.is_finite())
            {
                return Err(invalid("向量维数或数值无效"));
            }
            body["query"] = json!(query.vector);
            body["offset"] = json!(search.offset);
            if let Some(name) = query.using {
                body["using"] = json!(name);
            }
            let response: Response<QueryResult> = self
                .receive(
                    self.request(
                        Method::POST,
                        &["collections", collection, "points", "query"],
                    )?
                    .json(&body),
                )
                .await?;
            response.result.points
        };
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: total.result.count,
        })
    }

    pub(crate) async fn qdrant_edit(
        &self,
        collection: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let record = original
            .or(replacement.as_ref())
            .ok_or_else(|| invalid("请选择向量记录"))?;
        let id = record.get("id").ok_or_else(|| invalid("缺少向量记录 ID"))?;
        let id_text = match id {
            Value::String(id) if uuid::Uuid::parse_str(id).is_ok() => id.clone(),
            Value::Number(id) if id.as_u64().is_some() => id.to_string(),
            _ => return Err(invalid("Qdrant ID 须为无符号整数或 UUID")),
        };
        if let Some(original) = original {
            if self.qdrant_document(collection, &id_text).await? != *original {
                return Err(invalid("原向量记录已发生变化，请刷新"));
            }
        } else {
            let existing: Response<Vec<Value>> = self
                .receive(
                    self.request(Method::POST, &["collections", collection, "points"])?
                        .json(&json!({"ids": [id], "with_payload": false, "with_vector": false})),
                )
                .await?;
            if !existing.result.is_empty() {
                return Err(invalid("相同 ID 的向量记录已存在"));
            }
        }
        let request = match replacement.as_ref() {
            Some(replacement) => {
                if replacement.get("id") != Some(id) || replacement.get("vector").is_none() {
                    return Err(invalid("提交须保留 ID 并提供 vector 字段"));
                }
                self.request(Method::PUT, &["collections", collection, "points"])?
                    .json(&json!({"points": [replacement]}))
            }
            None => self
                .request(
                    Method::POST,
                    &["collections", collection, "points", "delete"],
                )?
                .json(&json!({"points": [id]})),
        };
        let response = request
            .query(&[("wait", true)])
            .send()
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        if response.status().is_server_error() {
            return Err(Error::SearchWriteUnknown);
        }
        if !response.status().is_success() {
            return Err(invalid(format!(
                "向量写入失败（HTTP {}）",
                response.status().as_u16()
            )));
        }
        let body = http_client::bounded_body(response, 64 * 1024)
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        let ack: Response<WriteAck> =
            serde_json::from_slice(&body).map_err(|_| Error::SearchWriteUnknown)?;
        if ack.result.status != "completed" {
            return Err(Error::SearchWriteUnknown);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Response<T> {
    result: T,
}
#[derive(Deserialize)]
struct Collections {
    collections: Vec<Collection>,
}
#[derive(Deserialize)]
struct Scroll {
    points: Vec<Value>,
    next_page_offset: Option<Value>,
}
#[derive(Deserialize)]
struct Aliases {
    aliases: Vec<Alias>,
}
#[derive(Deserialize)]
struct Alias {
    alias_name: String,
}
#[derive(Deserialize)]
struct Collection {
    name: String,
}
#[derive(Deserialize)]
struct Count {
    count: u64,
}
#[derive(Deserialize)]
struct QueryResult {
    points: Vec<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VectorQuery {
    vector: Vec<f32>,
    using: Option<String>,
}
#[derive(Deserialize)]
struct WriteAck {
    status: String,
}

fn index(uid: String) -> Index {
    Index {
        uid,
        primary_key: Some("id".into()),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
