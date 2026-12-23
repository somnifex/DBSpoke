use reqwest::{Method, RequestBuilder};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Error, ObjectColumn, Result,
    agent::{
        FilterValue, ObjectGrant, PAGE_BYTES, RecordsPage, RecordsRequest, SearchIdentity, denied,
    },
    http_client,
    meilisearch::{Index, Page, Search, SearchClient, SearchPage, validate_limit},
    meilisearch_agent::json_cell,
};

const INCLUDE: &[&str] = &["documents", "metadatas", "embeddings"];

impl SearchClient {
    fn chroma_request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder> {
        let tenant = if self.namespace.is_empty() {
            "default_tenant"
        } else {
            &self.namespace
        };
        let database = if self.database.is_empty() {
            "default_database"
        } else {
            &self.database
        };
        let mut segments = vec!["api", "v2", "tenants", tenant, "databases", database];
        segments.extend_from_slice(path);
        self.request(method, &segments)
    }

    pub(crate) async fn chroma_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let collections: Vec<Collection> = self
            .receive(
                self.chroma_request(Method::GET, &["collections"])?
                    .query(&[("offset", offset), ("limit", limit + 1)]),
            )
            .await?;
        let total = u64::from(offset) + collections.len() as u64;
        let results = collections
            .into_iter()
            .take(limit as usize)
            .map(Collection::index)
            .collect();
        Ok(Page {
            results,
            offset,
            limit,
            total,
        })
    }

    async fn chroma_collection(&self, name: &str) -> Result<Collection> {
        let collection: Collection = self
            .receive(self.chroma_request(Method::GET, &["collections", name])?)
            .await?;
        if collection.name != name {
            return Err(invalid("请选择具体集合"));
        }
        Ok(collection)
    }

    pub(crate) async fn chroma_structure(&self, name: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        let collection = self.chroma_collection(name).await?;
        Ok(collection.structure())
    }

    pub(crate) async fn chroma_agent_structure(
        &self,
        name: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        let collection: Option<Collection> = self
            .receive_catalog(self.chroma_request(Method::GET, &["collections", name])?)
            .await?;
        Ok(collection
            .filter(|item| item.name == name && uuid::Uuid::parse_str(&item.id).is_ok())
            .map(Collection::structure))
    }
}

impl Collection {
    fn structure(self) -> (Index, Vec<ObjectColumn>) {
        let dimension = self
            .dimension
            .map_or_else(|| "vector".into(), |size| format!("vector({size})"));
        let fields = [
            ("id", "string".into()),
            ("document", "string".into()),
            ("metadata", "JSON".into()),
            ("embedding", dimension),
        ]
        .into_iter()
        .map(|(name, declared_type)| ObjectColumn {
            name: name.into(),
            declared_type,
        })
        .collect();
        (self.index(), fields)
    }
}

