use reqwest::{Method, RequestBuilder};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Error, ObjectColumn, Result, http_client,
    meilisearch::{Index, Page, Search, SearchClient, SearchPage, validate_limit},
};

impl SearchClient {
    pub(crate) async fn weaviate_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let mut schema: Schema = self
            .receive(self.request(Method::GET, &["v1", "schema"])?)
            .await?;
        schema
            .classes
            .sort_by(|left, right| left.class.cmp(&right.class));
        Ok(Page {
            total: schema.classes.len() as u64,
            results: schema
                .classes
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .map(|class| index(class.class))
                .collect(),
            offset,
            limit,
        })
    }

    async fn weaviate_class(&self, name: &str) -> Result<Class> {
        if !graphql_name(name) {
            return Err(invalid("Weaviate 集合名称无效"));
        }
        let class: Class = self
            .receive(self.request(Method::GET, &["v1", "schema", name])?)
            .await?;
        if class.class != name {
            return Err(invalid("请选择具体集合"));
        }
        Ok(class)
    }

    pub(crate) async fn weaviate_structure(
        &self,
        name: &str,
    ) -> Result<(Index, Vec<ObjectColumn>)> {
        let class = self.weaviate_class(name).await?;
        Ok(class.structure())
    }

    pub(crate) async fn weaviate_agent_structure(
        &self,
        name: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        if !graphql_name(name) {
            return Ok(None);
        }
        let class: Option<Class> = self
            .receive_catalog(self.request(Method::GET, &["v1", "schema", name])?)
            .await?;
        Ok(class
            .filter(|item| item.class == name)
            .map(Class::structure))
    }
}

impl Class {
    fn structure(self) -> (Index, Vec<ObjectColumn>) {
        let mut fields = vec![ObjectColumn {
            name: "id".into(),
            declared_type: "UUID".into(),
        }];
        fields.extend(self.properties.into_iter().map(|property| ObjectColumn {
            name: property.name,
            declared_type: property.data_type.join(", "),
        }));
        (index(self.class), fields)
    }
}

impl SearchClient {
    fn weaviate_tenant(&self, class: &Class) -> Result<Option<&str>> {
        if !class
            .multi_tenancy_config
            .is_some_and(|configuration| configuration.enabled)
        {
            return Ok(None);
        }
        if self.namespace.is_empty() {
            return Err(invalid("此集合启用了多租户，请先填写租户名"));
        }
        Ok(Some(&self.namespace))
    }

    fn weaviate_request(
        &self,
        method: Method,
        path: &[&str],
        tenant: Option<&str>,
    ) -> Result<RequestBuilder> {
        let request = self.request(method, path)?;
        Ok(match tenant {
            Some(tenant) => request.query(&[("tenant", tenant)]),
            None => request,
        })
    }

    async fn weaviate_object(&self, class: &Class, id: &str) -> Result<Value> {
        uuid::Uuid::parse_str(id).map_err(|_| invalid("请输入有效的 UUID"))?;
        let tenant = self.weaviate_tenant(class)?;
        let value: Value = self
            .receive(
                self.weaviate_request(Method::GET, &["v1", "objects", &class.class, id], tenant)?
                    .query(&[("include", "vector")]),
            )
            .await?;
        if value.get("class").and_then(Value::as_str) != Some(&class.class) {
            return Err(invalid("记录所属集合已经变更"));
        }
        Ok(value)
    }

    pub(crate) async fn weaviate_document(&self, name: &str, id: &str) -> Result<Value> {
        let class = self.weaviate_class(name).await?;
        self.weaviate_object(&class, id).await
    }

