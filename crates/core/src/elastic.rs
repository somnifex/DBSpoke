use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Error, ObjectColumn, Result, http_client,
    meilisearch::{
        Index, Page, Search, SearchClient, SearchEngine, SearchPage, read_response,
        transport_error, validate_limit,
    },
};

impl SearchClient {
    pub(crate) async fn elastic_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let response = self
            .request(Method::GET, &["_resolve", "index", "*"])?
            .query(&[
                ("expand_wildcards", "open"),
                ("filter_path", "indices.name"),
            ])
            .send()
            .await
            .map_err(|error| transport_error(self.engine(), error))?;
        if self.engine() == SearchEngine::Opensearch && response.status() == StatusCode::FORBIDDEN {
            return Err(invalid(
                "OpenSearch 索引目录访问被拒绝，请管理员核对索引范围内的目录读取权限及未授权索引过滤设置。能读取某个索引结构不代表可枚举目录，记录读取和写入权限需单独配置",
            ));
        }
        let directory: ResolvedIndices = read_response(self.engine(), response).await?;
        let mut indexes = directory.indices;
        indexes.sort_unstable_by(|left, right| left.name.cmp(&right.name));
        let total = indexes.len() as u64;
        let results = indexes
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(|entry| metadata(entry.name))
            .collect();
        Ok(Page {
            results,
            offset,
            limit,
            total,
        })
    }

    pub(crate) async fn elastic_index_structure(
        &self,
        index: &str,
    ) -> Result<(Index, Vec<ObjectColumn>)> {
        concrete_index(index)?;
        let response: Value = self
            .receive(self.request(Method::GET, &[index, "_mapping"])?)
            .await?;
        Ok((metadata(index.into()), mapping_columns(&response, index)?))
    }

    pub(crate) async fn elastic_agent_structure(
        &self,
        index: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        concrete_index(index)?;
        let response = self
            .request(Method::GET, &[index])?
            .query(&[("filter_path", "*.settings.index.uuid,*.mappings.properties")])
            .send()
            .await
            .map_err(|_| invalid("无法读取索引结构"))?;
        if matches!(response.status().as_u16(), 401 | 403 | 404) {
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(invalid("搜索服务拒绝读取索引结构"));
        }
        let body = http_client::bounded_body(response, 8 * 1024 * 1024).await?;
        let response: Value =
            serde_json::from_slice(&body).map_err(|_| invalid("索引结构响应无效"))?;
        let Some(uuid) = response
            .get(index)
            .and_then(|entry| entry.pointer("/settings/index/uuid"))
            .and_then(Value::as_str)
            .filter(|uuid| !uuid.is_empty() && *uuid != "_na_")
        else {
            return Ok(None);
        };
        let columns = if response
            .get(index)
            .and_then(|entry| entry.get("mappings"))
            .is_some()
        {
            mapping_columns(&response, index)?
        } else {
            Vec::new()
        };
        let mut index = metadata(index.into());
        index.created_at = uuid.into();
        Ok(Some((index, columns)))
    }
    pub(crate) async fn elastic_document(&self, index: &str, id: &str) -> Result<Value> {
        concrete_index(index)?;
        document_id(id)?;
        let record: Document = self
            .receive(self.request(Method::GET, &[index, "_doc", id])?)
            .await?;
        record.into_value(index)
    }

    pub(crate) async fn elastic_search(&self, index: &str, search: Search) -> Result<SearchPage> {
        concrete_index(index)?;
        validate_limit(search.limit)?;
        if u64::from(search.offset) + u64::from(search.limit) > 10_000 {
            return Err(invalid("偏移分页最多浏览前 10,000 条结果，请缩小筛选范围"));
        }
        let query = if search.text.trim().is_empty() {
            json!({"match_all": {}})
        } else {
            json!({"multi_match": {"query": search.text}})
        };
        let filter = search
            .filter
            .map(|filter| match filter {
                Value::String(text) => serde_json::from_str::<Value>(&text)
                    .map_err(|_| invalid("请输入有效的 JSON 查询过滤对象")),
                other => Ok(other),
            })
            .transpose()?;
        let query = match filter {
            Some(filter) if filter.is_object() => {
                json!({"bool": {"must": [query], "filter": [filter]}})
            }
            Some(_) => return Err(invalid("请输入 JSON 查询过滤对象")),
            None => query,
        };
        let mut body = json!({"query": query, "from": search.offset, "size": search.limit,
            "track_total_hits": true, "seq_no_primary_term": true});
        if let Some(fields) = search.fields {
            body["_source"] = json!(fields);
        }
        let response: SearchResponse = self
            .receive(
                self.request(Method::POST, &[index, "_search"])?
                    .query(&[("allow_partial_search_results", false)])
                    .json(&body),
            )
            .await?;
        if response.timed_out {
            return Err(invalid("索引搜索超时"));
        }
        let hits = response
            .hits
            .hits
            .into_iter()
            .map(|record| record.into_value(index))
            .collect::<Result<_>>()?;
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: response.hits.total.map_or(0, |total| total.value),
        })
    }

    pub async fn elastic_edit(
        &self,
        index: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        concrete_index(index)?;
        let (id, version) = match original {
            Some(record) => {
                let record: Document = serde_json::from_value(record.clone())
                    .map_err(|_| invalid("原文档缺少版本信息"))?;
                if record.index != index {
                    return Err(invalid("文档所属索引已更改"));
                }
                (record.id, Some((record.seq_no, record.primary_term)))
            }
            None => {
                let id = replacement
                    .as_ref()
                    .and_then(|record| record.get("_id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("新增文档须提供字符串 _id 与对象 _source"))?;
                (id.to_owned(), None)
            }
        };
        document_id(&id)?;
        let source = replacement
            .as_ref()
            .map(|record| {
                if record.get("_id").and_then(Value::as_str) != Some(&id) {
                    return Err(invalid("修改时须保留文档 _id"));
                }
                record
                    .get("_source")
                    .filter(|value| value.is_object())
                    .ok_or_else(|| invalid("请输入文档 _source 对象"))
            })
            .transpose()?;
        self.elastic_index_structure(index).await?;
        let mut request = match (source, version) {
            (Some(source), None) => self
                .request(Method::PUT, &[index, "_create", &id])?
                .json(source),
            (Some(source), Some(_)) => self
                .request(Method::PUT, &[index, "_doc", &id])?
                .json(source),
            (None, Some(_)) => self.request(Method::DELETE, &[index, "_doc", &id])?,
            (None, None) => return Err(invalid("请选择要删除的文档")),
        };
        if let Some((seq, term)) = version {
            request = request.query(&[("if_seq_no", seq), ("if_primary_term", term)]);
        }
        let response = request
            .query(&[("refresh", "wait_for")])
            .send()
            .await
            .map_err(|error| {
                if error.is_connect() || error.is_builder() {
                    invalid("无法连接搜索服务")
                } else {
                    Error::SearchWriteUnknown
                }
            })?;
        let status = response.status();
        if status.as_u16() == 409 {
            return Err(invalid("文档已存在或当前版本已变更，请刷新后复核"));
        }
        if status.is_server_error() {
            return Err(Error::SearchWriteUnknown);
        }
        if !status.is_success() {
            return Err(invalid(format!("写入失败（HTTP {}）", status.as_u16())));
        }
        let body = http_client::bounded_body(response, 64 * 1024)
            .await
            .map_err(|_| Error::SearchWriteUnknown)?;
        let result: WriteResult =
            serde_json::from_slice(&body).map_err(|_| Error::SearchWriteUnknown)?;
        if result.index != index
            || result.id != id
            || !matches!(result.result.as_str(), "created" | "updated" | "deleted")
        {
            return Err(Error::SearchWriteUnknown);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct ResolvedIndices {
    #[serde(default)]
    indices: Vec<IndexName>,
}

#[derive(Deserialize)]
struct IndexName {
    name: String,
}

#[derive(Serialize, Deserialize)]
struct Document {
    #[serde(rename = "_index")]
    index: String,
    #[serde(rename = "_id")]
    id: String,
    #[serde(rename = "_source")]
    source: Value,
    #[serde(default, rename = "_seq_no")]
    seq_no: u64,
    #[serde(default, rename = "_primary_term")]
    primary_term: u64,
}

impl Document {
    fn into_value(self, index: &str) -> Result<Value> {
        if self.index != index {
            return Err(invalid("返回的文档不属于所选索引"));
        }
        Ok(serde_json::to_value(self)?)
    }
}

#[derive(Deserialize)]
struct WriteResult {
    #[serde(rename = "_index")]
    index: String,
    #[serde(rename = "_id")]
    id: String,
    result: String,
}

#[derive(Deserialize)]
struct SearchResponse {
    #[serde(default)]
    timed_out: bool,
    #[serde(default)]
    hits: Hits,
}

#[derive(Default, Deserialize)]
struct Hits {
    #[serde(default)]
    total: Option<Total>,
    hits: Vec<Document>,
}

#[derive(Deserialize)]
struct Total {
    #[serde(default)]
    value: u64,
}

fn mapping_columns(response: &Value, index: &str) -> Result<Vec<ObjectColumn>> {
    let mapping = response
        .get(index)
        .and_then(|info| info.get("mappings"))
        .ok_or_else(|| invalid("索引已更改或当前名称为别名"))?;
    Ok(mapping
        .get("properties")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(name, field)| ObjectColumn {
            name: name.clone(),
            declared_type: field
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("object")
                .into(),
        })
        .collect())
}

fn metadata(uid: String) -> Index {
    Index {
        uid,
        primary_key: Some("_id".into()),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn concrete_index(index: &str) -> Result<()> {
    if index.is_empty()
        || index.starts_with(['-', '_', '+'])
        || matches!(index, "." | "..")
        || index.chars().any(|c| {
            c.is_control() || c.is_whitespace() || c.is_uppercase() || r#"<>*?,:#/\|"%"#.contains(c)
        })
    {
        return Err(invalid("请选择一个具体索引名称"));
    }
    Ok(())
}

fn document_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 512
        || matches!(id, "." | "..")
        || id.chars().any(char::is_control)
    {
        return Err(invalid("文档 _id 无效"));
    }
    Ok(())
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
