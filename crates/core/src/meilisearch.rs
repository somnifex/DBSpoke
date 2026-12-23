use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{Error, ObjectColumn, Profile, Result, SchemaObject, http_client};

const RESPONSE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchEngine {
    #[default]
    Meilisearch,
    Elasticsearch,
    Opensearch,
    Typesense,
    Qdrant,
    Chroma,
    Milvus,
    Weaviate,
    Etcd,
    Mongodb,
    Zookeeper,
    Nacos,
    Xxljob,
    Rabbitmq,
    Mqtt,
    Kafka,
    Pulsar,
    Rocketmq,
}

impl SearchEngine {
    fn is_meilisearch(&self) -> bool {
        *self == Self::Meilisearch
    }

    fn uses_message_worker(self) -> bool {
        matches!(self, Self::Pulsar | Self::Rocketmq)
    }

    pub(crate) fn is_messaging(self) -> bool {
        self.uses_message_worker() || matches!(self, Self::Kafka | Self::Mqtt | Self::Rabbitmq)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedSearch {
    pub target: Target,
    pub api_key: Option<String>,
}

pub fn import_uri(input: &str, engine: SearchEngine) -> Result<ImportedSearch> {
    if engine.uses_message_worker() {
        return crate::messaging::import_uri(input, engine);
    }
    if engine == SearchEngine::Mongodb {
        return crate::mongo::import_uri(input);
    }
    if engine == SearchEngine::Zookeeper {
        return crate::zookeeper::import_uri(input);
    }
    if engine == SearchEngine::Mqtt {
        return crate::mqtt::import_uri(input);
    }
    if engine == SearchEngine::Kafka {
        return crate::kafka::import_uri(input);
    }
    let invalid_uri = || invalid("请输入有效的搜索服务 HTTP 或 HTTPS URI，凭据可单独填写");
    let input = input.trim();
    if input.chars().any(char::is_control) {
        return Err(invalid_uri());
    }
    let mut endpoint = Url::parse(input).map_err(|_| invalid_uri())?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || endpoint.host().is_none()
        || endpoint.fragment().is_some()
    {
        return Err(invalid_uri());
    }
    let user = crate::network_uri::decode(endpoint.username())?;
    let password = endpoint
        .password()
        .map(crate::network_uri::decode)
        .transpose()?;
    let mut api_key = None;
    let mut ca_file = None;
    let mut namespace = String::new();
    let mut database = String::new();
    for (name, value) in endpoint.query_pairs() {
        match name.as_ref() {
            "apiKey" if password.is_none() && user.is_empty() && api_key.is_none() => {
                api_key = Some(value.into_owned())
            }
            "sslrootcert" if ca_file.is_none() && !value.is_empty() => {
                ca_file = Some(PathBuf::from(value.into_owned()))
            }
            "version"
                if matches!(engine, SearchEngine::Nacos | SearchEngine::Xxljob)
                    && database.is_empty()
                    && !value.is_empty() =>
            {
                database = value.into_owned();
            }
            "jobGroup"
                if engine == SearchEngine::Xxljob && namespace.is_empty() && !value.is_empty() =>
            {
                crate::xxljob::parse_group(&value)?;
                namespace = value.into_owned();
            }
            "vhost"
                if engine == SearchEngine::Rabbitmq
                    && namespace.is_empty()
                    && !value.is_empty() =>
            {
                namespace = value.into_owned();
            }
            "tenant"
                if matches!(engine, SearchEngine::Chroma | SearchEngine::Weaviate)
                    && namespace.is_empty()
                    && !value.is_empty() =>
            {
                namespace = value.into_owned()
            }
            "database"
                if matches!(engine, SearchEngine::Chroma | SearchEngine::Milvus)
                    && database.is_empty()
                    && !value.is_empty() =>
            {
                database = value.into_owned()
            }
            _ => return Err(invalid("URI 含有重复或尚未支持的参数")),
        }
    }
    if (!user.is_empty() || password.is_some())
        && !matches!(
            engine,
            SearchEngine::Elasticsearch
                | SearchEngine::Opensearch
                | SearchEngine::Chroma
                | SearchEngine::Etcd
                | SearchEngine::Nacos
                | SearchEngine::Xxljob
                | SearchEngine::Rabbitmq
        )
    {
        return Err(invalid("此数据源请用 apiKey 参数或连接表单填写凭据"));
    }
    if user.is_empty() && password.is_some() {
        return Err(invalid_uri());
    }
    if ca_file.is_some() && endpoint.scheme() != "https" {
        return Err(invalid("CA 证书文件仅用于 HTTPS 连接"));
    }
    endpoint.set_password(None).map_err(|_| invalid_uri())?;
    endpoint.set_username("").map_err(|_| invalid_uri())?;
    endpoint.set_query(None);
    Ok(ImportedSearch {
        target: Target {
            endpoint: endpoint.into(),
            ca_file,
            engine,
            user,
            namespace,
            database,
        },
        api_key: password.or(api_key),
    })
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub endpoint: String,
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "SearchEngine::is_meilisearch")]
    pub engine: SearchEngine,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub namespace: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub database: String,
}

