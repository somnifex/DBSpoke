use std::{collections::BTreeSet, path::Path, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use crate::meilisearch::{
    ImportedSearch, Index, Page, Search, SearchClient, SearchEngine, SearchPage, Target,
    validate_limit,
};
use crate::{Error, ObjectColumn, Result, gauss, http_client, network_uri, redis_store::Bytes};

pub(crate) fn parse_uri(input: &str, engine: SearchEngine) -> Result<Url> {
    let url = Url::parse(input.trim()).map_err(|_| invalid("消息服务地址无效"))?;
    let valid_scheme = if engine == SearchEngine::Pulsar {
        matches!(url.scheme(), "pulsar" | "pulsar+ssl")
    } else {
        url.scheme() == "rocketmq"
    };
    if !valid_scheme
        || url.host().is_none()
        || url.port() == Some(0)
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
        || input.chars().any(char::is_control)
    {
        return Err(invalid("请输入 Pulsar Broker 或 RocketMQ NameServer 地址"));
    }
    Ok(url)
}

pub(crate) fn import_uri(input: &str, engine: SearchEngine) -> Result<ImportedSearch> {
    let mut url = parse_uri(input, engine)?;
    let user = network_uri::decode(url.username())?;
    let key = url.password().map(network_uri::decode).transpose()?;
    url.set_password(None)
        .map_err(|_| invalid("消息服务地址无效"))?;
    url.set_username("")
        .map_err(|_| invalid("消息服务地址无效"))?;
    Ok(ImportedSearch {
        target: Target {
            endpoint: url.into(),
            engine,
            user,
            namespace: String::new(),
            database: String::new(),
            ca_file: None,
        },
        api_key: key,
    })
}

pub(crate) fn validate(target: &Target, url: &Url, secret: &str) -> Result<()> {
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid("请单独填写消息服务凭据"));
    }
    if target.engine == SearchEngine::Pulsar {
        let tls = url.scheme() == "pulsar+ssl";
        if !target.user.is_empty() || (!tls && (!secret.is_empty() || target.ca_file.is_some())) {
            return Err(invalid("Pulsar Token 和 CA 文件需要 pulsar+ssl:// 连接"));
        }
        if target.database.is_empty() {
            check_topic(target.engine, &target.namespace)?;
        } else {
            let (tenant, namespace) = target
                .namespace
                .split_once('/')
                .ok_or_else(|| invalid("请输入 Pulsar tenant/namespace"))?;
            if !valid_name(tenant) || !valid_name(namespace) {
                return Err(invalid("请输入 Pulsar tenant/namespace"));
            }
            pulsar_admin_url(
                &target.database,
                !secret.is_empty() || target.ca_file.is_some(),
            )?;
        }
    } else {
        if target.ca_file.is_some()
            || target.user.is_empty() != secret.is_empty()
            || !valid_name(&target.namespace)
        {
            return Err(invalid(
                "请填写 RocketMQ 独立取样组，并核对访问密钥和连接方式",
            ));
        }
        if !target.database.is_empty() {
            let proxy = parse_uri(&target.database, SearchEngine::Rocketmq)
                .map_err(|_| invalid("请输入 RocketMQ Remoting Proxy 地址"))?;
            if !proxy.username().is_empty() || proxy.password().is_some() {
                return Err(invalid("请单独填写 RocketMQ 凭据"));
            }
        }
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Request<'a> {
    driver: SearchEngine,
    endpoint: &'a str,
    proxy: &'a str,
    host: &'a str,
    port: u16,
    user: &'a str,
    password: &'a str,
    ca_file: Option<&'a Path>,
    group: &'a str,
    operation: &'a str,
    topic: &'a str,
    queue: &'a str,
    start: &'a str,
    key: &'a str,
    tag: &'a str,
    payload: &'a str,
    offset: u32,
    limit: u32,
}

