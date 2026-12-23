use serde::Serialize;

use crate::{
    Change, Driver, FileDriver, GridCommit, GridWriteMode, Profile, Result, network::SqlProtocol,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AdapterId {
    Sqlite,
    Duckdb,
    Postgres,
    Timescaledb,
    Mysql,
    Mariadb,
    Tidb,
    Kingbase,
    Highgo,
    Vastbase,
    Opengauss,
    Goldendb,
    Oceanbase,
    OceanbaseOracle,
    Yashandb,
    Gbase8a,
    Diros,
    Starrocks,
    Greptimedb,
    Sphinx,
    Cockroachdb,
    Kwdb,
    Questdb,
    Trino,
    Presto,
    Clickhouse,
    Tdengine,
    Influxdb,
    Iotdb,
    Oracle,
    Sqlserver,
    Firebird,
    Gaussdb,
    Gbase8c,
    Hive,
    Iris,
    Cache,
    Dameng,
    Gbase8s,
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
    Redis,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum QueryCancellation {
    Interrupt,
    ServerInterrupt,
    StopReading,
}

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Adapter {
    pub id: AdapterId,
    pub label: &'static str,
    pub default_port: Option<u16>,
    pub object_levels: &'static [&'static str],
    pub verified_tls: bool,
    pub ssh_tunnel: bool,
    pub query_cancellation: QueryCancellation,
    pub tab_transactions: bool,
    pub agent_structure: bool,
    pub agent_structure_by_name: bool,
    pub agent_query: bool,
    pub agent_query_by_name: bool,
}

const SQLITE: Adapter = Adapter {
    id: AdapterId::Sqlite,
    label: "SQLite",
    default_port: None,
    object_levels: &["relation", "column"],
    verified_tls: false,
    ssh_tunnel: false,
    query_cancellation: QueryCancellation::Interrupt,
    tab_transactions: true,
    agent_structure: true,
    agent_structure_by_name: false,
    agent_query: true,
    agent_query_by_name: true,
};

const POSTGRES: Adapter = Adapter {
    id: AdapterId::Postgres,
    label: "PostgreSQL",
    default_port: Some(5432),
    object_levels: &["schema", "relation", "column"],
    verified_tls: true,
    ssh_tunnel: true,
    query_cancellation: QueryCancellation::ServerInterrupt,
    tab_transactions: true,
    agent_structure: true,
    agent_structure_by_name: false,
    agent_query: true,
    agent_query_by_name: false,
};

const TIMESCALEDB: Adapter = Adapter {
    id: AdapterId::Timescaledb,
    label: "TimescaleDB",
    ..POSTGRES
};

const DUCKDB: Adapter = Adapter {
    id: AdapterId::Duckdb,
    label: "DuckDB",
    object_levels: &["schema", "relation", "column"],
    ..SQLITE
};

const MYSQL: Adapter = Adapter {
    id: AdapterId::Mysql,
    label: "MySQL",
    default_port: Some(3306),
    object_levels: &["database", "relation", "column"],
    verified_tls: true,
    ssh_tunnel: true,
    query_cancellation: QueryCancellation::ServerInterrupt,
    tab_transactions: true,
    agent_structure: true,
    agent_structure_by_name: false,
    agent_query: true,
    agent_query_by_name: false,
};

const MARIADB: Adapter = Adapter {
    id: AdapterId::Mariadb,
    label: "MariaDB",
    ..MYSQL
};

const TIDB: Adapter = Adapter {
    id: AdapterId::Tidb,
    label: "TiDB",
    default_port: Some(4000),
    query_cancellation: QueryCancellation::StopReading,
    agent_structure_by_name: true,
    agent_query: true,
    agent_query_by_name: true,
    ..MYSQL
};

const KINGBASE: Adapter = Adapter {
    id: AdapterId::Kingbase,
    label: "KingbaseES",
    default_port: Some(54321),
    query_cancellation: QueryCancellation::StopReading,
    agent_query: false,
    agent_query_by_name: false,
    ..POSTGRES
};

const HIGHGO: Adapter = Adapter {
    id: AdapterId::Highgo,
    label: "HighGo",
    default_port: Some(5866),
    agent_query: false,
    query_cancellation: QueryCancellation::StopReading,
    ..POSTGRES
};

const VASTBASE: Adapter = Adapter {
    id: AdapterId::Vastbase,
    label: "Vastbase",
    default_port: Some(5432),
    agent_query: false,
    ..POSTGRES
};

const OPENGAUSS: Adapter = Adapter {
    id: AdapterId::Opengauss,
    label: "openGauss",
    default_port: Some(5432),
    agent_query: false,
    ..POSTGRES
};

const GOLDENDB: Adapter = Adapter {
    id: AdapterId::Goldendb,
    label: "GoldenDB",
    default_port: Some(1523),
    agent_query: false,
    query_cancellation: QueryCancellation::StopReading,
    ..MYSQL
};

const OCEANBASE: Adapter = Adapter {
    id: AdapterId::Oceanbase,
    label: "OceanBase（MySQL 租户）",
    default_port: Some(2881),
    agent_query: false,
    query_cancellation: QueryCancellation::StopReading,
    ..MYSQL
};

const YASHANDB: Adapter = Adapter {
    id: AdapterId::Yashandb,
    label: "崖山数据库（MySQL 模式）",
    default_port: Some(1690),
    query_cancellation: QueryCancellation::StopReading,
    agent_structure_by_name: true,
    agent_query: false,
    ..MYSQL
};

const GBASE8A: Adapter = Adapter {
    id: AdapterId::Gbase8a,
    label: "GBase 8a",
    default_port: Some(5258),
    agent_query: false,
    tab_transactions: false,
    query_cancellation: QueryCancellation::StopReading,
    ..MYSQL
};

const DIROS: Adapter = Adapter {
    id: AdapterId::Diros,
    label: "Apache Doris",
    default_port: Some(9030),
    agent_structure_by_name: true,
    agent_query: true,
    agent_query_by_name: true,
    tab_transactions: false,
    query_cancellation: QueryCancellation::StopReading,
    ..MYSQL
};

const STARROCKS: Adapter = Adapter {
    id: AdapterId::Starrocks,
    label: "StarRocks",
    default_port: Some(9030),
    agent_structure_by_name: true,
    agent_query: true,
    agent_query_by_name: true,
    tab_transactions: false,
    query_cancellation: QueryCancellation::StopReading,
    ..MYSQL
};

const GREPTIMEDB: Adapter = Adapter {
    id: AdapterId::Greptimedb,
    label: "GreptimeDB",
    default_port: Some(4002),
    agent_structure_by_name: true,
    agent_query: false,
    tab_transactions: false,
    query_cancellation: QueryCancellation::StopReading,
    ..MYSQL
};

const COCKROACHDB: Adapter = Adapter {
    id: AdapterId::Cockroachdb,
    label: "CockroachDB",
    default_port: Some(26257),
    agent_query: true,
    query_cancellation: QueryCancellation::StopReading,
    ..POSTGRES
};

const KWDB: Adapter = Adapter {
    id: AdapterId::Kwdb,
    label: "KWDB",
    agent_structure_by_name: true,
    // KWDB 3.1.0 的时序写入可以在 ROLLBACK 后保留。
    tab_transactions: false,
    ..COCKROACHDB
};

const QUESTDB: Adapter = Adapter {
    id: AdapterId::Questdb,
    label: "QuestDB",
    default_port: Some(8812),
    tab_transactions: false,
    agent_structure_by_name: true,
    agent_query: false,
    ..COCKROACHDB
};

const SPHINX: Adapter = Adapter {
    id: AdapterId::Sphinx,
    label: "Sphinx",
    default_port: Some(9306),
    object_levels: &["index", "column"],
    verified_tls: false,
    query_cancellation: QueryCancellation::StopReading,
    tab_transactions: false,
    agent_structure_by_name: true,
    agent_query: false,
    ..MYSQL
};

const TRINO: Adapter = Adapter {
    id: AdapterId::Trino,
    label: "Trino",
    default_port: Some(8080),
    object_levels: &["catalog", "schema", "relation", "column"],
    ssh_tunnel: false,
    query_cancellation: QueryCancellation::StopReading,
    tab_transactions: false,
    agent_structure: true,
    agent_query: false,
    ..POSTGRES
};

const PRESTO: Adapter = Adapter {
    id: AdapterId::Presto,
    label: "Presto",
    ..TRINO
};

const CLICKHOUSE: Adapter = Adapter {
    id: AdapterId::Clickhouse,
    label: "ClickHouse",
    default_port: Some(8123),
    object_levels: &["database", "relation", "column"],
    ..TRINO
};

const TDENGINE: Adapter = Adapter {
    id: AdapterId::Tdengine,
    label: "TDengine",
    default_port: Some(6041),
    agent_structure: true,
    agent_structure_by_name: true,
    ..CLICKHOUSE
};

const INFLUXDB: Adapter = Adapter {
    id: AdapterId::Influxdb,
    label: "InfluxDB",
    default_port: Some(8086),
    object_levels: &["database", "measurement", "field"],
    agent_structure: true,
    agent_structure_by_name: true,
    ..TDENGINE
};

const IOTDB: Adapter = Adapter {
    id: AdapterId::Iotdb,
    label: "Apache IoTDB（REST v2）",
    default_port: Some(18080),
    object_levels: &["database", "device", "timeseries"],
    agent_structure: true,
    agent_structure_by_name: true,
    ..TDENGINE
};

const ORACLE: Adapter = Adapter {
    id: AdapterId::Oracle,
    label: "Oracle Database",
    default_port: Some(1521),
    ssh_tunnel: false,
    ..POSTGRES
};

const OCEANBASE_ORACLE: Adapter = Adapter {
    id: AdapterId::OceanbaseOracle,
    label: "OceanBase（Oracle 租户 · TNS）",
    agent_structure: false,
    agent_query: false,
    ..ORACLE
};

const SQLSERVER: Adapter = Adapter {
    id: AdapterId::Sqlserver,
    label: "SQL Server",
    default_port: Some(1433),
    query_cancellation: QueryCancellation::ServerInterrupt,
    agent_structure_by_name: true,
    agent_query: true,
    agent_query_by_name: true,
    ..ORACLE
};

const FIREBIRD: Adapter = Adapter {
    id: AdapterId::Firebird,
    label: "Firebird",
    default_port: Some(3050),
    verified_tls: false,
    agent_query: true,
    agent_query_by_name: true,
    ..SQLSERVER
};

const GAUSSDB: Adapter = Adapter {
    id: AdapterId::Gaussdb,
    label: "GaussDB",
    default_port: Some(5432),
    query_cancellation: QueryCancellation::StopReading,
    agent_structure: false,
    agent_structure_by_name: false,
    agent_query: false,
    agent_query_by_name: false,
    ..SQLSERVER
};

const GBASE8C: Adapter = Adapter {
    id: AdapterId::Gbase8c,
    label: "GBase 8c",
    default_port: Some(15400),
    query_cancellation: QueryCancellation::ServerInterrupt,
    ..GAUSSDB
};

const HIVE: Adapter = Adapter {
    id: AdapterId::Hive,
    label: "Apache Hive",
    default_port: Some(10000),
    query_cancellation: QueryCancellation::ServerInterrupt,
    tab_transactions: false,
    agent_structure: true,
    agent_structure_by_name: true,
    agent_query: false,
    agent_query_by_name: false,
    ..GAUSSDB
};

const IRIS: Adapter = Adapter {
    id: AdapterId::Iris,
    label: "InterSystems IRIS",
    default_port: Some(1972),
    verified_tls: false,
    ssh_tunnel: true,
    agent_structure: true,
    agent_structure_by_name: true,
    agent_query: true,
    agent_query_by_name: true,
    ..GAUSSDB
};

const CACHE: Adapter = Adapter {
    id: AdapterId::Cache,
    label: "InterSystems Caché",
    agent_structure: false,
    agent_structure_by_name: false,
    agent_query: false,
    agent_query_by_name: false,
    ..IRIS
};

const DAMENG: Adapter = Adapter {
    id: AdapterId::Dameng,
    label: "达梦 DM8",
    default_port: Some(5236),
    ssh_tunnel: false,
    agent_structure: true,
    agent_structure_by_name: true,
    agent_query: true,
    agent_query_by_name: true,
    ..IRIS
};

const GBASE8S: Adapter = Adapter {
    id: AdapterId::Gbase8s,
    label: "GBase 8s",
    default_port: Some(9088),
    agent_structure: true,
    agent_query: true,
    agent_query_by_name: true,
    ..DAMENG
};

const MEILISEARCH: Adapter = Adapter {
    id: AdapterId::Meilisearch,
    label: "Meilisearch",
    default_port: None,
    object_levels: &["index", "document"],
    verified_tls: true,
    query_cancellation: QueryCancellation::StopReading,
    tab_transactions: false,
    agent_structure: true,
    agent_structure_by_name: true,
    agent_query: true,
    agent_query_by_name: true,
    ..SQLITE
};

const REDIS: Adapter = Adapter {
    id: AdapterId::Redis,
    label: "Redis",
    default_port: Some(6379),
    object_levels: &["key"],
    agent_query_by_name: true,
    agent_structure_by_name: true,
    ..MEILISEARCH
};

const ELASTICSEARCH: Adapter = Adapter {
    id: AdapterId::Elasticsearch,
    label: "Elasticsearch",
    default_port: Some(9200),
    agent_structure: false,
    agent_structure_by_name: false,
    agent_query: false,
    agent_query_by_name: false,
    ..MEILISEARCH
};

const ELASTICSEARCH_SCOPED: Adapter = Adapter {
    agent_structure: true,
    ..ELASTICSEARCH
};

const OPENSEARCH: Adapter = Adapter {
    id: AdapterId::Opensearch,
    label: "OpenSearch",
    agent_query: false,
    ..ELASTICSEARCH_SCOPED
};

const TYPESENSE: Adapter = Adapter {
    id: AdapterId::Typesense,
    label: "Typesense",
    default_port: Some(8108),
    agent_structure_by_name: true,
    ..ELASTICSEARCH_SCOPED
};

const QDRANT: Adapter = Adapter {
    id: AdapterId::Qdrant,
    label: "Qdrant",
    default_port: Some(6333),
    object_levels: &["collection", "point"],
    agent_structure: true,
    agent_structure_by_name: true,
    ..ELASTICSEARCH
};

const CHROMA: Adapter = Adapter {
    id: AdapterId::Chroma,
    label: "Chroma",
    default_port: Some(8000),
    agent_structure: true,
    agent_structure_by_name: false,
    agent_query: true,
    ..QDRANT
};

const MILVUS: Adapter = Adapter {
    id: AdapterId::Milvus,
    label: "Milvus",
    default_port: Some(19530),
    agent_query: false,
    ..CHROMA
};
const WEAVIATE: Adapter = Adapter {
    id: AdapterId::Weaviate,
    label: "Weaviate",
    default_port: Some(8080),
    agent_structure_by_name: true,
    agent_query: false,
    ..CHROMA
};

const ETCD: Adapter = Adapter {
    id: AdapterId::Etcd,
    label: "etcd v3",
    default_port: Some(2379),
    object_levels: &["key"],
    agent_structure: true,
    agent_query: true,
    ..ELASTICSEARCH
};

const MONGODB: Adapter = Adapter {
    id: AdapterId::Mongodb,
    label: "MongoDB",
    default_port: Some(27017),
    object_levels: &["database", "collection", "document"],
    agent_structure: true,
    agent_query: true,
    ..ELASTICSEARCH
};

const ZOOKEEPER: Adapter = Adapter {
    id: AdapterId::Zookeeper,
    label: "ZooKeeper",
    default_port: Some(2181),
    object_levels: &["node"],
    agent_structure: true,
    agent_query: true,
    ..ELASTICSEARCH
};

const NACOS: Adapter = Adapter {
    id: AdapterId::Nacos,
    label: "Nacos",
    default_port: Some(8848),
    object_levels: &["namespace", "configuration"],
    agent_structure: true,
    agent_structure_by_name: true,
    ..ELASTICSEARCH
};

const XXLJOB: Adapter = Adapter {
    id: AdapterId::Xxljob,
    label: "XXL-JOB",
    default_port: Some(8080),
    object_levels: &["executor", "job", "log"],
    agent_structure: true,
    agent_structure_by_name: true,
    ..ELASTICSEARCH
};

const RABBITMQ: Adapter = Adapter {
    id: AdapterId::Rabbitmq,
    label: "RabbitMQ",
    default_port: Some(15672),
    object_levels: &["vhost", "queue", "exchange", "message"],
    agent_structure: true,
    ..ELASTICSEARCH
};

const MQTT: Adapter = Adapter {
    id: AdapterId::Mqtt,
    label: "MQTT",
    default_port: Some(1883),
    object_levels: &["topic", "message"],
    agent_structure: true,
    ..ELASTICSEARCH
};

const KAFKA: Adapter = Adapter {
    id: AdapterId::Kafka,
    label: "Kafka",
    default_port: Some(9092),
    object_levels: &["topic", "partition", "message"],
    agent_structure: true,
    agent_structure_by_name: true,
    ..ELASTICSEARCH
};

const PULSAR: Adapter = Adapter {
    id: AdapterId::Pulsar,
    label: "Apache Pulsar",
    default_port: Some(6650),
    ..KAFKA
};

const ROCKETMQ: Adapter = Adapter {
    id: AdapterId::Rocketmq,
    label: "RocketMQ",
    default_port: Some(9876),
    object_levels: &["topic", "queue", "message"],
    verified_tls: false,
    ..KAFKA
};

pub const ADAPTERS: &[Adapter] = &[
    SQLITE,
    DUCKDB,
    POSTGRES,
    TIMESCALEDB,
    MYSQL,
    MARIADB,
    TIDB,
    KINGBASE,
    HIGHGO,
    VASTBASE,
    OPENGAUSS,
    GOLDENDB,
    OCEANBASE,
    OCEANBASE_ORACLE,
    YASHANDB,
    GBASE8A,
    DIROS,
    STARROCKS,
    GREPTIMEDB,
    SPHINX,
    COCKROACHDB,
    KWDB,
    QUESTDB,
    TRINO,
    PRESTO,
    CLICKHOUSE,
    TDENGINE,
    INFLUXDB,
    IOTDB,
    ORACLE,
    SQLSERVER,
    FIREBIRD,
    GAUSSDB,
    GBASE8C,
    HIVE,
    IRIS,
    CACHE,
    DAMENG,
    GBASE8S,
    MEILISEARCH,
    ELASTICSEARCH_SCOPED,
    OPENSEARCH,
    TYPESENSE,
    QDRANT,
    CHROMA,
    MILVUS,
    WEAVIATE,
    ETCD,
    MONGODB,
    ZOOKEEPER,
    NACOS,
    XXLJOB,
    RABBITMQ,
    MQTT,
    KAFKA,
    PULSAR,
    ROCKETMQ,
    REDIS,
];

impl Driver {
    pub(crate) fn adapter(self) -> Adapter {
        match self {
            Self::Postgres => POSTGRES,
            Self::Timescaledb => TIMESCALEDB,
            Self::Mysql => MYSQL,
            Self::Mariadb => MARIADB,
            Self::Tidb => TIDB,
            Self::Kingbase => KINGBASE,
            Self::Highgo => HIGHGO,
            Self::Vastbase => VASTBASE,
            Self::Opengauss => OPENGAUSS,
            Self::Goldendb => GOLDENDB,
            Self::Oceanbase => OCEANBASE,
            Self::OceanbaseOracle => OCEANBASE_ORACLE,
            Self::Yashandb => YASHANDB,
            Self::Gbase8a => GBASE8A,
            Self::Diros => DIROS,
            Self::Starrocks => STARROCKS,
            Self::Greptimedb => GREPTIMEDB,
            Self::Sphinx => SPHINX,
            Self::Cockroachdb => COCKROACHDB,
            Self::Kwdb => KWDB,
            Self::Questdb => QUESTDB,
            Self::Trino => TRINO,
            Self::Presto => PRESTO,
            Self::Clickhouse => CLICKHOUSE,
            Self::Tdengine => TDENGINE,
            Self::Influxdb => INFLUXDB,
            Self::Iotdb => IOTDB,
            Self::Oracle => ORACLE,
            Self::Sqlserver => SQLSERVER,
            Self::Firebird => FIREBIRD,
            Self::Gaussdb => GAUSSDB,
            Self::Gbase8c => GBASE8C,
            Self::Hive => HIVE,
            Self::Iris => IRIS,
            Self::Cache => CACHE,
            Self::Dameng => DAMENG,
            Self::Gbase8s => GBASE8S,
        }
    }
}

impl crate::meilisearch::SearchEngine {
    pub(crate) fn adapter(self) -> Adapter {
        match self {
            Self::Meilisearch => MEILISEARCH,
            Self::Elasticsearch => ELASTICSEARCH_SCOPED,
            Self::Opensearch => OPENSEARCH,
            Self::Typesense => TYPESENSE,
            Self::Qdrant => QDRANT,
            Self::Chroma => CHROMA,
            Self::Milvus => MILVUS,
            Self::Weaviate => WEAVIATE,
            Self::Etcd => ETCD,
            Self::Mongodb => MONGODB,
            Self::Zookeeper => ZOOKEEPER,
            Self::Nacos => NACOS,
            Self::Xxljob => XXLJOB,
            Self::Rabbitmq => RABBITMQ,
            Self::Mqtt => MQTT,
            Self::Kafka => KAFKA,
            Self::Pulsar => PULSAR,
            Self::Rocketmq => ROCKETMQ,
        }
    }
}

impl Profile {
    pub fn adapter(&self) -> Adapter {
        if self.redis.is_some() {
            return REDIS;
        }
        if let Some(target) = &self.meilisearch {
            return target.engine.adapter();
        }
        match &self.network {
            Some(target)
                if target.driver == Driver::Influxdb
                    && target.influx.as_ref().is_some_and(|options| {
                        crate::influx::agent_query_enabled(options.version)
                    }) =>
            {
                Adapter {
                    agent_query: true,
                    agent_query_by_name: true,
                    ..INFLUXDB
                }
            }
            Some(target) => target.driver.adapter(),
            None => match self.file_driver {
                FileDriver::Sqlite => SQLITE,
                FileDriver::Duckdb => DUCKDB,
            },
        }
    }
}

pub async fn apply_network_changes(
    profile: &Profile,
    schema: &str,
    table: &str,
    columns: &[String],
    changes: Vec<Change>,
) -> Result<usize> {
    let driver = profile
        .network
        .as_ref()
        .ok_or_else(|| crate::Error::Invalid("请选择网络数据库连接".into()))?
        .driver;
    if !driver.supports_grid() {
        return Err(crate::Error::Invalid("此适配器的网格提交尚未启用".into()));
    }
    match driver.protocol() {
        SqlProtocol::Postgres => {
            crate::apply_postgres_grid(profile, schema, table, columns, changes).await
        }
        SqlProtocol::Mysql => {
            crate::apply_mysql_grid(profile, schema, table, columns, changes).await
        }
        SqlProtocol::Oracle => {
            crate::oracle_grid::apply(profile, schema, table, columns, changes).await
        }
        SqlProtocol::Native => {
            crate::native_sql::apply(profile, schema, table, columns, changes).await
        }
        SqlProtocol::Http => Err(crate::Error::Invalid("此适配器的网格提交尚未启用".into())),
    }
}

pub async fn commit_network_grid(
    profile: &Profile,
    schema: &str,
    table: &str,
    columns: &[String],
    changes: Vec<Change>,
    mode: GridWriteMode,
) -> Result<GridCommit> {
    commit_network_grid_at_revision(profile, schema, table, columns, changes, mode, None).await
}

pub async fn commit_network_grid_at_revision(
    profile: &Profile,
    schema: &str,
    table: &str,
    columns: &[String],
    changes: Vec<Change>,
    mode: GridWriteMode,
    table_revision: Option<&str>,
) -> Result<GridCommit> {
    let _table_lock = match profile.network.as_ref().map(|target| target.driver) {
        Some(Driver::Clickhouse | Driver::Diros | Driver::Starrocks)
            if mode == GridWriteMode::PerRow && !profile.read_only =>
        {
            let workspace = profile
                .workspace
                .as_deref()
                .ok_or_else(|| crate::Error::Invalid("请重新打开工作区连接".into()))?;
            let revision =
                table_revision.ok_or_else(|| crate::Error::Invalid("请刷新表结构后编辑".into()))?;
            Some(crate::grid::lock_table(workspace, revision)?)
        }
        _ => None,
    };
    if let Some(target) = profile
        .network
        .as_ref()
        .filter(|t| t.driver == Driver::Clickhouse)
    {
        if profile.read_only || mode != GridWriteMode::PerRow {
            return Err(crate::Error::Invalid(
                "ClickHouse 需要可写连接和逐行提交".into(),
            ));
        }
        let revision =
            table_revision.ok_or_else(|| crate::Error::Invalid("请刷新表结构后编辑".into()))?;
        return crate::http_sql::Session::new(target, false)?
            .clickhouse_commit(
                &profile.network_credentials()?,
                schema,
                table,
                columns,
                &changes,
                revision,
            )
            .await;
    }
    if mode == GridWriteMode::PerRow
        || profile
            .network
            .as_ref()
            .is_some_and(|t| t.driver.uses_mysql())
    {
        return crate::mysql_grid::commit_mysql_grid(
            profile,
            schema,
            table,
            columns,
            changes,
            mode,
            table_revision,
        )
        .await;
    }
    let applied = apply_network_changes(profile, schema, table, columns, changes).await?;
    Ok(GridCommit::Atomic { applied })
}

#[cfg(test)]
mod tests {
    use super::{
        ADAPTERS, DUCKDB, Driver, ELASTICSEARCH, ELASTICSEARCH_SCOPED, OPENSEARCH, SQLITE,
    };

    #[test]
    fn agent_query_capabilities_require_matching_structure_capabilities() {
        for adapter in ADAPTERS {
            assert!(
                !adapter.agent_query || adapter.agent_structure,
                "{} enables queries without structure authorization",
                adapter.label
            );
            assert!(
                !adapter.agent_query_by_name || adapter.agent_query,
                "{} enables name-based query grants without query support",
                adapter.label
            );
            assert!(
                !adapter.agent_structure_by_name || adapter.agent_structure,
                "{} enables name-based structure grants without structure support",
                adapter.label
            );
        }
    }

    #[test]
    fn elastic_family_agent_queries_remain_disabled() {
        let elasticsearch = std::hint::black_box(ELASTICSEARCH);
        let scoped_elasticsearch = std::hint::black_box(ELASTICSEARCH_SCOPED);
        let opensearch = std::hint::black_box(OPENSEARCH);
        assert!(!elasticsearch.agent_structure);
        assert!(scoped_elasticsearch.agent_structure);
        assert!(!scoped_elasticsearch.agent_query);
        assert!(opensearch.agent_structure);
        assert!(!opensearch.agent_query);
    }

    #[test]
    fn collection_grants_use_the_verified_identity_type() {
        use super::{CHROMA, MILVUS, QDRANT, TYPESENSE, WEAVIATE};

        for adapter in [CHROMA, MILVUS] {
            assert!(adapter.agent_structure);
            assert!(!adapter.agent_structure_by_name);
            assert!(!adapter.agent_query_by_name);
        }
        for adapter in [QDRANT, WEAVIATE, TYPESENSE] {
            assert!(adapter.agent_structure_by_name);
        }
    }

    #[test]
    fn native_sql_agent_queries_require_name_confirmation() {
        for adapter in [SQLITE, DUCKDB] {
            assert!(adapter.agent_structure);
            assert!(adapter.agent_query);
            assert!(adapter.agent_query_by_name);
        }
        for driver in [
            Driver::Sqlserver,
            Driver::Firebird,
            Driver::Dameng,
            Driver::Iris,
        ] {
            let adapter = driver.adapter();
            assert!(adapter.agent_structure);
            assert!(adapter.agent_structure_by_name);
            assert!(adapter.agent_query);
            assert!(adapter.agent_query_by_name);
        }
        let hive = Driver::Hive.adapter();
        assert!(hive.agent_structure_by_name);
        assert!(hive.agent_structure);
        assert!(!hive.agent_query);
        assert!(!hive.agent_query_by_name);
        let cache = Driver::Cache.adapter();
        assert!(!cache.agent_structure);
        assert!(!cache.agent_query);
        let kingbase = Driver::Kingbase.adapter();
        assert!(kingbase.agent_structure);
        assert!(!kingbase.agent_query);
        assert!(!kingbase.agent_query_by_name);
        let gaussdb = Driver::Gaussdb.adapter();
        let gbase8c = Driver::Gbase8c.adapter();
        assert!(!gaussdb.agent_structure);
        assert!(!gaussdb.agent_query);
        assert!(!gaussdb.agent_query_by_name);
        assert!(!gbase8c.agent_structure);
        assert!(!gbase8c.agent_query);
        assert!(!gbase8c.agent_query_by_name);
        assert!(Driver::Kwdb.adapter().agent_query);
        assert!(!Driver::Questdb.adapter().agent_query);
        assert!(!Driver::Greptimedb.adapter().agent_query);
        assert!(Driver::Greptimedb.adapter().agent_structure);
        assert!(Driver::Greptimedb.adapter().agent_structure_by_name);
        assert!(Driver::Sphinx.adapter().agent_structure_by_name);
        assert!(!Driver::Sphinx.adapter().agent_query);
    }
}