impl SearchClient {
    pub(crate) async fn chroma_agent_read(
        &self,
        scope: &ObjectGrant,
        identity: &SearchIdentity,
        request: &RecordsRequest,
        offset: u32,
        limit: u32,
        source_revision: Option<&str>,
    ) -> Result<RecordsPage> {
        let (index, columns) = self
            .chroma_agent_structure(&scope.name)
            .await?
            .ok_or_else(denied)?;
        if !identity.matches(&index)
            || source_revision.is_some_and(|revision| revision != index.created_at)
        {
            return Err(denied());
        }
        let allowed = |field: &str| {
            scope.fields.iter().any(|item| item == field)
                && columns.iter().any(|column| column.name == field)
        };
        if request
            .fields
            .iter()
            .map(String::as_str)
            .chain(request.equals.iter().map(|item| item.field.as_str()))
            .chain(request.sort.iter().map(|item| item.field.as_str()))
            .any(|field| !allowed(field))
        {
            return Err(denied());
        }
        if !request.sort.is_empty() {
            return Err(invalid("Chroma 结构化读取使用服务端原生顺序"));
        }
        let mut id = None;
        for filter in &request.equals {
            let FilterValue::Text(value) = &filter.value else {
                return Err(invalid("Chroma 等值筛选仅支持字符串 ID"));
            };
            if filter.field != "id" || value.is_empty() || value.len() > 4096 {
                return Err(invalid("Chroma 等值筛选仅支持长度有效的 ID"));
            }
            if id.is_some_and(|previous| previous != value) {
                return Ok(RecordsPage {
                    fields: request.fields.clone(),
                    rows: Vec::new(),
                    has_more: false,
                    source_revision: Some(index.created_at),
                });
            }
            id = Some(value);
        }
        let include = [
            ("document", "documents"),
            ("metadata", "metadatas"),
            ("embedding", "embeddings"),
        ]
        .into_iter()
        .filter_map(|(field, native)| {
            request
                .fields
                .iter()
                .any(|item| item == field)
                .then_some(native)
        })
        .collect::<Vec<_>>();
        let mut body = json!({"offset": offset, "limit": limit + 1, "include": include});
        if let Some(id) = id {
            body["ids"] = json!([id]);
        }
        // The record endpoint takes an immutable collection UUID in the configured tenant and database.
        let page: Rows = self
            .receive(
                self.chroma_request(Method::POST, &["collections", &index.created_at, "get"])?
                    .json(&body),
            )
            .await?;
        let mut remaining = PAGE_BYTES;
        let mut rows = Vec::new();
        let count = page.ids.len();
        if count > (limit + 1) as usize {
            return Err(invalid("Chroma 返回页长超出请求限制"));
        }
        for (position, id) in page.ids.iter().take(limit as usize).enumerate() {
            let row = request
                .fields
                .iter()
                .map(|field| match field.as_str() {
                    "id" => crate::Cell::Text(id.clone()),
                    "document" => json_cell(
                        page.documents
                            .as_ref()
                            .and_then(|items| items.get(position)),
                    ),
                    "metadata" => json_cell(
                        page.metadatas
                            .as_ref()
                            .and_then(|items| items.get(position)),
                    ),
                    "embedding" => json_cell(
                        page.embeddings
                            .as_ref()
                            .and_then(|items| items.get(position)),
                    ),
                    _ => unreachable!(),
                })
                .collect::<Vec<_>>();
            let size = serde_json::to_vec(&row)?.len() + 1;
            if size > remaining {
                if rows.is_empty() {
                    return Err(invalid("单行超过返回大小限制，请减少投影字段"));
                }
                break;
            }
            remaining -= size;
            rows.push(row);
        }
        Ok(RecordsPage {
            fields: request.fields.clone(),
            has_more: rows.len() < count,
            rows,
            source_revision: Some(index.created_at),
        })
    }

    async fn chroma_get(&self, collection: &Collection, body: Value) -> Result<Rows> {
        self.receive(
            self.chroma_request(Method::POST, &["collections", &collection.id, "get"])?
                .json(&body),
        )
        .await
    }

    pub(crate) async fn chroma_document(&self, name: &str, id: &str) -> Result<Value> {
        let collection = self.chroma_collection(name).await?;
        self.chroma_get(&collection, json!({"ids": [id], "include": INCLUDE}))
            .await?
            .into_values(&collection.id)
            .into_iter()
            .next()
            .ok_or_else(|| invalid("找不到记录"))
    }

