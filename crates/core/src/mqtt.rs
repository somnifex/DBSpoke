use std::{io::Read, time::Duration};

use reqwest::Url;
use rumqttc::{
    AsyncClient, Event, EventLoop, Incoming, MqttOptions, QoS, SubscribeReasonCode, Transport,
    v5::{
        self,
        mqttbytes::{
            QoS as QoS5,
            v5::{ConnectReturnCode, PubAckReason},
        },
    },
};
use serde_json::{Value, json};

use crate::meilisearch::{
    ImportedSearch, Index, Page, Search, SearchClient, SearchEngine, SearchPage, Target,
    validate_limit,
};
use crate::{Error, ObjectColumn, Result, network_uri, redis_store::Bytes};

const TIMEOUT: Duration = Duration::from_secs(8);
const TOPICS: &str = "订阅主题";
const MAX_PACKET_SIZE: u32 = 1024 * 1024;

pub(crate) fn parse_uri(input: &str) -> Result<Url> {
    let bad = || invalid("请输入 mqtt:// 或 mqtts:// 开头的代理地址");
    let url = Url::parse(input.trim()).map_err(|_| bad())?;
    if !matches!(url.scheme(), "mqtt" | "mqtts")
        || url.host().is_none()
        || url.port() == Some(0)
        || url.query().is_some()
        || url.fragment().is_some()
        || input.chars().any(char::is_control)
    {
        return Err(bad());
    }
    Ok(url)
}

pub(crate) fn import_uri(input: &str) -> Result<ImportedSearch> {
    let mut url = parse_uri(input)?;
    let user = network_uri::decode(url.username())?;
    let api_key = url.password().map(network_uri::decode).transpose()?;
    let namespace = network_uri::decode(url.path().strip_prefix('/').unwrap_or_default())?;
    url.set_password(None)
        .map_err(|_| invalid("MQTT URI 无效"))?;
    url.set_username("").map_err(|_| invalid("MQTT URI 无效"))?;
    url.set_path("");
    Ok(ImportedSearch {
        target: Target {
            endpoint: url.into(),
            engine: SearchEngine::Mqtt,
            user,
            namespace,
            database: String::new(),
            ca_file: None,
        },
        api_key,
    })
}

pub(crate) fn validate_target(target: &Target, endpoint: &Url, password: &str) -> Result<()> {
    if !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || !matches!(endpoint.path(), "" | "/")
        || !target.database.is_empty()
    {
        return Err(invalid("请单独填写 MQTT 主题和凭据"));
    }
    if (endpoint.scheme() == "mqtt" && target.ca_file.is_some())
        || (target.user.is_empty() && !password.is_empty())
    {
        return Err(invalid("请核对 MQTT TLS 配置和用户名"));
    }
    if !target.namespace.is_empty() {
        check_topic(&target.namespace, true)?;
    }
    Ok(())
}

impl SearchClient {
    fn mqtt_endpoint(&self) -> Result<(&str, u16, Transport)> {
        let endpoint = self.service_endpoint();
        let tls = endpoint.scheme() == "mqtts";
        let host = endpoint
            .host_str()
            .ok_or_else(|| invalid("MQTT 代理地址缺少主机"))?
            .trim_matches(['[', ']']);
        let port = endpoint.port().unwrap_or(if tls { 8883 } else { 1883 });
        let transport = if !tls {
            Transport::Tcp
        } else if let Some(file) = &self.native_ca_file {
            let mut pem = Vec::new();
            std::fs::File::open(file)
                .and_then(|file| {
                    file.take(u64::from(MAX_PACKET_SIZE) + 1)
                        .read_to_end(&mut pem)
                })
                .map_err(|_| invalid("无法读取 MQTT CA 文件"))?;
            if pem.is_empty() || pem.len() > MAX_PACKET_SIZE as usize {
                return Err(invalid("MQTT CA 文件大小无效"));
            }
            Transport::tls(pem, None, None)
        } else {
            Transport::tls_with_default_config()
        };
        Ok((host, port, transport))
    }

    async fn mqtt_connect(&self) -> Result<(AsyncClient, EventLoop)> {
        let (host, port, transport) = self.mqtt_endpoint()?;
        let mut options = MqttOptions::new(client_id(), host, port);
        options
            .set_clean_session(true)
            .set_transport(transport)
            .set_max_packet_size(MAX_PACKET_SIZE as usize, MAX_PACKET_SIZE as usize);
        let (user, password) = self.service_credentials();
        if !user.is_empty() {
            options.set_credentials(user, password);
        }
        let (client, mut events) = AsyncClient::new(options, 8);
        match tokio::time::timeout(TIMEOUT, events.poll()).await {
            Ok(Ok(Event::Incoming(Incoming::ConnAck(ack))))
                if ack.code == rumqttc::ConnectReturnCode::Success =>
            {
                Ok((client, events))
            }
            _ => Err(connection_error()),
        }
    }