#[derive(Deserialize)]
struct Reply {
    code: String,
    total: u64,
    entries: Option<Vec<String>>,
    rows: Option<Vec<Value>>,
    receipt: Option<PublishReceipt>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublishReceipt {
    message_id: Option<String>,
    queue: Option<String>,
    offset: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Publish {
    payload: Bytes,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    tag: Option<String>,
}

impl SearchClient {
    pub(crate) async fn test_pulsar_namespace(&self) -> Result<()> {
        let page = self.pulsar_topics(0, 1).await?;
        if let Some(topic) = page.results.first() {
            send(self.message_request("queues", &topic.uid, 0, 1)).await?;
        } else {
            // The public SDK requires a topic for a broker metadata request.
            let broker = self.service_endpoint();
            let host = broker
                .host_str()
                .unwrap_or_default()
                .trim_matches(['[', ']']);
            let port = broker.port().unwrap_or(if broker.scheme() == "pulsar+ssl" {
                6651
            } else {
                6650
            });
            tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::TcpStream::connect((host, port)),
            )
            .await
            .ok()
            .and_then(std::result::Result::ok)
            .ok_or_else(|| invalid("Pulsar 管理接口可用，但无法连接 Broker 地址"))?;
        }
        Ok(())
    }

    fn message_request<'a>(
        &'a self,
        operation: &'a str,
        topic: &'a str,
        offset: u32,
        limit: u32,
    ) -> Request<'a> {
        let url = self.service_endpoint();
        let (user, password) = self.service_credentials();
        Request {
            driver: self.engine(),
            endpoint: url.as_str(),
            proxy: if self.engine() == SearchEngine::Rocketmq {
                &self.database
            } else {
                ""
            },
            host: url.host_str().unwrap_or_default().trim_matches(['[', ']']),
            port: url.port().unwrap_or(9876),
            user,
            password,
            ca_file: self.native_ca_file.as_deref(),
            group: &self.namespace,
            operation,
            topic,
            queue: "",
            start: "",
            key: "",
            tag: "",
            payload: "",
            offset,
            limit,
        }
    }

    pub(crate) async fn message_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        if self.engine() == SearchEngine::Pulsar && !self.database.is_empty() {
            return self.pulsar_topics(offset, limit).await;
        }
        let reply = send(self.message_request("topics", &self.namespace, offset, limit)).await?;
        Ok(Page {
            results: reply
                .entries
                .unwrap_or_default()
                .into_iter()
                .map(topic_index)
                .collect(),
            offset,
            limit,
            total: reply.total,
        })
    }

    pub(crate) async fn test_rocket_proxy(&self) -> Result<()> {
        let catalog = self.message_indexes(0, 1).await?;
        if let Some(topic) = catalog.results.first() {
            send(self.message_request("queues", &topic.uid, 0, 1)).await?;
        } else {
            let proxy = parse_uri(&self.database, SearchEngine::Rocketmq)?;
            let host = proxy
                .host_str()
                .unwrap_or_default()
                .trim_matches(['[', ']']);
            tokio::time::timeout(
                Duration::from_secs(5),
                tokio::net::TcpStream::connect((host, proxy.port().unwrap_or(8080))),
            )
            .await
            .ok()
            .and_then(std::result::Result::ok)
            .ok_or_else(|| invalid("主题目录可用，但无法连接 RocketMQ Proxy"))?;
        }
        Ok(())
    }

    async fn pulsar_topics(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        let (_, token) = self.service_credentials();
        let url = pulsar_admin_url(
            &self.database,
            !token.is_empty() || self.native_ca_file.is_some(),
        )?;
        let client =
            http_client::direct_client(self.native_ca_file.as_deref(), Duration::from_secs(10))?;
        let (tenant, namespace) = self
            .namespace
            .split_once('/')
            .ok_or_else(|| invalid("请输入 Pulsar tenant/namespace"))?;
        let list = |domain: &'static str, partitioned: bool| {
            let client = &client;
            let mut endpoint = url.clone();
            async move {
                {
                    let mut path = endpoint
                        .path_segments_mut()
                        .map_err(|_| invalid("Pulsar 管理地址无效"))?;
                    path.pop_if_empty()
                        .extend(["admin", "v2", domain, tenant, namespace]);
                    if partitioned {
                        path.push("partitioned");
                    }
                }
                let mut request = client.get(endpoint);
                if !token.is_empty() {
                    request = request.bearer_auth(token);
                }
                let response = request
                    .send()
                    .await
                    .map_err(|_| invalid("无法连接 Pulsar 管理接口"))?;
                if !response.status().is_success() {
                    return Err(invalid("Pulsar 管理接口拒绝读取主题"));
                }
                let body = http_client::bounded_body(response, 1024 * 1024).await?;
                serde_json::from_slice::<Vec<String>>(&body)
                    .map_err(|_| invalid("Pulsar 管理接口返回了无效主题列表"))
            }
        };
        let (persistent, persistent_partitions, ephemeral, ephemeral_partitions) = tokio::try_join!(
            list("persistent", false),
            list("persistent", true),
            list("non-persistent", false),
            list("non-persistent", true),
        )?;
        let partitions: BTreeSet<_> = persistent_partitions
            .into_iter()
            .chain(ephemeral_partitions)
            .collect();
        let mut topics = BTreeSet::new();
        for topic in persistent.into_iter().chain(ephemeral) {
            if let Some((base, number)) = topic.rsplit_once("-partition-")
                && number.parse::<u32>().is_ok()
                && partitions.contains(base)
            {
                continue;
            }
            topics.insert(topic);
        }
        topics.extend(partitions);
        topics.retain(|topic| self.validate_message_topic(topic).is_ok());
        Ok(Page {
            total: topics.len() as u64,
            results: topics
                .into_iter()
                .skip(offset as usize)
                .take(limit as usize)
                .map(topic_index)
                .collect(),
            offset,
            limit,
        })
    }

    pub(crate) fn message_structure(&self, topic: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        self.validate_message_topic(topic)?;
        let fields: &[&str] = if self.engine() == SearchEngine::Pulsar {
            &[
                "topic",
                "partition",
                "messageId",
                "timestampMs",
                "key",
                "payload",
            ]
        } else {
            &[
                "topic",
                "queue",
                "messageId",
                "offset",
                "timestampMs",
                "key",
                "tag",
                "payload",
            ]
        };
        Ok((
            topic_index(topic.into()),
            fields
                .iter()
                .map(|name| ObjectColumn {
                    name: (*name).into(),
                    declared_type: match *name {
                        "timestampMs" => "时间戳（毫秒）",
                        "offset" => "队列偏移（64 位整数文本）",
                        "payload" => "载荷（UTF-8 或十六进制）",
                        "queue" => "Broker / 队列号",
                        "partition" => "分区地址",
                        _ => "文本",
                    }
                    .into(),
                })
                .collect(),
        ))
    }

    pub(crate) async fn message_search(&self, topic: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        self.validate_message_topic(topic)?;
        let queue = search.text.trim();
        if search.fields.is_some()
            || (queue.is_empty() && search.filter.is_some())
            || (!queue.is_empty() && search.offset != 0)
        {
            return Err(invalid("请选择队列或分区，再指定起始位置"));
        }
        let mut request = self.message_request("queues", topic, search.offset, search.limit);
        if !queue.is_empty() {
            let start = search
                .filter
                .as_ref()
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim();
            let start = if self.engine() == SearchEngine::Pulsar {
                match start {
                    "" | "earliest" => "earliest",
                    "latest" => "latest",
                    _ => return Err(invalid("Pulsar 起点请输入 earliest 或 latest")),
                }
            } else {
                if start.parse::<i64>().is_err() || !start.bytes().all(|byte| byte.is_ascii_digit())
                {
                    return Err(invalid("RocketMQ 起始偏移须为非负整数"));
                }
                start
            };
            request.operation = "read";
            request.queue = queue;
            request.start = start;
        }
        let reply = send(request).await?;
        let hits = if queue.is_empty() {
            let field = if self.engine() == SearchEngine::Pulsar {
                "partition"
            } else {
                "queue"
            };
            reply
                .entries
                .unwrap_or_default()
                .into_iter()
                .map(|entry| serde_json::json!({"topic": topic, (field): entry}))
                .collect()
        } else {
            reply.rows.unwrap_or_default()
        };
        Ok(SearchPage {
            hits,
            offset: search.offset,
            limit: search.limit,
            estimated_total_hits: reply.total,
        })
    }

    pub async fn message_publish(
        &self,
        topic: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<Option<PublishReceipt>> {
        if !matches!(self.engine(), SearchEngine::Pulsar | SearchEngine::Rocketmq) {
            return Err(invalid("该连接不支持此消息发布方式"));
        }
        self.validate_message_topic(topic)?;
        if self.is_read_only() || original.is_some() {
            return Err(invalid("请从可写连接发布新消息"));
        }
        let message: Publish =
            serde_json::from_value(replacement.ok_or_else(|| invalid("请输入消息"))?)
                .map_err(|_| invalid("请输入键、标签或 utf8 / hex 消息载荷"))?;
        let key = message.key.as_deref().unwrap_or_default();
        let tag = message.tag.as_deref().unwrap_or_default();
        let payload = Zeroizing::new(message.payload.decode()?);
        if payload.len() > 1024 * 1024
            || key.len() > 256
            || tag.len() > 128
            || key.chars().chain(tag.chars()).any(char::is_control)
            || (self.engine() == SearchEngine::Pulsar && !tag.is_empty())
        {
            return Err(invalid("消息键、标签或载荷超出该协议的提交范围"));
        }
        let payload = Zeroizing::new(STANDARD.encode(payload.as_slice()));
        let mut request = self.message_request("publish", topic, 0, 1);
        request.key = key;
        request.tag = tag;
        request.payload = &payload;
        send(request).await.map(|reply| reply.receipt)
    }

    fn validate_message_topic(&self, topic: &str) -> Result<()> {
        check_topic(self.engine(), topic)?;
        if self.engine() == SearchEngine::Pulsar {
            let allowed = if self.database.is_empty() {
                topic == self.namespace
            } else {
                topic
                    .split_once("://")
                    .and_then(|(_, path)| path.rsplit_once('/'))
                    .is_some_and(|(namespace, _)| namespace == self.namespace)
            };
            if !allowed {
                return Err(invalid("请选择此 Pulsar 连接范围内的主题"));
            }
        }
        Ok(())
    }
}