impl Target {
    fn url(&self) -> Result<Url> {
        let url = Url::parse(&self.endpoint).map_err(|_| invalid("请输入有效的搜索服务地址"))?;
        if !matches!(url.scheme(), "http" | "https")
            || url.host().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(invalid("服务地址须使用 HTTP 或 HTTPS，请单独填写凭据"));
        }
        Ok(url)
    }
}

pub struct SearchClient {
    client: Client,
    endpoint: Url,
    pub(crate) workspace: Option<PathBuf>,
    token: zeroize::Zeroizing<String>,
    read_only: bool,
    engine: SearchEngine,
    user: String,
    pub(crate) namespace: String,
    pub(crate) database: String,
    pub(crate) native_ca_file: Option<PathBuf>,
    pub(crate) mongo: Option<Box<crate::mongo::MongoClient>>,
    pub(crate) seed_addresses: String,
}

#[derive(Deserialize, Serialize)]
pub struct Page<T> {
    pub results: Vec<T>,
    pub offset: u32,
    pub limit: u32,
    pub total: u64,
}

#[derive(Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Index {
    pub uid: String,
    pub primary_key: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexStats {
    field_distribution: BTreeMap<String, u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Search {
    pub text: String,
    pub filter: Option<Value>,
    pub fields: Option<Vec<String>>,
    pub offset: u32,
    pub limit: u32,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchPage {
    pub hits: Vec<Value>,
    pub offset: u32,
    pub limit: u32,
    pub estimated_total_hits: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
pub enum Write {
    Upsert { document: Value },
    Delete { id: String },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AcceptedWrite {
    pub task_uid: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub uid: u64,
    pub index_uid: Option<String>,
    pub status: TaskStatus,
    pub error: Option<TaskError>,
    pub details: Option<TaskDetails>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetails {
    pub indexed_documents: Option<u64>,
    pub deleted_documents: Option<u64>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum TaskStatus {
    Enqueued,
    Processing,
    Succeeded,
    Failed,
    Canceled,
}

#[derive(Deserialize, Serialize)]
pub struct TaskError {
    pub code: String,
}

impl SearchClient {
    pub fn engine(&self) -> SearchEngine {
        self.engine
    }

    pub(crate) fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub async fn edit_sync_document(
        &self,
        index: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
    ) -> Result<()> {
        match self.engine {
            SearchEngine::Weaviate => self.weaviate_edit(index, original, replacement).await,
            SearchEngine::Etcd => self.etcd_edit(index, original, replacement).await,
            SearchEngine::Mongodb => self.mongo_edit(index, original, replacement).await,
            SearchEngine::Zookeeper => self.zk_edit(index, original, replacement).await,
            SearchEngine::Nacos => self.nacos_edit(index, original, replacement).await,
            SearchEngine::Xxljob => self.xxl_edit(index, original, replacement).await,
            SearchEngine::Rabbitmq => self.rabbit_publish(index, original, replacement).await,
            SearchEngine::Mqtt => self.mqtt_publish(index, original, replacement).await,
            SearchEngine::Kafka => self.kafka_publish(index, original, replacement).await,
            SearchEngine::Pulsar | SearchEngine::Rocketmq => self
                .message_publish(index, original, replacement)
                .await
                .map(|_| ()),
            SearchEngine::Milvus => self.milvus_edit(index, original, replacement).await,
            SearchEngine::Chroma => self.chroma_edit(index, original, replacement).await,
            SearchEngine::Qdrant => self.qdrant_edit(index, original, replacement).await,
            SearchEngine::Typesense => self.typesense_edit(index, original, replacement).await,
            SearchEngine::Elasticsearch | SearchEngine::Opensearch => {
                self.elastic_edit(index, original, replacement).await
            }
            SearchEngine::Meilisearch => Err(invalid("该搜索服务通过任务确认写入")),
        }
    }

    pub fn from_profile(profile: &Profile, read_only: bool) -> Result<Self> {
        let target = profile
            .meilisearch
            .as_ref()
            .ok_or_else(|| invalid("请选择搜索或向量数据库连接"))?;
        let mut client = Self::new(target, profile.password()?, read_only || profile.read_only)?;
        client.workspace.clone_from(&profile.workspace);
        Ok(client)
    }

    pub fn new(
        target: &Target,
        token: zeroize::Zeroizing<String>,
        read_only: bool,
    ) -> Result<Self> {
        let mut mongo = None;
        let mut seed_addresses = String::new();
        let zookeeper = target.engine == SearchEngine::Zookeeper;
        let mqtt = target.engine == SearchEngine::Mqtt;
        let kafka = target.engine == SearchEngine::Kafka;
        let message_worker = target.engine.uses_message_worker();
        let endpoint = if message_worker {
            let endpoint = crate::messaging::parse_uri(&target.endpoint, target.engine)?;
            crate::messaging::validate(target, &endpoint, &token)?;
            endpoint
        } else if kafka {
            let seeds = crate::kafka::parse_uri(&target.endpoint)?;
            crate::kafka::validate_target(target, &seeds.url, &token)?;
            seed_addresses = seeds.addresses(9092);
            seeds.url
        } else if mqtt {
            let endpoint = crate::mqtt::parse_uri(&target.endpoint)?;
            crate::mqtt::validate_target(target, &endpoint, &token)?;
            endpoint
        } else if zookeeper {
            let seeds = crate::zookeeper::parse_uri(&target.endpoint)?;
            crate::zookeeper::validate_target(target, &seeds.url, &token)?;
            seed_addresses = seeds.addresses(if seeds.url.scheme() == "zookeepers" {
                2281
            } else {
                2181
            });
            seeds.url
        } else if target.engine == SearchEngine::Mongodb {
            let (endpoint, client) = crate::mongo::client(target, &token)?;
            mongo = Some(Box::new(client));
            endpoint
        } else {
            target.url()?
        };
        let native = zookeeper || mqtt || kafka || message_worker || mongo.is_some();
        if !native && target.ca_file.is_some() && endpoint.scheme() != "https" {
            return Err(invalid("CA 证书文件仅用于 HTTPS 连接"));
        }
        if !matches!(
            target.engine,
            SearchEngine::Elasticsearch
                | SearchEngine::Opensearch
                | SearchEngine::Chroma
                | SearchEngine::Etcd
                | SearchEngine::Mongodb
                | SearchEngine::Zookeeper
                | SearchEngine::Mqtt
                | SearchEngine::Kafka
                | SearchEngine::Rocketmq
                | SearchEngine::Rabbitmq
                | SearchEngine::Nacos
                | SearchEngine::Xxljob
        ) && !target.user.is_empty()
        {
            return Err(invalid("此连接使用 API 密钥认证"));
        }
        match target.engine {
            SearchEngine::Nacos => crate::nacos::validate_version(&target.database)?,
            SearchEngine::Xxljob => {
                crate::xxljob::validate_version(&target.database)?;
                crate::xxljob::parse_group(&target.namespace)?;
            }
            _ => {}
        }
        let http_ca = if native {
            None
        } else {
            target.ca_file.as_deref()
        };
        let client = http_client::direct_client(http_ca, Duration::from_secs(10))?;
        Ok(Self {
            client,
            endpoint,
            workspace: None,
            token,
            read_only,
            engine: target.engine,
            user: target.user.clone(),
            namespace: target.namespace.clone(),
            database: target.database.clone(),
            mongo,
            seed_addresses,
            native_ca_file: if zookeeper || mqtt || kafka || message_worker {
                target.ca_file.clone()
            } else {
                None
            },
        })
    }

    pub async fn test(&self) -> Result<()> {
        crate::network::check_connection(self.probe()).await
    }

    async fn probe(&self) -> Result<()> {
        if self.engine() == SearchEngine::Pulsar && !self.database.is_empty() {
            self.test_pulsar_namespace().await
        } else if self.engine() == SearchEngine::Rocketmq && !self.database.is_empty() {
            self.test_rocket_proxy().await
        } else {
            self.indexes(0, 1).await.map(|_| ())
        }
    }

    pub async fn indexes(&self, offset: u32, limit: u32) -> Result<Page<Index>> {
        if self.engine.uses_message_worker() {
            return self.message_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Kafka {
            return self.kafka_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Mqtt {
            return self.mqtt_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Rabbitmq {
            return self.rabbit_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Nacos {
            return self.nacos_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Xxljob {
            return self.xxl_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Zookeeper {
            return self.zk_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Mongodb {
            return self.mongo_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Etcd {
            return self.etcd_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Weaviate {
            return self.weaviate_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Milvus {
            return self.milvus_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Chroma {
            return self.chroma_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Qdrant {
            return self.qdrant_indexes(offset, limit).await;
        }
        if self.engine == SearchEngine::Typesense {
            return self.typesense_indexes(offset, limit).await;
        }
        if self.engine != SearchEngine::Meilisearch {
            return self.elastic_indexes(offset, limit).await;
        }
        self.receive(self.page(&["indexes"], offset, limit)?).await
    }

    pub async fn index(&self, index: &str) -> Result<Index> {
        self.receive(self.request(Method::GET, &["indexes", index])?)
            .await
    }

    pub async fn catalog(&self) -> Result<Vec<Index>> {
        let mut indexes = Vec::new();
        for offset in (0..10_000).step_by(100) {
            let page = self.indexes(offset, 100).await?;
            let end = page.results.is_empty()
                || u64::from(offset) + page.results.len() as u64 >= page.total;
            indexes.extend(page.results);
            if end {
                return Ok(indexes);
            }
        }
        Err(invalid("索引目录超过 10,000 项，请使用范围更小的 API 密钥"))
    }

    pub fn schema_object(&self, index: Index) -> SchemaObject {
        let kind = match self.engine {
            SearchEngine::Etcd => "key",
            SearchEngine::Zookeeper => "node",
            SearchEngine::Nacos => "namespace",
            SearchEngine::Xxljob => "workspace",
            SearchEngine::Kafka | SearchEngine::Pulsar | SearchEngine::Rocketmq => "topic",
            SearchEngine::Mqtt => "subscription",
            SearchEngine::Rabbitmq
            | SearchEngine::Mongodb
            | SearchEngine::Typesense
            | SearchEngine::Qdrant
            | SearchEngine::Chroma
            | SearchEngine::Milvus
            | SearchEngine::Weaviate => "collection",
            _ => "index",
        };
        SchemaObject {
            name: index.uid,
            kind: kind.into(),
            schema: None,
        }
    }

    pub async fn index_structure(&self, name: &str) -> Result<(Index, Vec<ObjectColumn>)> {
        if self.engine == SearchEngine::Kafka {
            return self.kafka_structure(name);
        }
        if self.engine.uses_message_worker() {
            return self.message_structure(name);
        }
        if self.engine == SearchEngine::Mqtt {
            return self.mqtt_structure(name);
        }
        if self.engine == SearchEngine::Rabbitmq {
            return self.rabbit_structure(name);
        }
        if self.engine == SearchEngine::Nacos {
            return self.nacos_structure(name);
        }
        if self.engine == SearchEngine::Xxljob {
            return self.xxl_structure(name);
        }
        if self.engine == SearchEngine::Zookeeper {
            return self.zk_structure(name);
        }
        if self.engine == SearchEngine::Mongodb {
            return self.mongo_structure(name).await;
        }
        if self.engine == SearchEngine::Etcd {
            return self.etcd_structure(name);
        }
        if self.engine == SearchEngine::Weaviate {
            return self.weaviate_structure(name).await;
        }
        if self.engine == SearchEngine::Milvus {
            return self.milvus_structure(name).await;
        }
        if self.engine == SearchEngine::Chroma {
            return self.chroma_structure(name).await;
        }
        if self.engine == SearchEngine::Qdrant {
            return self.qdrant_structure(name).await;
        }
        if self.engine == SearchEngine::Typesense {
            return self.typesense_structure(name).await;
        }
        if self.engine != SearchEngine::Meilisearch {
            return self.elastic_index_structure(name).await;
        }
        let index = self.index(name).await?;
        self.meili_structure(name, index).await
    }

    pub(crate) async fn meili_agent_structure(
        &self,
        name: &str,
    ) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
        let request = self.request(Method::GET, &["indexes", name])?;
        let Some(index) = self.receive_catalog(request).await? else {
            return Ok(None);
        };
        self.meili_structure(name, index).await.map(Some)
    }

    async fn meili_structure(
        &self,
        name: &str,
        index: Index,
    ) -> Result<(Index, Vec<ObjectColumn>)> {
        let stats: IndexStats = self
            .receive(self.request(Method::GET, &["indexes", name, "stats"])?)
            .await?;
        if index.uid != name || self.index(name).await? != index {
            return Err(invalid("索引已更改，请刷新后重试"));
        }
        let mut fields = stats.field_distribution;
        if let Some(key) = &index.primary_key {
            fields.entry(key.clone()).or_default();
        }
        let columns = fields
            .into_keys()
            .map(|name| ObjectColumn {
                name,
                declared_type: "JSON".into(),
            })
            .collect();
        Ok((index, columns))
    }

    pub async fn documents(&self, index: &str, offset: u32, limit: u32) -> Result<Page<Value>> {
        // An empty MQTT search subscribes to the configured default topic.
        if self.engine == SearchEngine::Mqtt {
            return Err(invalid("请通过取样读取 MQTT 消息"));
        }
        if self.engine != SearchEngine::Meilisearch {
            let search = self
                .search(
                    index,
                    Search {
                        text: String::new(),
                        filter: None,
                        fields: None,
                        offset,
                        limit,
                    },
                )
                .await?;
            return Ok(Page {
                results: search.hits,
                offset,
                limit,
                total: search.estimated_total_hits,
            });
        }
        self.receive(self.page(&["indexes", index, "documents"], offset, limit)?)
            .await
    }

    pub(crate) async fn fetch_documents(
        &self,
        index: &str,
        fields: &[String],
        filter: &[String],
        sort: &[String],
        offset: u32,
        limit: u32,
    ) -> Result<Page<Value>> {
        validate_limit(limit)?;
        let mut query = json!({"offset": offset, "limit": limit, "fields": fields});
        if !filter.is_empty() {
            query["filter"] = json!(filter);
        }
        if !sort.is_empty() {
            query["sort"] = json!(sort);
        }
        self.receive(
            self.request(Method::POST, &["indexes", index, "documents", "fetch"])?
                .json(&query),
        )
        .await
    }

    pub async fn document(&self, index: &str, id: &str) -> Result<Value> {
        if self.engine == SearchEngine::Kafka {
            return Err(invalid("请使用 Kafka 分区和偏移读取消息"));
        }
        if self.engine.uses_message_worker() {
            return Err(invalid("请使用队列或分区读取消息"));
        }
        if self.engine == SearchEngine::Mqtt {
            return self.mqtt_document(index, id);
        }
        if self.engine == SearchEngine::Rabbitmq {
            return self.rabbit_document(index, id).await;
        }
        if self.engine == SearchEngine::Nacos {
            return self.nacos_document(index, id).await;
        }
        if self.engine == SearchEngine::Xxljob {
            return self.xxl_document(index, id).await;
        }
        if self.engine == SearchEngine::Zookeeper {
            return self.zk_document(index, id).await;
        }
        if self.engine == SearchEngine::Mongodb {
            return self.mongo_document(index, id).await;
        }
        if self.engine == SearchEngine::Etcd {
            return self.etcd_document(index, id).await;
        }
        if self.engine == SearchEngine::Weaviate {
            return self.weaviate_document(index, id).await;
        }
        if self.engine == SearchEngine::Milvus {
            return self.milvus_document(index, id).await;
        }
        if self.engine == SearchEngine::Chroma {
            return self.chroma_document(index, id).await;
        }
        if self.engine == SearchEngine::Qdrant {
            return self.qdrant_document(index, id).await;
        }
        if self.engine == SearchEngine::Typesense {
            return self.typesense_document(index, id).await;
        }
        if self.engine != SearchEngine::Meilisearch {
            return self.elastic_document(index, id).await;
        }
        self.receive(self.request(Method::GET, &["indexes", index, "documents", id])?)
            .await
    }

    pub async fn search(&self, index: &str, search: Search) -> Result<SearchPage> {
        if self.engine == SearchEngine::Kafka {
            return self.kafka_search(index, search).await;
        }
        if self.engine.uses_message_worker() {
            return self.message_search(index, search).await;
        }
        if self.engine == SearchEngine::Mqtt {
            return self.mqtt_search(index, search).await;
        }
        if self.engine == SearchEngine::Rabbitmq {
            return self.rabbit_search(index, search).await;
        }
        if self.engine == SearchEngine::Nacos {
            return self.nacos_search(index, search).await;
        }
        if self.engine == SearchEngine::Xxljob {
            return self.xxl_search(index, search).await;
        }
        if self.engine == SearchEngine::Zookeeper {
            return self.zk_search(index, search).await;
        }
        if self.engine == SearchEngine::Mongodb {
            return self.mongo_search(index, search).await;
        }
        if self.engine == SearchEngine::Etcd {
            return self.etcd_search(index, search).await;
        }
        if self.engine == SearchEngine::Weaviate {
            return self.weaviate_search(index, search).await;
        }
        if self.engine == SearchEngine::Milvus {
            return self.milvus_search(index, search).await;
        }
        if self.engine == SearchEngine::Chroma {
            return self.chroma_search(index, search).await;
        }
        if self.engine == SearchEngine::Qdrant {
            return self.qdrant_search(index, search).await;
        }
        if self.engine == SearchEngine::Typesense {
            return self.typesense_search(index, search).await;
        }
        if self.engine != SearchEngine::Meilisearch {
            return self.elastic_search(index, search).await;
        }
        validate_limit(search.limit)?;
        let mut payload = json!({"q":search.text, "offset":search.offset, "limit":search.limit});
        if let Some(filter) = search.filter {
            payload["filter"] = filter;
        }
        if let Some(fields) = search.fields {
            payload["attributesToRetrieve"] = json!(fields);
        }
        self.receive(
            self.request(Method::POST, &["indexes", index, "search"])?
                .json(&payload),
        )
        .await
    }

    pub async fn write(&self, index: &str, change: Write) -> Result<AcceptedWrite> {
        self.submit(index, change, false, None).await
    }

    pub async fn edit_document(
        &self,
        index: &str,
        original: Option<&Value>,
        replacement: Option<Value>,
        primary_key: Option<&str>,
    ) -> Result<AcceptedWrite> {
        if self.read_only {
            return Err(invalid("此连接为只读"));
        }
        let metadata = self.index(index).await?;
        let first_key = primary_key.map(str::trim).filter(|key| !key.is_empty());
        let (key, initialize_key) = match metadata.primary_key.as_deref() {
            Some(key) if first_key.is_some_and(|proposed| proposed != key) => {
                return Err(invalid("索引已设置其他主键，请刷新后再提交"));
            }
            Some(key) => (key, None),
            None if original.is_none() && replacement.is_some() => {
                let key = first_key.ok_or_else(|| invalid("请指定首条文档的主键字段"))?;
                (key, Some(key))
            }
            None => return Err(invalid("索引尚未定义文档主键")),
        };
        let original_id = original.map(|value| document_id(value, key)).transpose()?;
        let change = match replacement {
            Some(document) => {
                let id = document_id(&document, key)?;
                if original_id.as_ref().is_some_and(|original| original != &id) {
                    return Err(invalid("修改时须保留原文档主键"));
                }
                Write::Upsert { document }
            }
            None => Write::Delete {
                id: original_id.ok_or_else(|| invalid("请选择要删除的文档"))?,
            },
        };
        self.submit(index, change, original.is_some(), initialize_key)
            .await
    }

    async fn submit(
        &self,
        index: &str,
        change: Write,
        existing_only: bool,
        primary_key: Option<&str>,
    ) -> Result<AcceptedWrite> {
        if self.read_only {
            return Err(invalid("此连接为只读"));
        }
        if self.engine != SearchEngine::Meilisearch {
            return Err(invalid("该搜索服务使用同步写入"));
        }
        let request = match change {
            Write::Upsert { document } => {
                if !document.is_object() {
                    return Err(invalid("请输入一个 JSON 文档对象"));
                }
                let request = self
                    .request(Method::PUT, &["indexes", index, "documents"])?
                    .query(&[("skipCreation", existing_only)]);
                let request = match primary_key {
                    Some(key) => request.query(&[("primaryKey", key)]),
                    None => request,
                };
                request.json(&[document])
            }
            Write::Delete { id } => {
                self.request(Method::DELETE, &["indexes", index, "documents", &id])?
            }
        };
        let response = request.send().await.map_err(|error| {
            if error.is_connect() || error.is_builder() {
                return transport_error(self.engine, error);
            }
            Error::SearchWriteUnknown
        })?;
        if !response.status().is_success() {
            return Err(if response.status().is_server_error() {
                Error::SearchWriteUnknown
            } else {
                status_error(self.engine, response.status())
            });
        }
        read_response(self.engine, response)
            .await
            .map_err(|_| Error::SearchWriteUnknown)
    }

    pub async fn task(&self, index: &str, uid: u64) -> Result<Task> {
        if self.engine != SearchEngine::Meilisearch {
            return Err(invalid("该搜索服务使用同步写入"));
        }
        let task: Task = self
            .receive(self.request(Method::GET, &["tasks", &uid.to_string()])?)
            .await?;
        if task.index_uid.as_deref() != Some(index) {
            return Err(invalid("找不到此索引的写入任务"));
        }
        Ok(task)
    }

    fn page(&self, path: &[&str], offset: u32, limit: u32) -> Result<RequestBuilder> {
        validate_limit(limit)?;
        Ok(self
            .request(Method::GET, path)?
            .query(&[("offset", offset), ("limit", limit)]))
    }

    pub(crate) fn request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder> {
        let request = self.raw_request(method, path)?;
        Ok(if !self.user.is_empty() {
            request.basic_auth(&self.user, Some(self.token.as_str()))
        } else {
            self.api_key_request(request)?
        })
    }

    pub(crate) fn service_endpoint(&self) -> &Url {
        &self.endpoint
    }

    pub(crate) fn service_credentials(&self) -> (&str, &str) {
        (&self.user, self.token.as_str())
    }

    pub(crate) fn raw_request(&self, method: Method, path: &[&str]) -> Result<RequestBuilder> {
        if path
            .iter()
            .any(|segment| matches!(*segment, "" | "." | ".."))
        {
            return Err(invalid("服务对象标识无效"));
        }
        let mut url = self.endpoint.clone();
        url.path_segments_mut()
            .map_err(|_| invalid("服务地址无效"))?
            .pop_if_empty()
            .extend(path);
        Ok(self.client.request(method, url))
    }

    fn api_key_request(&self, request: RequestBuilder) -> Result<RequestBuilder> {
        Ok(if self.token.is_empty() {
            request
        } else if matches!(self.engine, SearchEngine::Typesense | SearchEngine::Qdrant) {
            let mut key = reqwest::header::HeaderValue::from_str(self.token.as_str())
                .map_err(|_| invalid("API 密钥格式无效"))?;
            key.set_sensitive(true);
            request.header(
                if self.engine == SearchEngine::Qdrant {
                    "api-key"
                } else {
                    "X-TYPESENSE-API-KEY"
                },
                key,
            )
        } else if matches!(
            self.engine,
            SearchEngine::Elasticsearch | SearchEngine::Opensearch
        ) {
            let auth =
                reqwest::header::HeaderValue::from_str(&format!("ApiKey {}", self.token.as_str()))
                    .map_err(|_| invalid("API 密钥格式无效"))?;
            let mut auth = auth;
            auth.set_sensitive(true);
            request.header(reqwest::header::AUTHORIZATION, auth)
        } else {
            request.bearer_auth(&*self.token)
        })
    }

    pub(crate) async fn receive<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        let response = request
            .send()
            .await
            .map_err(|error| transport_error(self.engine, error))?;
        read_response(self.engine, response).await
    }

    pub(crate) async fn receive_catalog<T: DeserializeOwned>(
        &self,
        request: RequestBuilder,
    ) -> Result<Option<T>> {
        let response = request
            .send()
            .await
            .map_err(|error| transport_error(self.engine, error))?;
        if matches!(response.status().as_u16(), 401 | 403 | 404) {
            return Ok(None);
        }
        read_response(self.engine, response).await.map(Some)
    }
}

impl From<Index> for SchemaObject {
    fn from(index: Index) -> Self {
        Self {
            name: index.uid,
            kind: "index".into(),
            schema: None,
        }
    }
}

fn document_id(document: &Value, key: &str) -> Result<String> {
    let id = match document.get(key) {
        Some(Value::String(id)) => Some(id.clone()),
        Some(Value::Number(id)) => {
            let text = id.to_string();
            let digits = text.strip_prefix('-').unwrap_or(&text);
            digits
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then_some(text)
        }
        _ => None,
    };
    id.filter(|id| !id.is_empty())
        .ok_or_else(|| invalid(format!("文档须包含字符串或整数主键 {key}")))
}

pub(crate) fn validate_limit(limit: u32) -> Result<()> {
    if !(1..=100).contains(&limit) {
        return Err(invalid("每页须请求 1 至 100 条记录"));
    }
    Ok(())
}

pub(crate) async fn read_response<T: DeserializeOwned>(
    engine: SearchEngine,
    mut response: Response,
) -> Result<T> {
    if !response.status().is_success() {
        return Err(status_error(engine, response.status()));
    }
    let label = engine.adapter().label;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| transport_error(engine, error))?
    {
        if chunk.len() > RESPONSE_BYTES - body.len() {
            return Err(invalid(format!(
                "{label} 响应超过 8 MiB，请减少页大小或投影字段"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| invalid(format!("{label} 返回了无法识别的响应")))
}

fn status_error(engine: SearchEngine, status: StatusCode) -> Error {
    let label = engine.adapter().label;
    match status {
        StatusCode::UNAUTHORIZED => invalid(format!("{label} 身份验证失败，请检查连接凭据")),
        StatusCode::FORBIDDEN => invalid(format!("缺少访问此 {label} 资源的权限")),
        StatusCode::NOT_FOUND => invalid(format!("找不到请求的 {label} 资源")),
        _ => invalid(format!("{label} 返回 HTTP {}", status.as_u16())),
    }
}

pub(crate) fn transport_error(engine: SearchEngine, error: reqwest::Error) -> Error {
    let label = engine.adapter().label;
    if error.is_timeout() {
        invalid(format!("{label} 请求超时"))
    } else {
        invalid(format!("{label} 连接或响应失败，请检查服务地址和证书"))
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
