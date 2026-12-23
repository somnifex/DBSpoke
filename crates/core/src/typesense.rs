use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    Error, ObjectColumn, Result,
    meilisearch::{Index, Page, Search, SearchClient, SearchPage, validate_limit},
};

impl SearchClient {
    pub(crate) async fn typesense_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let collections: Vec<Collection> = self
            .receive(self.request(Method::GET, &["collections"])?)
            .await?;
        let total = collections.len() as u64;
        let results = collections
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|collection| collection.index())
            .collect();
        Ok(Page {
            results,
            offset,
            limit,
            total,
        })
    }

    async fn typesense_collection(&self, name: &str) -> Result<Collection> {
        let collection: Collection = self
            .receive(self.request(Method::GET, &["collections", name])?)
            .await?;
        if collection.name != name {
            return Err(invalid("请选择具体集合"));
        }
        Ok(collection)
    }

    pub(crate) async fn typesense_structure(
        &self,
        name: &str,
    ) -> Result<(Index, Vec<ObjectColumn>)> {
        let collection = self.typesense_collection(name).await?;
        Ok(collection.structure())
    }

    pub(crate) async fn typesense_agent_structure(
        &self,
        name: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        let collection: Option<Collection> = self
            .receive_catalog(self.request(Method::GET, &["collections", name])?)
            .await?;
        Ok(collection
            .filter(|item| item.name == name)
            .map(Collection::structure))
    }
}

impl Collection {
    fn structure(self) -> (Index, Vec<ObjectColumn>) {
        let index = self.index();
        let mut fields: Vec<ObjectColumn> = self
            .fields
            .into_iter()
            .map(|field| ObjectColumn {
                name: field.name,
                declared_type: field.kind,
            })
            .collect();
        if !fields.iter().any(|field| field.name == "id") {
            fields.insert(
                0,
                ObjectColumn {
                    name: "id".into(),
                    declared_type: "string".into(),
                },
            );
        }
        (index, fields)
    }
}

impl SearchClient {
    pub(crate) async fn typesense_document(&self, index: &str, id: &str) -> Result<Value> {
        self.typesense_collection(index).await?;
        self.receive(self.request(Method::GET, &["collections", index, "documents", id])?)
            .await
    }

    pub(crate) async fn typesense_search(&self, index: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        let collection = self.typesense_collection(index).await?;
        let query_fields = collection
            .fields
            .iter()
            .filter(|field| field.index && (field.kind == "string" || field.kind == "string[]"))
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>()
            .join(",");
        let query = if search.text.is_empty() {
            "*"
        } else {
            search.text.as_str()
        };
        let mut request = self
            .request(Method::GET, &["collections", index, "documents", "search"])?
            .query(&[("q", query), ("query_by", &query_fields)])
            .query(&[("offset", search.offset), ("limit", search.limit)]);
        if let Some(filter) = search.filter {
            let filter = filter
                .as_str()
                .ok_or_else(|| invalid("请输入 Typesense filter_by 表达式"))?;
            request = request.query(&[("filter_by", filter)]);
        }
        if let Some(fields) = search.fields {
            request = request.query(&[("include_fields", fields.join(","))]);
        }
        let response: SearchResult = self.receive(request).await?;
        Ok(SearchPage {
            hits: response.hits.into_iter().map(|hit| hit.document).collect(),
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: response.found,
        })
    }

    pub async fn typesense_edit(
        &self,
        index: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        self.typesense_collection(index).await?;
        let id = original
            .or(replacement.as_ref())
            .and_then(|record| record.get("id"))
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid("文档须包含字符串 id"))?;
        if let Some(record) = &replacement
            && record.get("id").and_then(Value::as_str) != Some(id)
        {
            return Err(invalid("修改须保留原 id"));
        }
        if let Some(original) = original
            && self.typesense_document(index, id).await? != *original
        {
            return Err(invalid("原文档已发生变化，请刷新"));
        }
        let request = match (original, &replacement) {
            (None, Some(record)) => self
                .request(Method::POST, &["collections", index, "documents"])?
                .json(record),
            (Some(_), Some(record)) => self
                .request(Method::PATCH, &["collections", index, "documents", id])?
                .json(record),
            (Some(_), None) => {
                self.request(Method::DELETE, &["collections", index, "documents", id])?
            }
            (None, None) => return Err(invalid("请选择文档")),
        };
        let response = request
            .send()
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        if response.status().is_server_error() {
            return Err(Error::SearchWriteUnknown);
        }
        if !response.status().is_success() {
            return Err(invalid(format!(
                "文档写入失败（HTTP {}）",
                response.status().as_u16()
            )));
        }
        let body = crate::http_client::bounded_body(response, 8 * 1024 * 1024)
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        let result: Value = serde_json::from_slice(&body).map_err(|_| Error::SearchWriteUnknown)?;
        if result.get("id").and_then(Value::as_str) != Some(id) {
            return Err(Error::SearchWriteUnknown);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Collection {
    name: String,
    #[serde(default)]
    fields: Vec<Field>,
}
impl Collection {
    fn index(&self) -> Index {
        Index {
            uid: self.name.clone(),
            primary_key: Some("id".into()),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }
}

#[derive(Deserialize)]
struct Field {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default = "indexed")]
    index: bool,
}
fn indexed() -> bool {
    true
}
#[derive(Deserialize)]
struct SearchResult {
    found: u64,
    #[serde(default)]
    hits: Vec<Hit>,
}
#[derive(Deserialize)]
struct Hit {
    document: Value,
}
fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
