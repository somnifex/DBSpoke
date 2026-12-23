use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::meilisearch::{Index, Page, Search, SearchClient, SearchPage, validate_limit};
use crate::{Error, ObjectColumn, Result, admin_http as http, redis_store::Bytes};

const SERVICE: &str = "RabbitMQ";
const QUEUES: &str = "队列";
const EXCHANGES: &str = "交换机";

#[derive(Deserialize)]
struct ListedPage {
    items: Vec<Value>,
    filtered_count: Option<u64>,
    total_count: u64,
}

impl SearchClient {
    fn rabbit_vhost(&self) -> &str {
        if self.namespace.is_empty() {
            "/"
        } else {
            &self.namespace
        }
    }

    pub(crate) async fn rabbit_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let request = self.request(Method::GET, &["api", "vhosts", self.rabbit_vhost()])?;
        http::json::<Value>(http::response(request, SERVICE, false).await?, false).await?;
        let results = [QUEUES, EXCHANGES]
            .into_iter()
            .skip(offset as usize)
            .take(limit as usize)
            .map(index)
            .collect();
        Ok(Page {
            results,
            total: 2,
            offset,
            limit,
        })
    }

    pub(crate) fn rabbit_structure(&self, section: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        let fields: &[&str] = match section {
            QUEUES => &["name", "vhost", "type", "durable", "messages", "consumers"],
            EXCHANGES => &["name", "vhost", "type", "durable", "internal"],
            _ => return Err(invalid("请选择队列或交换机")),
        };
        let columns = fields
            .iter()
            .map(|name| ObjectColumn {
                name: (*name).into(),
                declared_type: "JSON".into(),
            })
            .collect();
        Ok((index(section), columns))
    }

    pub(crate) async fn rabbit_search(&self, section: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        if search.fields.is_some() || !search.offset.is_multiple_of(search.limit) {
            return Err(invalid("请按 RabbitMQ 页边界分页"));
        }
        let object = area(section)?;
        let (hits, total) = if let Some(filter) = search.filter {
            if section != QUEUES
                || filter != Value::String("sample".into())
                || search.offset != 0
                || self.is_read_only()
            {
                return Err(invalid("取样需要可写连接，并须从队列显式发起"));
            }
            let queue = search.text.as_str();
            check_name(queue)?;
            let request = self.request(Method::POST, &["api", object, self.rabbit_vhost(), queue, "get"])?
                .json(&json!({ "count": search.limit, "ackmode": "ack_requeue_true", "encoding": "auto", "truncate": 50000 }));
            let hits: Vec<Value> =
                http::json(http::response(request, SERVICE, false).await?, false).await?;
            let total = hits.len() as u64;
            (hits, total)
        } else {
            let params = [
                ("page", (search.offset / search.limit + 1).to_string()),
                ("page_size", search.limit.to_string()),
                ("pagination", "true".into()),
                ("name", search.text),
                ("use_regex", "false".into()),
            ];
            let request = self
                .request(Method::GET, &["api", object, self.rabbit_vhost()])?
                .query(&params);
            let payload: Value =
                http::json(http::response(request, SERVICE, false).await?, false).await?;
            match payload {
                Value::Array(rows) => {
                    let total = rows.len() as u64;
                    (
                        rows.into_iter()
                            .skip(search.offset as usize)
                            .take(search.limit as usize)
                            .collect(),
                        total,
                    )
                }
                value => {
                    let page: ListedPage = http::value(value, SERVICE)?;
                    (page.items, page.filtered_count.unwrap_or(page.total_count))
                }
            }
        };
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: total,
        })
    }

    pub(crate) async fn rabbit_document(&self, section: &str, name: &str) -> Result<Value> {
        check_name(name)?;
        let request = self.request(
            Method::GET,
            &["api", area(section)?, self.rabbit_vhost(), name],
        )?;
        http::json(http::response(request, SERVICE, false).await?, false).await
    }

    pub(crate) async fn rabbit_publish(
        &self,
        section: &str,
        original: Option<&Value>,
        record: Option<Value>,
    ) -> Result<()> {
        if self.is_read_only() || original.is_some() || section != EXCHANGES {
            return Err(invalid("请在可写连接的交换机页面发布消息"));
        }
        let record = record.ok_or_else(|| invalid("请输入 RabbitMQ 消息"))?;
        let exchange = record
            .get("exchange")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("请填写 exchange"))?;
        let exchange = if exchange.is_empty() {
            "amq.default"
        } else {
            exchange
        };
        check_name(exchange)?;
        let routing_key = record
            .get("routingKey")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("请填写 routingKey"))?;
        let payload: Bytes =
            http::value(record.get("payload").cloned().unwrap_or_default(), SERVICE)?;
        let properties = record
            .get("properties")
            .cloned()
            .unwrap_or_else(|| json!({}));
        if !properties.is_object() {
            return Err(invalid("请输入 JSON 消息属性对象"));
        }
        let request = self.request(Method::POST, &["api", "exchanges", self.rabbit_vhost(), exchange, "publish"])?
            .json(&json!({ "routing_key": routing_key, "properties": properties, "payload": STANDARD.encode(payload.decode()?), "payload_encoding": "base64" }));
        let result: Value = http::json(http::response(request, SERVICE, true).await?, true).await?;
        match result.get("routed").and_then(Value::as_bool) {
            Some(true) => Ok(()),
            Some(false) => Err(invalid("消息未路由到任何队列")),
            None => Err(Error::SearchWriteUnknown),
        }
    }
}

fn check_name(name: &str) -> Result<()> {
    if matches!(name, "" | "." | "..") || name.chars().any(char::is_control) {
        return Err(invalid("请输入有效的 RabbitMQ 队列或交换机名称"));
    }
    Ok(())
}

fn area(section: &str) -> Result<&'static str> {
    match section {
        QUEUES => Ok("queues"),
        EXCHANGES => Ok("exchanges"),
        _ => Err(invalid("请选择队列或交换机")),
    }
}

fn index(name: &str) -> Index {
    Index {
        uid: name.into(),
        primary_key: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