fn pulsar_admin_url(value: &str, requires_tls: bool) -> Result<Url> {
    let invalid_url =
        || invalid("请输入 Pulsar 管理 HTTP 地址，使用 Token 或 CA 文件时需启用 HTTPS");
    let url = Url::parse(value).map_err(|_| invalid_url())?;
    if !matches!(url.scheme(), "http" | "https")
        || (requires_tls && url.scheme() != "https")
        || url.host().is_none()
        || url.port() == Some(0)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || value.chars().any(char::is_control)
    {
        return Err(invalid_url());
    }
    Ok(url)
}

async fn send(request: Request<'_>) -> Result<Reply> {
    let mut process = gauss::Connection::spawn()?;
    // The RocketMQ 4.x SDK long-polls empty queues for up to 20 seconds.
    let timeout = if request.driver == SearchEngine::Rocketmq
        && request.proxy.is_empty()
        && request.operation == "read"
    {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(18)
    };
    let result = tokio::time::timeout(timeout, async {
        process.send(&request).await?;
        process.receive::<Reply>().await
    })
    .await;
    let publish = request.operation == "publish";
    let reply = match result {
        Ok(Ok(reply)) => reply,
        _ if publish => return Err(Error::SearchWriteUnknown),
        _ => return Err(invalid("消息服务请求超时或连接中断")),
    };
    match reply.code.as_str() {
        "" => Ok(reply),
        "UNKNOWN" => Err(Error::SearchWriteUnknown),
        "CONNECT" => Err(invalid("无法连接消息服务，请核对地址和凭据")),
        "TOPIC" => Err(invalid("无法读取主题，请核对主题名称和权限")),
        "QUEUE" => Err(invalid("请选择该主题中的队列或分区")),
        "OFFSET" => Err(invalid("偏移超出队列保留范围")),
        "PRODUCER" => Err(invalid("无法建立发布会话")),
        "LIMIT" => Err(invalid("消息超过显示大小上限")),
        _ => Err(invalid("消息服务拒绝或中断请求")),
    }
}

fn check_topic(engine: SearchEngine, topic: &str) -> Result<()> {
    let valid = if engine == SearchEngine::Pulsar {
        topic
            .strip_prefix("persistent://")
            .or_else(|| topic.strip_prefix("non-persistent://"))
            .is_some_and(|path| {
                let parts: Vec<_> = path.split('/').collect();
                parts.len() == 3 && parts.into_iter().all(valid_name)
            })
    } else {
        valid_name(topic)
    };
    if valid {
        Ok(())
    } else {
        Err(invalid(
            "消息主题名称无效，Pulsar 需要完整的 tenant/namespace/topic 地址",
        ))
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'%'))
}

fn topic_index(uid: String) -> Index {
    Index {
        uid,
        primary_key: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