    async fn mqtt_connect_v5(&self) -> Result<Option<(v5::AsyncClient, v5::EventLoop)>> {
        let (host, port, transport) = self.mqtt_endpoint()?;
        let mut options = v5::MqttOptions::new(client_id(), host, port);
        options
            .set_clean_start(true)
            .set_transport(transport)
            .set_max_packet_size(Some(MAX_PACKET_SIZE));
        let (user, password) = self.service_credentials();
        if !user.is_empty() {
            options.set_credentials(user, password);
        }
        let (client, mut events) = v5::AsyncClient::new(options, 8);
        match tokio::time::timeout(TIMEOUT, events.poll()).await {
            Ok(Ok(v5::Event::Incoming(v5::Incoming::ConnAck(_)))) => Ok(Some((client, events))),
            // Older brokers may close after a 3.1.1 CONNACK that has no MQTT 5 properties.
            Ok(Err(
                v5::ConnectionError::ConnectionRefused(
                    ConnectReturnCode::UnsupportedProtocolVersion
                    | ConnectReturnCode::RefusedProtocolVersion,
                )
                | v5::ConnectionError::MqttState(v5::StateError::ConnectionAborted),
            )) => Ok(None),
            _ => Err(connection_error()),
        }
    }

    pub(crate) async fn mqtt_indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        validate_limit(limit)?;
        if offset == 0 {
            self.mqtt_connect().await?;
        }
        Ok(Page {
            results: if offset == 0 {
                vec![mqtt_index()]
            } else {
                vec![]
            },
            offset,
            limit,
            total: 1,
        })
    }

    pub(crate) fn mqtt_structure(&self, section: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        check_section(section)?;
        let fields = ["topic", "payload", "qos", "retain", "duplicate"];
        Ok((
            mqtt_index(),
            fields
                .into_iter()
                .map(|name| ObjectColumn {
                    name: name.into(),
                    declared_type: "MQTT".into(),
                })
                .collect(),
        ))
    }

    pub(crate) fn mqtt_document(&self, section: &str, topic: &str) -> Result<Value> {
        check_section(section)?;
        check_topic(topic, true)?;
        Ok(json!({"topic": topic, "session": "临时订阅"}))
    }

    pub(crate) async fn mqtt_search(&self, section: &str, search: Search) -> Result<SearchPage> {
        check_section(section)?;
        validate_limit(search.limit)?;
        if search.offset != 0 || search.fields.is_some() || search.filter.is_some() {
            return Err(invalid("MQTT 取样使用一次性主题订阅"));
        }
        let topic = if search.text.is_empty() {
            self.namespace.as_str()
        } else {
            &search.text
        };
        if topic.is_empty() {
            return Ok(SearchPage {
                hits: vec![],
                offset: 0,
                limit: search.limit,
                estimated_total_hits: 0,
            });
        }
        check_topic(topic, true)?;
        let (client, mut events) = self.mqtt_connect().await?;
        client
            .subscribe(topic, QoS::AtMostOnce)
            .await
            .map_err(|_| invalid("无法提交 MQTT 订阅"))?;
        let mut deadline = tokio::time::Instant::now() + TIMEOUT;
        let mut subscribed = false;
        let mut hits = Vec::new();
        let mut bytes = 0;
        while hits.len() < search.limit as usize {
            let event = match tokio::time::timeout_at(deadline, events.poll()).await {
                Ok(Ok(event)) => event,
                Ok(Err(_)) => return Err(invalid("MQTT 取样连接中断")),
                Err(_) if subscribed => break,
                Err(_) => return Err(invalid("MQTT 订阅确认超时")),
            };
            match event {
                Event::Incoming(Incoming::SubAck(ack)) => {
                    if !matches!(
                        ack.return_codes.as_slice(),
                        [SubscribeReasonCode::Success(_)]
                    ) {
                        return Err(invalid("MQTT 代理拒绝订阅该主题"));
                    }
                    subscribed = true;
                    deadline = tokio::time::Instant::now() + Duration::from_secs(3);
                }
                Event::Incoming(Incoming::Publish(record)) => {
                    let row = json!({"topic": record.topic, "payload": Bytes::encode(record.payload.to_vec()), "qos": record.qos as u8, "retain": record.retain, "duplicate": record.dup});
                    bytes += row.to_string().len();
                    if bytes > 8 * 1024 * 1024 {
                        return Err(invalid("MQTT 消息超过显示大小上限"));
                    }
                    hits.push(row);
                }
                _ => {}
            }
        }
        if !subscribed {
            return Err(invalid("MQTT 代理尚未确认订阅"));
        }
        Ok(SearchPage {
            estimated_total_hits: hits.len() as u64,
            hits,
            offset: 0,
            limit: search.limit,
        })
    }

    pub(crate) async fn mqtt_publish(
        &self,
        section: &str,
        original: Option<&Value>,
        record: Option<Value>,
    ) -> Result<()> {
        check_section(section)?;
        if self.is_read_only() || original.is_some() {
            return Err(invalid("请从可写连接发布 MQTT 消息"));
        }
        let record = record.ok_or_else(|| invalid("请输入 MQTT 消息"))?;
        let topic = record
            .get("topic")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("请输入 MQTT 发布主题"))?;
        check_topic(topic, false)?;
        let payload: Bytes =
            serde_json::from_value(record.get("payload").cloned().unwrap_or_default())
                .map_err(|_| invalid("请输入 utf8 或 hex 消息载荷"))?;
        let payload = payload.decode()?;
        if payload.len() > 1000 * 1024 {
            return Err(invalid("MQTT 消息载荷超过大小上限"));
        }
        let retain = record
            .get("retain")
            .map(|value| value.as_bool().ok_or_else(|| invalid("retain 须为布尔值")))
            .transpose()?
            .unwrap_or(false);
        if let Some((client, mut events)) = self.mqtt_connect_v5().await? {
            client
                .publish(topic, QoS5::AtLeastOnce, retain, payload)
                .await
                .map_err(|_| invalid("无法提交 MQTT 发布请求"))?;
            let acknowledged = async {
                loop {
                    if let v5::Event::Incoming(v5::Incoming::PubAck(ack)) =
                        events.poll().await.map_err(|_| Error::SearchWriteUnknown)?
                    {
                        return match ack.reason {
                            PubAckReason::Success | PubAckReason::NoMatchingSubscribers => Ok(()),
                            PubAckReason::NotAuthorized => {
                                Err(invalid("MQTT 代理拒绝向该主题发布，请核对权限"))
                            }
                            reason => Err(invalid(&format!("MQTT 代理拒绝发布（{reason:?}）"))),
                        };
                    }
                }
            };
            return tokio::time::timeout(TIMEOUT, acknowledged)
                .await
                .map_err(|_| Error::SearchWriteUnknown)?;
        }

        let (client, mut events) = self.mqtt_connect().await?;
        client
            .publish(topic, QoS::AtLeastOnce, retain, payload)
            .await
            .map_err(|_| invalid("无法提交 MQTT 发布请求"))?;
        let acknowledged = async {
            loop {
                if let Event::Incoming(Incoming::PubAck(_)) =
                    events.poll().await.map_err(|_| Error::SearchWriteUnknown)?
                {
                    // A 3.1.1 PUBACK can also acknowledge a discarded message.
                    return Err(Error::SearchWriteUnknown);
                }
            }
        };
        tokio::time::timeout(TIMEOUT, acknowledged)
            .await
            .map_err(|_| Error::SearchWriteUnknown)?
    }
}

fn client_id() -> String {
    format!("dbs-{}", &uuid::Uuid::new_v4().simple().to_string()[..16])
}

fn connection_error() -> Error {
    invalid("MQTT 连接失败，请核对代理地址、TLS 和认证")
}

fn check_topic(topic: &str, subscription: bool) -> Result<()> {
    if topic.is_empty()
        || topic.len() > 4096
        || topic.contains(char::from(0))
        || (!subscription && topic.contains(['+', '#']))
        || (subscription && !rumqttc::valid_filter(topic))
    {
        return Err(invalid("请输入有效的 MQTT 主题或订阅表达式"));
    }
    Ok(())
}

fn check_section(section: &str) -> Result<()> {
    if section == TOPICS {
        Ok(())
    } else {
        Err(invalid("请选择 MQTT 订阅主题"))
    }
}

fn mqtt_index() -> Index {
    Index {
        uid: TOPICS.into(),
        primary_key: None,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
