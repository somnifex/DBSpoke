use std::{io::Read, time::Duration};

use rdkafka::{
    ClientConfig, Message, Offset, TopicPartitionList,
    config::RDKafkaLogLevel,
    consumer::{BaseConsumer, Consumer},
    error::{KafkaError, RDKafkaErrorCode},
    producer::{FutureProducer, FutureRecord},
};
use reqwest::Url;
use serde_json::{Value, json};

use crate::meilisearch::{
    ImportedSearch, Index, Page, Search, SearchClient, SearchEngine, SearchPage, Target,
    validate_limit,
};
use crate::{Error, ObjectColumn, Result, network_uri, redis_store::Bytes};

const TIMEOUT: Duration = Duration::from_secs(6);
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

pub(crate) fn parse_uri(input: &str) -> Result<network_uri::SeedUri> {
    let bad = || invalid("请输入 kafka:// 或 kafkas:// 开头的代理地址");
    let seeds = network_uri::SeedUri::parse(input, &["kafka", "kafkas"]).map_err(|_| bad())?;
    if !matches!(seeds.url.path(), "" | "/") || seeds.url.query().is_some() {
        return Err(bad());
    }
    Ok(seeds)
}

pub(crate) fn import_uri(input: &str) -> Result<ImportedSearch> {
    let seeds = parse_uri(input)?;
    let user = network_uri::decode(seeds.url.username())?;
    let api_key = seeds.url.password().map(network_uri::decode).transpose()?;
    Ok(ImportedSearch {
        target: Target {
            endpoint: seeds.base(),
            engine: SearchEngine::Kafka,
            database: if user.is_empty() { "" } else { "SCRAM-SHA-512" }.into(),
            user,
            namespace: String::new(),
            ca_file: None,
        },
        api_key,
    })
}

pub(crate) fn validate_target(target: &Target, endpoint: &Url, password: &str) -> Result<()> {
    if !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || !target.namespace.is_empty()
    {
        return Err(invalid("请单独填写 Kafka 凭据"));
    }
    let tls = endpoint.scheme() == "kafkas";
    match target.database.as_str() {
        "" if target.user.is_empty() && password.is_empty() => {}
        "SCRAM-SHA-256" | "SCRAM-SHA-512" if !target.user.is_empty() && !password.is_empty() => {}
        "PLAIN" if tls && !target.user.is_empty() && !password.is_empty() => {}
        _ => return Err(invalid("请核对 Kafka 认证机制、凭据和 TLS 设置")),
    }
    if (!tls && target.ca_file.is_some()) || target.user.contains('\0') || password.contains('\0') {
        return Err(invalid("Kafka CA 文件仅用于 TLS 连接，请核对凭据格式"));
    }
    Ok(())
}

impl SearchClient {
    fn kafka_config(&self) -> Result<ClientConfig> {
        let tls = self.service_endpoint().scheme() == "kafkas";
        let (user, password) = self.service_credentials();
        let mut config = ClientConfig::new();
        config
            .set_log_level(RDKafkaLogLevel::Emerg)
            .set("bootstrap.servers", &self.seed_addresses)
            .set("allow.auto.create.topics", "false")
            .set("socket.timeout.ms", "5000")
            .set(
                "security.protocol",
                match (tls, user.is_empty()) {
                    (false, true) => "PLAINTEXT",
                    (true, true) => "SSL",
                    (false, false) => "SASL_PLAINTEXT",
                    (true, false) => "SASL_SSL",
                },
            );
        if !user.is_empty() {
            config
                .set("sasl.mechanism", &self.database)
                .set("sasl.username", user)
                .set("sasl.password", password);
        }
        if let Some(file) = &self.native_ca_file {
            let mut pem = String::new();
            std::fs::File::open(file)
                .and_then(|file| file.take(1024 * 1024 + 1).read_to_string(&mut pem))
                .map_err(|_| invalid("无法读取 Kafka CA 文件"))?;
            if pem.is_empty() || pem.len() > 1024 * 1024 {
                return Err(invalid("Kafka CA 文件大小无效"));
            }
            config.set("ssl.ca.pem", pem);
        }
        Ok(config)
    }

    fn kafka_consumer(&self) -> Result<BaseConsumer> {
        self.kafka_config()?
            .set(
                "group.id",
                format!("dbspoke-inspect-{}", uuid::Uuid::new_v4()),
            )
            .set("enable.auto.commit", "false")
            .set("enable.auto.offset.store", "false")
            .set("auto.offset.reset", "error")
            .set("fetch.max.bytes", MAX_MESSAGE_BYTES.to_string())
            .set(
                "receive.message.max.bytes",
                (MAX_MESSAGE_BYTES * 2).to_string(),
            )
            .set("isolation.level", "read_committed")
            .create()
            .map_err(|_| invalid("无法初始化 Kafka 读取客户端，请核对 TLS 和认证"))
    }