    pub(crate) async fn weaviate_search(&self, name: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        let class = self.weaviate_class(name).await?;
        let tenant = self.weaviate_tenant(&class)?;
        let mut hits = if search.text.trim().is_empty() && search.filter.is_none() {
            let page: Objects = self
                .receive(
                    self.weaviate_request(Method::GET, &["v1", "objects"], tenant)?
                        .query(&[("class", name), ("include", "vector")])
                        .query(&[("offset", search.offset), ("limit", search.limit + 1)]),
                )
                .await?;
            page.objects
        } else {
            let mut arguments = vec![
                format!("offset: {}", search.offset),
                format!("limit: {}", search.limit + 1),
            ];
            if let Some(tenant) = tenant {
                arguments.push(format!("tenant: {}", json!(tenant)));
            }
            let near_vector = !search.text.trim().is_empty();
            if near_vector {
                let query: VectorQuery = serde_json::from_str(&search.text)
                    .map_err(|_| invalid("请输入带 vector 字段的 JSON 对象"))?;
                if query.vector.is_empty() || query.vector.iter().any(|value| !value.is_finite()) {
                    return Err(invalid("向量无效"));
                }
                let target = query.using.map_or_else(String::new, |target| {
                    format!(", targetVectors: [{}]", json!(target))
                });
                arguments.push(format!(
                    "nearVector: {{vector: {}{target}}}",
                    json!(query.vector)
                ));
            }
            if let Some(filter) = search.filter {
                let filter: Filter = match filter {
                    Value::String(text) => serde_json::from_str(&text),
                    value => serde_json::from_value(value),
                }
                .map_err(|_| invalid("请输入 Weaviate JSON 过滤对象"))?;
                arguments.push(format!("where: {}", filter.expression()?));
            }
            let fields = class
                .properties
                .iter()
                .filter(|property| {
                    graphql_name(&property.name)
                        && property.data_type.iter().all(|kind| {
                            matches!(
                                kind.as_str(),
                                "text"
                                    | "text[]"
                                    | "string"
                                    | "string[]"
                                    | "int"
                                    | "int[]"
                                    | "number"
                                    | "number[]"
                                    | "boolean"
                                    | "boolean[]"
                                    | "date"
                                    | "date[]"
                                    | "uuid"
                                    | "uuid[]"
                                    | "blob"
                            )
                        })
                })
                .map(|property| property.name.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let distance = if near_vector { "distance" } else { "" };
            let query = format!(
                "{{ Get {{ {name}({}) {{ {fields} _additional {{ id {distance} }} }} }} }}",
                arguments.join(", ")
            );
            let response: Graphql = self
                .receive(
                    self.request(Method::POST, &["v1", "graphql"])?
                        .json(&json!({"query": query})),
                )
                .await?;
            if !response.errors.is_empty() {
                return Err(invalid("Weaviate 拒绝向量查询或过滤条件"));
            }
            response
                .data
                .and_then(|mut data| data.get_mut("Get")?.get_mut(name).map(Value::take))
                .and_then(|value| value.as_array().cloned())
                .ok_or_else(|| invalid("Weaviate 缺少查询结果"))?
        };
        let total = u64::from(search.offset) + hits.len() as u64;
        hits.truncate(search.limit as usize);
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: total,
        })
    }

    pub(crate) async fn weaviate_edit(
        &self,
        name: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() {
            return Err(invalid("此连接为只读"));
        }
        let class = self.weaviate_class(name).await?;
        let tenant = self.weaviate_tenant(&class)?;
        let id = original
            .or(replacement.as_ref())
            .and_then(|record| record.get("id"))
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("记录须包含 UUID 主键 id"))?;
        uuid::Uuid::parse_str(id).map_err(|_| invalid("请输入有效的 UUID"))?;
        if let Some(original) = original
            && self.weaviate_object(&class, id).await? != *original
        {
            return Err(invalid("记录已经变更，请刷新"));
        }
        let path = ["v1", "objects", name, id];
        let request = if let Some(record) = &replacement {
            if record.get("id").and_then(Value::as_str) != Some(id) {
                return Err(invalid("修改须保留原 ID"));
            }
            let properties = record
                .get("properties")
                .filter(|value| value.is_object())
                .ok_or_else(|| invalid("请输入 properties 对象"))?;
            let mut body = json!({"class": name, "properties": properties});
            if let Some(vector) = record.get("vector") {
                body["vector"] = vector.clone();
            }
            if let Some(vectors) = record.get("vectors") {
                body["vectors"] = vectors.clone();
            }
            if let Some(tenant) = tenant {
                body["tenant"] = json!(tenant);
            }
            if original.is_some() {
                self.weaviate_request(Method::PATCH, &path, tenant)?
                    .json(&body)
            } else {
                body["id"] = json!(id);
                self.request(Method::POST, &["v1", "objects"])?.json(&body)
            }
        } else {
            self.weaviate_request(Method::DELETE, &path, tenant)?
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
                "Weaviate 写入失败（HTTP {}）",
                response.status().as_u16()
            )));
        }
        if original.is_none() {
            let body = http_client::bounded_body(response, 8 * 1024 * 1024)
                .await
                .map_err(|_| Error::SearchWriteUnknown)?;
            let result: Value =
                serde_json::from_slice(&body).map_err(|_| Error::SearchWriteUnknown)?;
            if result.get("id").and_then(Value::as_str) != Some(id) {
                return Err(Error::SearchWriteUnknown);
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct Schema {
    #[serde(default)]
    classes: Vec<Class>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Class {
    class: String,
    #[serde(default)]
    properties: Vec<Property>,
    multi_tenancy_config: Option<MultiTenancy>,
}
#[derive(Clone, Copy, Deserialize)]
struct MultiTenancy {
    enabled: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Property {
    name: String,
    data_type: Vec<String>,
}
#[derive(Deserialize)]
struct Objects {
    #[serde(default)]
    objects: Vec<Value>,
}
#[derive(Deserialize)]
struct Graphql {
    data: Option<Value>,
    #[serde(default)]
    errors: Vec<Value>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VectorQuery {
    vector: Vec<f32>,
    using: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Filter {
    path: Vec<String>,
    operator: FilterOperator,
    value_text: Option<String>,
    value_number: Option<f64>,
    value_int: Option<i64>,
    value_boolean: Option<bool>,
    value_date: Option<String>,
}
#[derive(Deserialize)]
enum FilterOperator {
    Equal,
    NotEqual,
    GreaterThan,
    GreaterThanEqual,
    LessThan,
    LessThanEqual,
    Like,
}
impl Filter {
    fn expression(self) -> Result<String> {
        let operator = match self.operator {
            FilterOperator::Equal => "Equal",
            FilterOperator::NotEqual => "NotEqual",
            FilterOperator::GreaterThan => "GreaterThan",
            FilterOperator::GreaterThanEqual => "GreaterThanEqual",
            FilterOperator::LessThan => "LessThan",
            FilterOperator::LessThanEqual => "LessThanEqual",
            FilterOperator::Like => "Like",
        };
        let values = [
            ("valueText", self.value_text.map(Value::from)),
            ("valueNumber", self.value_number.map(Value::from)),
            ("valueInt", self.value_int.map(Value::from)),
            ("valueBoolean", self.value_boolean.map(Value::from)),
            ("valueDate", self.value_date.map(Value::from)),
        ];
        let mut values = values
            .into_iter()
            .filter_map(|(kind, value)| value.map(|value| (kind, value)));
        let (kind, value) = values
            .next()
            .ok_or_else(|| invalid("过滤条件须包含一个类型化值"))?;
        if self.path.is_empty() || values.next().is_some() || value.is_null() {
            return Err(invalid("过滤字段或类型化值无效"));
        }
        Ok(format!(
            "{{path: {}, operator: {operator}, {kind}: {value}}}",
            json!(self.path)
        ))
    }
}

fn graphql_name(name: &str) -> bool {
    let mut chars = name.bytes();
    chars
        .next()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && chars.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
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