    pub(crate) async fn chroma_search(&self, name: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        let collection = self.chroma_collection(name).await?;
        let filter = search
            .filter
            .map(|value| match value {
                Value::String(text) => serde_json::from_str::<Value>(&text)
                    .map_err(|_| invalid("请输入 Chroma where JSON 对象")),
                other => Ok(other),
            })
            .transpose()?;
        if filter.as_ref().is_some_and(|value| !value.is_object()) {
            return Err(invalid("请输入 Chroma where JSON 对象"));
        }
        let (hits, total) = if search.text.trim().is_empty() {
            let mut body =
                json!({"offset": search.offset, "limit": search.limit + 1, "include": INCLUDE});
            if let Some(filter) = filter {
                body["where"] = filter;
            }
            let mut hits = self
                .chroma_get(&collection, body)
                .await?
                .into_values(&collection.id);
            let total = u64::from(search.offset) + hits.len() as u64;
            hits.truncate(search.limit as usize);
            (hits, total)
        } else {
            if search.offset > 0 {
                return Err(invalid("Chroma 向量检索返回排序后的首批结果"));
            }
            let query: VectorQuery = serde_json::from_str(&search.text)
                .map_err(|_| invalid("请输入带 vector 字段的 JSON 对象"))?;
            if query.vector.is_empty() || query.vector.iter().any(|number| !number.is_finite()) {
                return Err(invalid("向量无效"));
            }
            if collection
                .dimension
                .is_some_and(|size| size != query.vector.len())
            {
                return Err(invalid("向量维数与集合不符"));
            }
            let mut body = json!({"query_embeddings": [query.vector], "n_results": search.limit,
                "include": ["documents", "metadatas", "embeddings", "distances"]});
            if let Some(filter) = filter {
                body["where"] = filter;
            }
            let response: QueryRows = self
                .receive(
                    self.chroma_request(Method::POST, &["collections", &collection.id, "query"])?
                        .json(&body),
                )
                .await?;
            let hits = Rows {
                ids: first_group(response.ids).unwrap_or_default(),
                documents: first_group(response.documents),
                metadatas: first_group(response.metadatas),
                embeddings: first_group(response.embeddings),
                distances: first_group(response.distances),
            }
            .into_values(&collection.id);
            let total = hits.len() as u64;
            (hits, total)
        };
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: total,
        })
    }

    pub(crate) async fn chroma_edit(
        &self,
        name: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let collection = self.chroma_collection(name).await?;
        let id = original
            .or(replacement.as_ref())
            .and_then(|record| record.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("记录须包含字符串 id"))?;
        let existing = self
            .chroma_get(&collection, json!({"ids": [id], "include": INCLUDE}))
            .await?
            .into_values(&collection.id);
        if existing.first() != original {
            return Err(invalid("原记录已变更或相同 ID 已存在，请刷新"));
        }
        let mut body = json!({"ids": [id]});
        let action = if let Some(record) = replacement.as_ref() {
            if record.get("id").and_then(Value::as_str) != Some(id) {
                return Err(invalid("修改须保留原 ID"));
            }
            for (key, target) in [
                ("document", "documents"),
                ("metadata", "metadatas"),
                ("embedding", "embeddings"),
            ] {
                if let Some(value) = record.get(key).filter(|value| !value.is_null()) {
                    body[target] = json!([value]);
                }
            }
            if original.is_some() { "update" } else { "add" }
        } else {
            "delete"
        };
        let response = self
            .chroma_request(Method::POST, &["collections", &collection.id, action])?
            .json(&body)
            .send()
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        if response.status().is_server_error() {
            return Err(Error::SearchWriteUnknown);
        }
        if !response.status().is_success() {
            return Err(invalid(format!(
                "Chroma 写入失败（HTTP {}）",
                response.status().as_u16()
            )));
        }
        http_client::bounded_body(response, 64 * 1024)
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        let observed = self
            .chroma_get(&collection, json!({"ids": [id], "include": []}))
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        if observed.ids.iter().any(|value| value == id) != replacement.is_some() {
            return Err(Error::SearchWriteUnknown);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Collection {
    id: String,
    name: String,
    dimension: Option<usize>,
}
impl Collection {
    fn index(self) -> Index {
        Index {
            uid: self.name,
            primary_key: Some("id".into()),
            created_at: self.id,
            updated_at: String::new(),
        }
    }
}

#[derive(Deserialize)]
struct Rows {
    ids: Vec<String>,
    documents: Option<Vec<Value>>,
    metadatas: Option<Vec<Value>>,
    embeddings: Option<Vec<Value>>,
    distances: Option<Vec<Value>>,
}
impl Rows {
    fn into_values(self, collection: &str) -> Vec<Value> {
        let at = |items: &Option<Vec<Value>>, index: usize| {
            items
                .as_ref()
                .and_then(|items| items.get(index))
                .cloned()
                .unwrap_or(Value::Null)
        };
        self.ids.iter().enumerate().map(|(i, id)| {
            let mut row = json!({"id": id, "_collection": collection, "document": at(&self.documents, i),
                "metadata": at(&self.metadatas, i), "embedding": at(&self.embeddings, i)});
            if self.distances.is_some() { row["distance"] = at(&self.distances, i); }
            row
        }).collect()
    }
}

#[derive(Deserialize)]
struct QueryRows {
    ids: Option<Vec<Vec<String>>>,
    documents: Option<Vec<Vec<Value>>>,
    metadatas: Option<Vec<Vec<Value>>>,
    embeddings: Option<Vec<Vec<Value>>>,
    distances: Option<Vec<Vec<Value>>>,
}
fn first_group<T>(groups: Option<Vec<Vec<T>>>) -> Option<Vec<T>> {
    groups?.into_iter().next()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VectorQuery {
    vector: Vec<f32>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