    pub(crate) async fn kafka_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        let consumer = self.kafka_consumer()?;
        blocking(move || {
            let metadata = consumer
                .fetch_metadata(None, TIMEOUT)
                .map_err(metadata_error)?;
            let mut topics: Vec<_> = metadata
                .topics()
                .iter()
                .filter(|topic| topic.error().is_none() && !topic.name().starts_with("__"))
                .map(|topic| topic.name())
                .collect();
            topics.sort_unstable();
            Ok(Page {
                total: topics.len() as u64,
                results: topics
                    .into_iter()
                    .skip(offset as usize)
                    .take(limit as usize)
                    .map(topic_index)
                    .collect(),
                limit,
                offset,
            })
        })
        .await
    }

    pub(crate) fn kafka_structure(&self, topic: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        check_topic(topic)?;
        let fields = [
            "topic",
            "partition",
            "offset",
            "timestampMs",
            "key",
            "payload",
        ];
        Ok((
            topic_index(topic),
            fields
                .into_iter()
                .map(|name| ObjectColumn {
                    name: name.into(),
                    declared_type: "Kafka".into(),
                })
                .collect(),
        ))
    }

    pub(crate) async fn kafka_search(&self, topic: &str, search: Search) -> Result<SearchPage> {
        validate_limit(search.limit)?;
        check_topic(topic)?;
        if search.fields.is_some() || (!search.text.trim().is_empty() && search.offset != 0) {
            return Err(invalid("请使用分区与偏移读取 Kafka 消息"));
        }
        let start_offset = search
            .filter
            .as_ref()
            .map(|value| {
                value
                    .as_str()
                    .and_then(|value| value.trim().parse::<i64>().ok())
                    .filter(|offset| *offset >= 0)
                    .ok_or_else(|| invalid("Kafka 起始偏移须为非负整数"))
            })
            .transpose()?;
        if search.text.trim().is_empty() && start_offset.is_some() {
            return Err(invalid("指定起始偏移时须填写 Kafka 分区"));
        }
        let consumer = self.kafka_consumer()?;
        let topic = topic.to_owned();
        let multiple_seeds = self.seed_addresses.contains(',');
        blocking(move || {
            let mut hits = Vec::new();
            if search.text.trim().is_empty() {
                let metadata = consumer.fetch_metadata(None, TIMEOUT).map_err(metadata_error)?;
                let topic = metadata.topics().iter().find(|entry| entry.name() == topic && entry.error().is_none())
                    .ok_or_else(|| invalid("Kafka 主题已变更或当前无权访问"))?;
                let mut partitions: Vec<_> = topic.partitions().iter().map(|partition| partition.id()).collect();
                partitions.sort_unstable();
                let estimated_total_hits = partitions.len() as u64;
                hits.extend(partitions.into_iter().skip(search.offset as usize).take(search.limit as usize)
                    .map(|partition| json!({"topic": topic.name(), "partition": partition})));
                return Ok(SearchPage { hits, offset: search.offset, limit: search.limit, estimated_total_hits });
            }
            let partition = search.text.trim().parse::<i32>().ok().filter(|n| *n >= 0)
                .ok_or_else(|| invalid("Kafka 分区须为非负整数"))?;
            let (first, end) = consumer.fetch_watermarks(&topic, partition, TIMEOUT)
                .map_err(|_| invalid("无法读取该 Kafka 分区的偏移范围"))?;
            let start = match start_offset {
                None => end.saturating_sub(i64::from(search.limit)).max(first),
                Some(value) if (first..=end).contains(&value) => value,
                Some(_) => return Err(invalid("请求偏移超出 Kafka 当前分区范围")),
            };
            if start < end {
                let mut assignment = TopicPartitionList::new();
                assignment.add_partition_offset(&topic, partition, Offset::Offset(start))
                    .and_then(|_| consumer.assign(&assignment))
                    .map_err(|_| invalid("无法分配 Kafka 分区"))?;
                let deadline = std::time::Instant::now() + Duration::from_secs(3);
                let mut bytes = 0;
                let mut awaiting_recovery = false;
                while hits.len() < search.limit as usize {
                    let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                    if remaining.is_zero() { break; }
                    let Some(message) = consumer.poll(remaining) else { break; };
                    let message = match message {
                        Ok(message) => message,
                        // 取得偏移后，队列中仍可能有其他引导节点的连接错误。
                        Err(KafkaError::MessageConsumption(
                            RDKafkaErrorCode::BrokerTransportFailure
                            | RDKafkaErrorCode::Resolve
                            | RDKafkaErrorCode::AllBrokersDown,
                        )) if multiple_seeds => {
                            awaiting_recovery = true;
                            continue;
                        }
                        Err(_) => return Err(invalid("Kafka 分区读取失败")),
                    };
                    awaiting_recovery = false;
                    if message.offset() >= end { break; }
                    let row = json!({
                        "topic": message.topic(), "partition": message.partition(), "offset": message.offset().to_string(),
                        "timestampMs": message.timestamp().to_millis(),
                        "key": message.key().map(|bytes| Bytes::encode(bytes.to_vec())),
                        "payload": message.payload().map(|bytes| Bytes::encode(bytes.to_vec())),
                    });
                    bytes += row.to_string().len();
                    if bytes > 8 * MAX_MESSAGE_BYTES {
                        if hits.is_empty() { return Err(invalid("Kafka 消息超过显示大小上限")); }
                        break;
                    }
                    hits.push(row);
                    if message.offset() == end - 1 { break; }
                }
                if awaiting_recovery {
                    return Err(invalid("Kafka 分区读取超时，请核对代理地址与连接状态"));
                }
            }
            Ok(SearchPage { estimated_total_hits: hits.len() as u64, hits, offset: 0, limit: search.limit })
        }).await
    }

    pub(crate) async fn kafka_publish(
        &self,
        topic: &str,
        original: Option<&Value>,
        record: Option<Value>,
    ) -> Result<()> {
        check_topic(topic)?;
        if self.is_read_only() || original.is_some() {
            return Err(invalid("请从可写连接发布 Kafka 消息"));
        }
        let record = record.ok_or_else(|| invalid("请输入 Kafka 消息"))?;
        let payload =
            binary_field(&record, "payload")?.ok_or_else(|| invalid("请输入 Kafka 消息载荷"))?;
        let key = binary_field(&record, "key")?;
        if payload.len() + key.as_ref().map_or(0, Vec::len) > MAX_MESSAGE_BYTES - 1024 {
            return Err(invalid("Kafka 消息超过发布大小上限"));
        }
        let partition = record
            .get("partition")
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_i64()
                    .and_then(|n| i32::try_from(n).ok())
                    .filter(|n| *n >= 0)
                    .ok_or_else(|| invalid("Kafka 分区须为非负整数"))
            })
            .transpose()?;
        let producer: FutureProducer = self
            .kafka_config()?
            .set("acks", "all")
            .set("enable.idempotence", "false")
            .set("enable.gapless.guarantee", "false")
            .set("message.send.max.retries", "0")
            .set("message.timeout.ms", "6000")
            .set("message.max.bytes", MAX_MESSAGE_BYTES.to_string())
            .create()
            .map_err(|_| invalid("无法初始化 Kafka 发布客户端，请核对 TLS 和认证"))?;
        let mut entry: FutureRecord<'_, [u8], [u8]> = FutureRecord::to(topic).payload(&payload);
        if let Some(key) = key.as_deref() {
            entry = entry.key(key);
        }
        if let Some(partition) = partition {
            entry = entry.partition(partition);
        }
        let receipt = producer
            .send_result(entry)
            .map_err(|_| invalid("Kafka 客户端拒绝接受发布请求"))?;
        match tokio::time::timeout(Duration::from_secs(8), receipt).await {
            Ok(Ok(Ok(_))) => Ok(()),
            _ => Err(Error::SearchWriteUnknown),
        }
    }
}

fn binary_field(record: &Value, name: &str) -> Result<Option<Vec<u8>>> {
    record
        .get(name)
        .filter(|value| !value.is_null())
        .map(|value| {
            let encoded: Bytes = serde_json::from_value(value.clone())
                .map_err(|_| invalid("Kafka 消息使用 utf8 或 hex 编码"))?;
            encoded.decode()
        })
        .transpose()
}

async fn blocking<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(operation)
        .await
        .map_err(|_| invalid("Kafka 客户端任务中断"))?
}

fn topic_index(topic: &str) -> Index {
    Index {
        uid: topic.into(),
        primary_key: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn check_topic(topic: &str) -> Result<()> {
    if topic.is_empty()
        || topic.len() > 249
        || topic.starts_with("__")
        || matches!(topic, "." | "..")
        || !topic
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(invalid("请选择有效的 Kafka 主题"));
    }
    Ok(())
}

fn metadata_error(_: rdkafka::error::KafkaError) -> Error {
    invalid("无法读取 Kafka 元数据，请核对代理、通告地址、TLS 和认证")
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
