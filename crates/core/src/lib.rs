mod adapters;
mod admin_http;
pub mod agent;
mod catalog;
mod chroma;
mod dameng;
pub mod duck;
mod duck_file;
mod elastic;
mod etcd;
mod firebird_script;
mod gauss;
mod grid;
mod history;
mod http_client;
mod http_sql;
mod influx;
mod iotdb;
mod kafka;
pub mod meilisearch;
mod meilisearch_agent;
mod messaging;
pub mod preferences;
pub use messaging::PublishReceipt;
mod milvus;
mod mongo;
mod mqtt;
mod mysql_agent;
mod mysql_analytic_grid;
mod mysql_analytics;
mod mysql_grid;
mod mysql_script;
mod nacos;
mod native_script;
mod native_sql;
mod network;
mod network_uri;
mod oracle;
mod oracle_agent;
mod oracle_grid;
mod postgres_agent;
mod postgres_grid;
mod qdrant;
mod rabbitmq;
mod redis_agent;
pub mod redis_store;
mod sqlite;
mod ssh;
mod store;
mod time_range;
mod typesense;
mod weaviate;
mod xxljob;
pub use xxljob::JobAction;
mod zookeeper;

pub use adapters::{
    ADAPTERS, Adapter, AdapterId, apply_network_changes, commit_network_grid,
    commit_network_grid_at_revision,
};
pub use catalog::{ObjectIndex, sqlite_indexes};
pub use firebird_script::firebird_current_statement;
pub use history::{HistoryEntry, HistoryPage, QueryStatus};
pub use mysql_grid::apply_mysql_grid;
pub use mysql_script::mysql_current_statement;
pub use native_script::native_current_statement;
pub use network::{
    Driver, HiveTransport, InfluxOptions, InfluxVersion, NetworkSession, NetworkTarget, TlsMode,
};
pub use network_uri::{
    ImportedConnection, ImportedCustom, parse_custom, parse_custom_uri, parse_network_dsn,
    parse_network_uri,
};
pub use oracle::oracle_current_statement;
pub use postgres_grid::apply_postgres_grid;
pub use sqlite::{
    Cell, ObjectColumn, QueryOutput, ResultSet, RowBatch, SchemaObject, SqlCatalog,
    SqlCatalogField, SqliteSession, WriteColumnInfo, create_sample_file, execute, objects,
    sql_catalog, sqlite_current_statement, sqlite_write_columns, visit_sqlite_catalog, write_csv,
};
pub use ssh::{SshAuth, SshTarget};
pub use store::{
    AgentGroup, FileDriver, NetworkCredentials, NetworkInput, Profile, ProfileInput, ProfileSave,
    RedisInput, SearchInput, Store, workspace_open_error,
};
pub use time_range::TimeRange;
pub use time_range::TimeRange as InfluxTimeRange;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    DuckDb(#[from] duckdb::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Csv(#[from] csv::Error),
    #[error(transparent)]
    Config(#[from] serde_json::Error),
    #[error("数据库连接中断")]
    ConnectionLost,
    #[error("数据库无法确认语句是否完成（错误码 40003）")]
    StatementCompletionUnknown,
    #[error("{message}")]
    GridChange { index: usize, message: String },
    #[error("事务提交结果未知，请核对数据库中的实际变更")]
    GridCommitUnknown,
    #[error("Redis 写入结果未知，请重新读取目标键核对")]
    RedisWriteUnknown,
    #[error("搜索服务写入结果未知，请核对原索引和实际数据")]
    SearchWriteUnknown,
    #[error("InfluxDB 批次可能已写入部分数据点，请查询实际结果后再处理失败的数据点")]
    InfluxPartialWrite,
    #[error("数据库中止了查询")]
    QueryInterrupted,
    #[error("Oracle 返回 ORA-01466，当前快照无法读取已变更的表定义")]
    OracleSnapshotChanged,
    #[error("已断开查询连接，无法确认服务器是否已停止执行")]
    CancelUnconfirmed,
}

pub type Result<T> = std::result::Result<T, Error>;
pub use grid::{
    Change, GridCommit, GridRowOutcome, GridWriteMode, SqliteCatalog, TableData, apply_changes,
    browse_table, describe_table,
};
