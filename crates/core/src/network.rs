use std::{
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    ops::{ControlFlow, Deref, DerefMut},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::{TryStreamExt, stream::BoxStream};
use serde::{Deserialize, Serialize};
use sqlparser::{
    ast::{Query, SetExpr, Statement, Visit, Visitor},
    dialect::{Dialect, HiveDialect, MsSqlDialect, MySqlDialect, OracleDialect, PostgreSqlDialect},
    parser::Parser,
};
use sqlx::{
    AssertSqlSafe, Column, ConnectOptions, Either, MySqlConnection, PgConnection, Row, Type,
    TypeInfo, ValueRef,
    mysql::{MySqlConnectOptions, MySqlDatabaseError, MySqlRow, MySqlSslMode},
    postgres::{PgConnectOptions, PgRow, PgSslMode},
};
use tokio::net::{TcpStream, lookup_host};

use crate::{
    Cell, Error, GridWriteMode, NetworkCredentials, ObjectColumn, ObjectIndex, QueryOutput, Result,
    ResultSet, RowBatch, SchemaObject, SqlCatalog, SqlCatalogField, SshTarget, TableData, grid,
    http_sql, native_sql, oracle, sqlite, ssh::Forward,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(3);
pub(crate) const CHECK_TIMEOUT: Duration = Duration::from_secs(30);

// 握手后还可能检查扩展、版本或目录。总时限只覆盖连接测试，保存配置在测试成功后进行。
pub(crate) async fn check_connection(check: impl Future<Output = Result<()>>) -> Result<()> {
    tokio::time::timeout(CHECK_TIMEOUT, check)
        .await
        .map_err(|_| Error::Invalid("连接检查超时（30 秒），请核对网络和服务状态".into()))?
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Driver {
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
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SqlProtocol {
    Postgres,
    Mysql,
    Oracle,
    Native,
    Http,
}

impl Driver {
    pub(crate) fn protocol(self) -> SqlProtocol {
        match self {
            Self::Postgres
            | Self::Timescaledb
            | Self::Kingbase
            | Self::Highgo
            | Self::Cockroachdb
            | Self::Kwdb
            | Self::Questdb => SqlProtocol::Postgres,
            Self::Mysql
            | Self::Mariadb
            | Self::Tidb
            | Self::Goldendb
            | Self::Oceanbase
            | Self::Yashandb
            | Self::Gbase8a
            | Self::Diros
            | Self::Starrocks
            | Self::Greptimedb
            | Self::Sphinx => SqlProtocol::Mysql,
            Self::Oracle | Self::OceanbaseOracle => SqlProtocol::Oracle,
            Self::Sqlserver
            | Self::Firebird
            | Self::Vastbase
            | Self::Opengauss
            | Self::Gaussdb
            | Self::Gbase8c
            | Self::Hive
            | Self::Iris
            | Self::Cache
            | Self::Dameng
            | Self::Gbase8s => SqlProtocol::Native,
            Self::Trino
            | Self::Presto
            | Self::Clickhouse
            | Self::Tdengine
            | Self::Influxdb
            | Self::Iotdb => SqlProtocol::Http,
        }
    }

    pub fn uses_mysql(self) -> bool {
        self.protocol() == SqlProtocol::Mysql
    }

    fn mysql_read_transaction(self) -> &'static str {
        if self == Self::Tidb {
            "START TRANSACTION READ ONLY AS OF TIMESTAMP NOW(3) - INTERVAL 1 SECOND"
        } else {
            "START TRANSACTION READ ONLY"
        }
    }

    pub fn uses_postgres(self) -> bool {
        self.protocol() == SqlProtocol::Postgres
    }

    pub fn uses_oracle(self) -> bool {
        self.protocol() == SqlProtocol::Oracle
    }

    pub fn supports_query_schema(self) -> bool {
        self.uses_postgres() || self.uses_gauss() || matches!(self, Self::Trino | Self::Presto)
    }

    pub(crate) fn uses_gauss(self) -> bool {
        matches!(
            self,
            Self::Opengauss | Self::Gaussdb | Self::Gbase8c | Self::Vastbase
        )
    }

    pub(crate) fn uses_iris(self) -> bool {
        matches!(self, Self::Iris | Self::Cache)
    }

    fn uses_analytic_mysql(self) -> bool {
        matches!(self, Self::Diros | Self::Starrocks | Self::Greptimedb)
    }

    pub(crate) fn supports_grid(self) -> bool {
        matches!(
            self,
            Self::Postgres
                | Self::Timescaledb
                | Self::Kingbase
                | Self::Highgo
                | Self::Vastbase
                | Self::Opengauss
                | Self::Cockroachdb
                | Self::Kwdb
                | Self::Mysql
                | Self::Mariadb
                | Self::Goldendb
                | Self::Tidb
                | Self::Oceanbase
                | Self::Yashandb
                | Self::Diros
                | Self::Starrocks
                | Self::Clickhouse
                | Self::Oracle
                | Self::OceanbaseOracle
                | Self::Sqlserver
                | Self::Firebird
                | Self::Gaussdb
                | Self::Gbase8c
                | Self::Dameng
                | Self::Gbase8s
                | Self::Iris
                | Self::Cache
        )
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TlsMode {
    Disabled,
    Verified,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub enum InfluxVersion {
    #[serde(rename = "1")]
    V1,
    #[serde(rename = "2")]
    V2,
    #[serde(rename = "3")]
    V3,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct InfluxOptions {
    pub version: InfluxVersion,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub organization: String,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HiveTransport {
    SaslPlain,
    Http,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkTarget {
    pub driver: Driver,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    pub tls: TlsMode,
    pub ca_file: Option<PathBuf>,
    pub ssh: Option<SshTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub influx: Option<InfluxOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hive_transport: Option<HiveTransport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hive_http_path: Option<String>,
}

impl NetworkTarget {
    pub fn mysql_server(&self) -> bool {
        self.driver == Driver::Mysql && self.database.is_empty()
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let no_database_login = matches!(self.driver, Driver::Sphinx | Driver::Influxdb);
        if self.host.trim().is_empty()
            || self.host.starts_with('/')
            || self.port == 0
            || (!self.mysql_server() && self.database.trim().is_empty())
            || (!no_database_login && self.user.trim().is_empty())
        {
            return Err(Error::Invalid(if self.mysql_server() {
                "请输入有效的主机、端口和用户名".into()
            } else {
                "请输入有效的主机、端口、数据库和用户名".into()
            }));
        }
        if self.driver == Driver::Sphinx && self.database != "default" {
            return Err(Error::Invalid("Sphinx 使用默认索引命名空间".into()));
        }
        if self.driver == Driver::Iotdb {
            crate::iotdb::path(&self.database)?;
        }
        if (self.hive_transport.is_some() && self.driver != Driver::Hive)
            || self.hive_http_path.as_ref().is_some_and(|path| {
                self.hive_transport != Some(HiveTransport::Http)
                    || !path.starts_with('/')
                    || path.starts_with("//")
                    || path.contains(['?', '#', '\\'])
                    || path.chars().any(char::is_control)
            })
        {
            return Err(Error::Invalid("请输入有效的 Hive HTTP 路径".into()));
        }
        match (self.driver, &self.server_name) {
            (Driver::Gbase8s, Some(name))
                if !name.is_empty()
                    && name.len() <= 128
                    && name
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-')) => {}
            (Driver::Gbase8s, _) => {
                return Err(Error::Invalid("请输入 GBase 8s 的 DBSERVERNAME".into()));
            }
            (_, Some(_)) => return Err(Error::Invalid("实例名仅用于 GBase 8s".into())),
            _ => {}
        }
        match (self.driver, &self.influx) {
            (Driver::Influxdb, Some(options)) if options.version == InfluxVersion::V2 => {
                if options.organization.trim().is_empty() || !self.user.is_empty() {
                    return Err(Error::Invalid(
                        "InfluxDB 2.x 需要组织和存储于系统凭据库的 API Token".into(),
                    ));
                }
            }
            (Driver::Influxdb, Some(options))
                if options.organization.is_empty()
                    && (options.version == InfluxVersion::V1 || self.user.is_empty()) => {}
            (Driver::Influxdb, _) | (_, Some(_)) => {
                return Err(Error::Invalid(
                    "请选择有效的 InfluxDB 主版本及认证配置".into(),
                ));
            }
            _ => {}
        }
        if self.tls == TlsMode::Verified && !self.driver.adapter().verified_tls {
            return Err(Error::Invalid("此适配器未启用原生 TLS".into()));
        }
        if matches!(self.tls, TlsMode::Verified)
            && self.ca_file.as_ref().is_some_and(|path| !path.is_file())
        {
            return Err(Error::Invalid("找不到 TLS CA 证书文件".into()));
        }
        if let Some(ssh) = &self.ssh {
            if !self.driver.adapter().ssh_tunnel {
                return Err(Error::Invalid("此适配器尚未启用 SSH 隧道".into()));
            }
            ssh.validate()?;
        }
        Ok(())
    }

    pub(crate) async fn postgres(
        &self,
        credentials: &NetworkCredentials,
    ) -> Result<DatabaseConnection<PgConnection>> {
        let forward = self.forward(credentials).await?;
        let mut options = PgConnectOptions::new_without_pgpass()
            .highgo_sm3(self.driver == Driver::Highgo)
            .host(&self.host)
            .port(self.port)
            .database(&self.database)
            .username(&self.user)
            .password(&credentials.database)
            .ssl_mode(match self.tls {
                TlsMode::Disabled => PgSslMode::Disable,
                TlsMode::Verified => PgSslMode::VerifyFull,
            })
            .disable_statement_logging();
        if let Some(path) = self.ca_file.as_ref() {
            options = options.ssl_root_cert(path);
        }
        let connection = connect(async {
            let socket = self.sql_socket(forward.as_ref()).await?;
            PgConnection::connect_on(&options, socket).await
        })
        .await?;
        Ok(DatabaseConnection {
            connection,
            _forward: forward,
        })
    }

    pub(crate) async fn mysql(
        &self,
        credentials: &NetworkCredentials,
    ) -> Result<DatabaseConnection<MySqlConnection>> {
        self.mysql_in_database(credentials, None).await
    }

    // 只有未指定默认库的 MySQL 桌面连接可以按对象选择数据库。
    pub(crate) async fn mysql_in_database(
        &self,
        credentials: &NetworkCredentials,
        schema: Option<&str>,
    ) -> Result<DatabaseConnection<MySqlConnection>> {
        let database = if self.mysql_server() {
            schema.unwrap_or_default()
        } else {
            &self.database
        };
        if database.contains('\0') || (!database.is_empty() && database.trim().is_empty()) {
            return Err(Error::Invalid("数据库名称无效".into()));
        }
        let forward = self.forward(credentials).await?;
        let mut options = MySqlConnectOptions::new()
            .host(&self.host)
            .port(self.port)
            .username(&self.user)
            .password(&credentials.database)
            .ssl_mode(match self.tls {
                TlsMode::Disabled => MySqlSslMode::Disabled,
                TlsMode::Verified => MySqlSslMode::VerifyIdentity,
            })
            .yashandb_handshake(self.driver == Driver::Yashandb)
            .doris_prepare(self.driver == Driver::Diros)
            .disable_statement_logging();
        if self.driver != Driver::Sphinx && !database.is_empty() {
            options = options.database(database);
        }
        if let Some(path) = self.ca_file.as_ref() {
            options = options.ssl_ca(path);
        }
        if self.driver.uses_analytic_mysql()
            || matches!(self.driver, Driver::Sphinx | Driver::Yashandb)
        {
            options = options
                .pipes_as_concat(false)
                .no_engine_substitution(false)
                .timezone(None)
                .set_names(false)
                .found_rows(false);
        }
        let connection = connect(async {
            let socket = self.sql_socket(forward.as_ref()).await?;
            options.connect_on(socket).await
        })
        .await?;
        Ok(DatabaseConnection {
            connection,
            _forward: forward,
        })
    }

    async fn sql_socket(&self, forward: Option<&Forward>) -> std::io::Result<TcpStream> {
        let socket = if let Some(forward) = forward {
            TcpStream::connect((Ipv4Addr::LOCALHOST, forward.port)).await?
        } else {
            let host = self.host.trim_matches(&['[', ']'][..]);
            let addresses = lookup_host((host, self.port)).await?;
            connect_addresses(addresses).await?
        };
        socket.set_nodelay(true)?;
        Ok(socket)
    }

    pub(crate) async fn forward(
        &self,
        credentials: &NetworkCredentials,
    ) -> Result<Option<Forward>> {
        match &self.ssh {
            Some(ssh) => Ok(Some(
                ssh.forward(
                    &credentials.ssh,
                    &self.host,
                    self.port,
                    self.driver.uses_gauss(),
                )
                .await?,
            )),
            None => Ok(None),
        }
    }

    pub async fn test(&self, credentials: &NetworkCredentials) -> Result<()> {
        self.validate()?;
        check_connection(self.probe(credentials)).await
    }

    async fn probe(&self, credentials: &NetworkCredentials) -> Result<()> {
        match self.driver.protocol() {
            SqlProtocol::Postgres => {
                let mut db = self.postgres(credentials).await?;
                if self.driver == Driver::Timescaledb {
                    let installed: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM pg_catalog.pg_extension WHERE extname = 'timescaledb')",
                    )
                    .fetch_one(&mut *db)
                    .await
                    .map_err(database_error)?;
                    if !installed {
                        return Err(Error::Invalid("所选数据库未启用 TimescaleDB 扩展".into()));
                    }
                } else if self.driver == Driver::Questdb {
                    sqlx::raw_sql("SELECT build()")
                        .execute(&mut *db)
                        .await
                        .map_err(database_error)?;
                }
            }
            SqlProtocol::Mysql => {
                let mut db = self.mysql(credentials).await?;
                if matches!(self.driver, Driver::Sphinx | Driver::Yashandb) {
                    mysql_show_tables(&mut db, self.driver, &self.database).await?;
                } else if self.driver == Driver::Tidb {
                    sqlx::query_scalar::<_, String>("SELECT TIDB_VERSION()")
                        .fetch_one(&mut *db)
                        .await
                        .map_err(|_| Error::Invalid("未能确认目标数据库为 TiDB".into()))?;
                }
            }
            SqlProtocol::Oracle => {
                oracle::Connection::open(self, credentials).await?;
            }
            SqlProtocol::Native => {
                native_sql::Session::open(self, credentials, true).await?;
            }
            SqlProtocol::Http => {
                http_sql::Session::new(self, true)?
                    .test(credentials)
                    .await?
            }
        }
        Ok(())
    }

    pub async fn objects(&self, credentials: NetworkCredentials) -> Result<Vec<SchemaObject>> {
        self.schema_objects(credentials, None).await
    }

    pub async fn schemas(&self, credentials: NetworkCredentials) -> Result<Vec<String>> {
        if self.driver.protocol() == SqlProtocol::Native {
            return native_sql::schemas(self, &credentials).await;
        }
        if self.driver.protocol() == SqlProtocol::Http {
            return http_sql::Session::new(self, true)?
                .schemas(&credentials)
                .await;
        }
        if self.driver == Driver::Questdb {
            return Ok(vec!["public".into()]);
        }
        if self.driver.uses_oracle() {
            return oracle::schemas(&mut oracle::Connection::open(self, &credentials).await?).await;
        }
        if self.mysql_server() {
            return sqlx::query_scalar(
                "SELECT schema_name FROM information_schema.schemata ORDER BY schema_name",
            )
            .fetch_all(&mut *self.mysql(&credentials).await?)
            .await
            .map_err(database_error);
        }
        if !self.driver.uses_postgres() {
            return Ok(vec![self.database.clone()]);
        }
        sqlx::query_scalar(
            "SELECT nspname::text FROM pg_catalog.pg_namespace
             WHERE nspname <> 'information_schema' AND nspname !~ '^pg_'
               AND (pg_catalog.has_schema_privilege(oid, 'USAGE')
                    OR ($2 AND nspname::text IN (SELECT table_schema::text FROM information_schema.tables)))
               AND (NOT $1 OR nspname !~ '^_timescaledb_')
               AND (NOT $2 OR nspname <> 'kwdb_internal')
             ORDER BY nspname",
        )
        .bind(self.driver == Driver::Timescaledb)
        .bind(self.driver == Driver::Kwdb)
        .fetch_all(&mut *self.postgres(&credentials).await?)
        .await
        .map_err(database_error)
    }

    pub async fn schema_objects(
        &self,
        credentials: NetworkCredentials,
        schema: Option<&str>,
    ) -> Result<Vec<SchemaObject>> {
        if self.driver == Driver::Questdb {
            if schema.is_some_and(|schema| schema != "public") {
                return Ok(Vec::new());
            }
            let mut db = self.postgres(&credentials).await?;
            return quest_objects(&mut db).await;
        }
        if matches!(
            self.driver,
            Driver::Sphinx | Driver::Yashandb | Driver::Oceanbase
        ) {
            if schema.is_some_and(|schema| schema != self.database) {
                return Ok(Vec::new());
            }
            let mut db = self.mysql(&credentials).await?;
            return mysql_show_tables(&mut db, self.driver, &self.database).await;
        }
        let rows: Vec<(String, String, String)> = match self.driver.protocol() {
            SqlProtocol::Postgres => sqlx::query_as(
                "SELECT table_schema::text, table_name::text, table_type::text
                 FROM information_schema.tables WHERE table_schema NOT IN ('pg_catalog', 'information_schema')
                   AND ($1::text IS NULL OR table_schema = $1)
                   AND (NOT $2 OR table_schema !~ '^_timescaledb_')
                   AND (NOT $3 OR table_schema <> 'kwdb_internal')
                 ORDER BY table_schema, table_name"
            ).bind(schema).bind(self.driver == Driver::Timescaledb).bind(self.driver == Driver::Kwdb).fetch_all(&mut *self.postgres(&credentials).await?).await,
            SqlProtocol::Mysql if self.driver.uses_analytic_mysql() => {
                let schema = mysql_string_literal(schema.unwrap_or(&self.database));
                sqlx::raw_sql(AssertSqlSafe(format!(
                "SELECT table_schema, table_name, table_type FROM information_schema.tables
                 WHERE table_schema = {schema} ORDER BY table_name"
                )))
                .fetch_all(&mut *self.mysql(&credentials).await?)
                .await
                .and_then(|rows| {
                    rows.into_iter()
                        .map(|row| {
                            Ok((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))
                        })
                        .collect::<std::result::Result<Vec<_>, sqlx::Error>>()
                })
            }
            SqlProtocol::Mysql => sqlx::query_as(
                "SELECT table_schema, table_name, table_type FROM information_schema.tables
                 WHERE BINARY table_schema = BINARY DATABASE()
                   AND (? IS NULL OR BINARY table_schema = BINARY ?) ORDER BY table_name"
            ).bind(schema).bind(schema).fetch_all(&mut *self.mysql_in_database(&credentials, schema).await?).await,
            SqlProtocol::Oracle => return oracle::objects(&mut oracle::Connection::open(self, &credentials).await?, schema).await,
            SqlProtocol::Native => return native_sql::objects(self, &credentials, schema).await,
            SqlProtocol::Http => {
                let client = http_sql::Session::new(self, true)?;
                return if let Some(schema) = schema {
                    client.objects(&credentials, schema).await
                } else if matches!(self.driver, Driver::Clickhouse | Driver::Tdengine | Driver::Influxdb) {
                    client.objects(&credentials, &self.database).await
                } else {
                    let mut objects = Vec::new();
                    for schema in client.schemas(&credentials).await? {
                        objects.extend(client.objects(&credentials, &schema).await?);
                        if objects.len() > sqlite::ROW_LIMIT {
                            return Err(Error::Invalid("目录超过对象上限，请先选择 Schema".into()));
                        }
                    }
                    Ok(objects)
                };
            }
        }.map_err(database_error)?;
        Ok(rows
            .into_iter()
            .map(|(schema, name, kind)| SchemaObject {
                schema: Some(schema),
                name,
                kind: if kind == "VIEW" { "view" } else { "table" }.into(),
            })
            .collect())
    }

    pub async fn indexes(
        &self,
        credentials: NetworkCredentials,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ObjectIndex>> {
        if self.driver == Driver::Clickhouse {
            return http_sql::Session::new(self, true)?
                .clickhouse_indexes(&credentials, schema, table)
                .await;
        }
        if matches!(self.driver, Driver::Diros | Driver::Starrocks) {
            if schema != self.database {
                return Ok(Vec::new());
            }
            let mut db = self.mysql(&credentials).await?;
            return crate::mysql_analytics::indexes(&mut db, schema, table).await;
        }
        if self.driver == Driver::Yashandb {
            let mut db = self.mysql(&credentials).await?;
            return mysql_show_indexes(&mut db, schema, table).await;
        }
        if self.driver == Driver::Questdb {
            let mut db = self.postgres(&credentials).await?;
            let mut indexes = Vec::new();
            for row in quest_columns(&mut db, schema, table).await? {
                if row.try_get::<bool, _>("indexed").map_err(database_error)? {
                    indexes.push(ObjectIndex {
                        name: row.try_get("column").map_err(database_error)?,
                        unique: false,
                        primary_key: false,
                    });
                }
            }
            return Ok(indexes);
        }
        let rows: Vec<(String, bool, bool)> = match self.driver.protocol() {
            SqlProtocol::Postgres => sqlx::query_as(
                "SELECT idx.relname::text, i.indisunique, i.indisprimary
                 FROM pg_catalog.pg_index i JOIN pg_catalog.pg_class idx ON idx.oid = i.indexrelid
                 JOIN pg_catalog.pg_class t ON t.oid = i.indrelid
                 JOIN pg_catalog.pg_namespace n ON n.oid = t.relnamespace
                 WHERE n.nspname = $1 AND t.relname = $2 AND i.indisvalid
                   AND pg_catalog.has_schema_privilege(n.oid, 'USAGE')
                   AND pg_catalog.has_table_privilege(t.oid, 'SELECT, INSERT, UPDATE, DELETE, REFERENCES, TRIGGER, TRUNCATE')
                 ORDER BY idx.relname",
            ).bind(schema).bind(table).fetch_all(&mut *self.postgres(&credentials).await?).await,
            SqlProtocol::Mysql => sqlx::query_as(
                "SELECT DISTINCT index_name, non_unique = 0, index_name = 'PRIMARY'
                 FROM information_schema.statistics
                 WHERE BINARY table_schema = BINARY DATABASE() AND BINARY table_schema = BINARY ?
                   AND BINARY table_name = BINARY ? ORDER BY index_name",
            ).bind(schema).bind(table).fetch_all(&mut *self.mysql_in_database(&credentials, Some(schema)).await?).await,
            SqlProtocol::Oracle => return oracle::indexes(&mut oracle::Connection::open(self, &credentials).await?, schema, table).await,
            SqlProtocol::Native => return native_sql::indexes(self, &credentials, schema, table).await,
            SqlProtocol::Http => return Ok(Vec::new()),
        }.map_err(database_error)?;
        Ok(rows
            .into_iter()
            .map(|(name, unique, primary_key)| ObjectIndex {
                name,
                unique,
                primary_key,
            })
            .collect())
    }

    pub async fn sql_catalog(&self, credentials: NetworkCredentials) -> Result<SqlCatalog> {
        if matches!(self.driver, Driver::Sphinx | Driver::Yashandb) {
            let mut db = self.mysql(&credentials).await?;
            let mut fields = Vec::new();
            for object in mysql_show_tables(&mut db, self.driver, &self.database).await? {
                for (name, _) in
                    mysql_columns(&mut db, self.driver, &self.database, &object.name).await?
                {
                    fields.push(SqlCatalogField {
                        schema: self.database.clone(),
                        table: object.name.clone(),
                        name,
                    });
                }
            }
            return Ok(SqlCatalog {
                default_schema: Some(self.database.clone()),
                fields,
            });
        }
        if self.driver == Driver::Questdb {
            let mut db = self.postgres(&credentials).await?;
            let mut fields = Vec::new();
            for object in quest_objects(&mut db).await? {
                for (name, _) in
                    postgres_columns(&mut db, self.driver, "public", &object.name).await?
                {
                    fields.push(SqlCatalogField {
                        schema: "public".into(),
                        table: object.name.clone(),
                        name,
                    });
                }
            }
            return Ok(SqlCatalog {
                default_schema: Some("public".into()),
                fields,
            });
        }
        let (default_schema, columns) = match self.driver.protocol() {
            SqlProtocol::Postgres => {
                let mut db = self.postgres(&credentials).await?;
                let schema = sqlx::query_scalar("SELECT current_schema()::text")
                    .fetch_one(&mut *db)
                    .await
                    .map_err(database_error)?;
                let columns = sqlx::query_as(
                    "SELECT table_schema::text, table_name::text, column_name::text
                     FROM information_schema.columns
                     WHERE table_schema NOT IN ('pg_catalog', 'information_schema')
                       AND (NOT $1 OR table_schema !~ '^_timescaledb_')
                       AND (NOT $2 OR table_schema <> 'kwdb_internal')
                     ORDER BY table_schema, table_name, ordinal_position",
                )
                .bind(self.driver == Driver::Timescaledb)
                .bind(self.driver == Driver::Kwdb)
                .fetch_all(&mut *db)
                .await
                .map_err(database_error)?;
                (schema, columns)
            }
            SqlProtocol::Mysql if self.driver.uses_analytic_mysql() => {
                let schema = mysql_string_literal(&self.database);
                let mut db = self.mysql(&credentials).await?;
                let columns = sqlx::raw_sql(AssertSqlSafe(format!(
                    "SELECT table_schema, table_name, column_name FROM information_schema.columns\n                     WHERE table_schema = {schema} ORDER BY table_name, ordinal_position"
                )))
                .fetch_all(&mut *db)
                .await
                .map_err(database_error)?
                .into_iter()
                .map(|row| {
                    Ok((
                        row.try_get(0).map_err(database_error)?,
                        row.try_get(1).map_err(database_error)?,
                        row.try_get(2).map_err(database_error)?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
                (Some(self.database.clone()), columns)
            }
            SqlProtocol::Mysql => {
                let columns = sqlx::query_as(
                    "SELECT table_schema, table_name, column_name FROM information_schema.columns
                     WHERE table_schema = ? ORDER BY table_name, ordinal_position",
                )
                .bind(&self.database)
                .fetch_all(&mut *self.mysql(&credentials).await?)
                .await
                .map_err(database_error)?;
                (Some(self.database.clone()), columns)
            }
            SqlProtocol::Native => return native_sql::catalog(self, &credentials).await,
            SqlProtocol::Oracle => {
                return oracle::catalog(&mut oracle::Connection::open(self, &credentials).await?)
                    .await;
            }
            SqlProtocol::Http => {
                return http_sql::Session::new(self, true)?
                    .catalog(&credentials)
                    .await;
            }
        };
        Ok(SqlCatalog {
            default_schema,
            fields: columns
                .into_iter()
                .map(|(schema, table, name)| SqlCatalogField {
                    schema,
                    table,
                    name,
                })
                .collect(),
        })
    }

    /// 桌面权限页每批只建一次连接。目录可见性和字段类型与单表读取一致。
    pub async fn describe_postgres_tables(
        &self,
        credentials: NetworkCredentials,
        tables: &[(String, String)],
    ) -> Result<Vec<Vec<ObjectColumn>>> {
        if self.driver != Driver::Postgres || !(1..=20).contains(&tables.len()) {
            return Err(Error::Invalid(
                "请选择同一 PostgreSQL 连接中的 1 至 20 个对象".into(),
            ));
        }
        let (schemas, names): (Vec<_>, Vec<_>) = tables
            .iter()
            .map(|(schema, table)| (schema.as_str(), table.as_str()))
            .unzip();
        let mut db = self.postgres(&credentials).await?;
        // OFFSET 0 保留按对象查找的执行计划，避免每批扫描整个 pg_attribute。
        // 按输入序号分组，跨 Schema 同名、重复请求和不可见对象都不会错位。
        let mut rows = sqlx::query_as::<_, (i64, String, String)>(
            "SELECT t.pos, c.column_name::text, c.data_type::text
             FROM unnest($1::text[], $2::text[]) WITH ORDINALITY AS t(ns, rel, pos)
             CROSS JOIN LATERAL (
                 SELECT column_name, data_type, ordinal_position FROM information_schema.columns
                 WHERE table_schema = t.ns AND table_name = t.rel OFFSET 0
             ) AS c
             ORDER BY t.pos, c.ordinal_position",
        )
        .bind(schemas)
        .bind(names)
        .fetch(&mut *db);
        let mut columns: Vec<Vec<ObjectColumn>> = tables.iter().map(|_| Vec::new()).collect();
        while let Some((pos, name, declared_type)) =
            rows.try_next().await.map_err(database_error)?
        {
            let index = usize::try_from(pos).ok().and_then(|n| n.checked_sub(1));
            let group = index
                .and_then(|i| columns.get_mut(i))
                .ok_or_else(|| Error::Invalid("字段与对象无法对应，请重新读取目录。".into()))?;
            group.push(ObjectColumn {
                name,
                declared_type,
            });
        }
        Ok(columns)
    }

    pub async fn describe(
        &self,
        credentials: NetworkCredentials,
        schema: &str,
        name: &str,
    ) -> Result<Vec<ObjectColumn>> {
        let columns = match self.driver.protocol() {
            SqlProtocol::Postgres => {
                postgres_columns(
                    &mut *self.postgres(&credentials).await?,
                    self.driver,
                    schema,
                    name,
                )
                .await?
            }
            SqlProtocol::Mysql => {
                mysql_columns(
                    &mut *self.mysql_in_database(&credentials, Some(schema)).await?,
                    self.driver,
                    schema,
                    name,
                )
                .await?
            }
            SqlProtocol::Native => {
                return native_sql::columns(self, &credentials, schema, name).await;
            }
            SqlProtocol::Oracle => {
                return oracle::columns(
                    &mut oracle::Connection::open(self, &credentials).await?,
                    schema,
                    name,
                )
                .await;
            }
            SqlProtocol::Http => {
                return http_sql::Session::new(self, true)?
                    .columns(&credentials, schema, name)
                    .await;
            }
        };
        Ok(columns
            .into_iter()
            .map(|(name, declared_type)| ObjectColumn {
                name,
                declared_type,
            })
            .collect())
    }

    pub async fn browse(
        &self,
        credentials: NetworkCredentials,
        schema: &str,
        name: &str,
        offset: u32,
        read_only: bool,
    ) -> Result<TableData> {
        self.browse_with_time_range(credentials, schema, name, offset, read_only, None)
            .await
    }

    pub async fn browse_with_time_range(
        &self,
        credentials: NetworkCredentials,
        schema: &str,
        name: &str,
        offset: u32,
        read_only: bool,
        time_range: Option<&crate::TimeRange>,
    ) -> Result<TableData> {
        if time_range.is_some()
            && !matches!(
                self.driver,
                Driver::Influxdb
                    | Driver::Iotdb
                    | Driver::Tdengine
                    | Driver::Greptimedb
                    | Driver::Questdb
                    | Driver::Kwdb
            )
        {
            return Err(Error::Invalid("此适配器不支持按时间范围预览".into()));
        }
        let mut supports_time_range = false;
        let mut table_revision = None;
        let (columns, rows, has_more, reason, write_mode) = match self.driver.protocol() {
            SqlProtocol::Postgres => {
                let mut db = self.postgres(&credentials).await?;
                if self.driver == Driver::Questdb {
                    let (columns, query, supports_time_range) =
                        quest_browse_sql(&mut db, schema, name, offset, time_range).await?;
                    let (rows, has_more) = browse_rows(
                        sqlx::raw_sql(AssertSqlSafe(query)).fetch_many(&mut *db),
                        |row, index| postgres_value(self.driver, row, index),
                    )
                    .await?;
                    return Ok(TableData {
                        columns,
                        rows,
                        has_more,
                        write_mode: None,
                        table_revision: None,
                        grid_access: None,
                        supports_time_range,
                        editable: false,
                        read_only_reason: Some("此适配器的网格提交尚未启用"),
                    });
                }
                let kwdb_engine = if self.driver == Driver::Kwdb {
                    sqlx::query_scalar::<_, String>(
                        "SELECT engine_type FROM [SHOW DATABASES] WHERE database_name = current_database()",
                    )
                    .fetch_optional(&mut *db)
                    .await
                    .map_err(database_error)?
                } else {
                    None
                };
                let time_series = kwdb_engine.as_deref() == Some("TIME SERIES");
                let relational =
                    self.driver != Driver::Kwdb || kwdb_engine.as_deref() == Some("RELATIONAL");
                let (columns, reason) = if relational && self.driver.supports_grid() {
                    crate::postgres_grid::metadata(&mut db, schema, name, read_only, self.driver)
                        .await?
                } else {
                    (
                        preview_columns(
                            postgres_columns(&mut db, self.driver, schema, name).await?,
                        ),
                        Some(if time_series {
                            "KWDB 时序表仅支持预览，请使用 SQL 编辑器写入"
                        } else {
                            "此对象的网格提交尚未启用"
                        }),
                    )
                };
                supports_time_range = time_series;
                let filter = match time_range {
                    Some(range) if time_series => {
                        kwdb_time_filter(&mut db, schema, name, range).await?
                    }
                    Some(_) => return Err(Error::Invalid("所选 KWDB 对象不在时序库中".into())),
                    None => String::new(),
                };
                let query = browse_sql(
                    self.driver,
                    schema,
                    name,
                    offset,
                    &columns,
                    if time_series {
                        BrowseOrder::Projection
                    } else {
                        BrowseOrder::Primary
                    },
                    &filter,
                )?;
                let read_transaction = match self.driver {
                    Driver::Kwdb => "BEGIN READ ONLY; SET bytea_output = 'hex'",
                    _ => "BEGIN READ ONLY; SET LOCAL bytea_output = 'hex'",
                };
                sqlx::raw_sql(AssertSqlSafe(read_transaction))
                    .execute(&mut *db)
                    .await
                    .map_err(database_error)?;
                let (rows, has_more) = browse_rows(
                    sqlx::raw_sql(AssertSqlSafe(query)).fetch_many(&mut *db),
                    |row, index| postgres_value(self.driver, row, index),
                )
                .await?;
                (
                    columns,
                    rows,
                    has_more,
                    reason,
                    reason.is_none().then_some(GridWriteMode::Atomic),
                )
            }
            SqlProtocol::Mysql => {
                let mut db = self.mysql_in_database(&credentials, Some(schema)).await?;
                if self.driver == Driver::Greptimedb {
                    let (columns, query, supports_time_range) =
                        greptime_browse_sql(&mut db, schema, name, offset, time_range).await?;
                    let (rows, more) = browse_rows(
                        sqlx::raw_sql(AssertSqlSafe(query)).fetch_many(&mut *db),
                        mysql_value,
                    )
                    .await?;
                    return Ok(TableData {
                        columns,
                        rows,
                        has_more: more,
                        write_mode: None,
                        table_revision: None,
                        grid_access: None,
                        supports_time_range,
                        editable: false,
                        read_only_reason: Some("此适配器的网格提交尚未启用"),
                    });
                }
                if matches!(self.driver, Driver::Diros | Driver::Starrocks) {
                    if schema != self.database {
                        return Err(Error::Invalid("请选择此连接的数据库对象".into()));
                    }
                    return crate::mysql_analytic_grid::browse(
                        &mut db,
                        self.driver,
                        schema,
                        name,
                        offset,
                        read_only,
                    )
                    .await;
                }
                if self.driver == Driver::Oceanbase && !read_only {
                    table_revision =
                        crate::mysql_grid::oceanbase_revision(&mut db, schema, name).await?;
                }
                let (mut columns, mut reason, mut write_mode) = if self.driver.supports_grid() {
                    crate::mysql_grid::metadata(&mut db, self.driver, schema, name, read_only)
                        .await?
                } else {
                    let mut columns = mysql_columns(&mut db, self.driver, schema, name).await?;
                    let reason = if self.driver == Driver::Sphinx {
                        // DESCRIBE 还会列出只用于全文匹配的字段，SELECT 只能读回属性。
                        columns.retain(|(_, kind)| !kind.eq_ignore_ascii_case("field"));
                        "索引预览仅显示文档 ID 和属性，全文字段可用 MATCH 搜索"
                    } else {
                        "此适配器的网格提交尚未启用"
                    };
                    (preview_columns(columns), Some(reason), None)
                };
                let query = browse_sql(
                    self.driver,
                    schema,
                    name,
                    offset,
                    &columns,
                    BrowseOrder::Primary,
                    "",
                )?;
                if self.driver.supports_grid()
                    && self.driver != Driver::Yashandb
                    && (self.driver != Driver::Tidb || read_only)
                {
                    // TiDB 的 INFORMATION_SCHEMA 查询需要在历史事务开始前执行。
                    sqlx::raw_sql(self.driver.mysql_read_transaction())
                        .execute(&mut *db)
                        .await
                        .map_err(database_error)?;
                }
                let (rows, has_more) = browse_rows(
                    sqlx::raw_sql(AssertSqlSafe(query)).fetch_many(&mut *db),
                    mysql_value,
                )
                .await?;
                if self.driver == Driver::Oceanbase && reason.is_none() {
                    if let Some(expected) = &table_revision {
                        crate::mysql_grid::check_oceanbase_revision(
                            &mut db, schema, name, expected,
                        )
                        .await?;
                    } else {
                        reason = Some("无法核对 OceanBase 表结构版本，仅支持预览");
                        write_mode = None;
                        for column in &mut columns {
                            column.writable = false;
                        }
                    }
                }
                (columns, rows, has_more, reason, write_mode)
            }
            SqlProtocol::Native => {
                return native_sql::browse(self, &credentials, schema, name, offset, read_only)
                    .await;
            }
            SqlProtocol::Oracle => {
                return crate::oracle_grid::browse(
                    self,
                    &credentials,
                    schema,
                    name,
                    offset,
                    read_only,
                )
                .await;
            }
            SqlProtocol::Http => {
                if self.driver == Driver::Clickhouse {
                    return http_sql::Session::new(self, read_only)?
                        .clickhouse_browse(&credentials, schema, name, offset)
                        .await;
                }
                supports_time_range = matches!(
                    self.driver,
                    Driver::Influxdb | Driver::Iotdb | Driver::Tdengine
                );
                let client = http_sql::Session::new(self, true)?;
                let (columns, rows, has_more) = client
                    .browse(&credentials, schema, name, offset, time_range)
                    .await?;
                (
                    preview_columns(columns),
                    rows,
                    has_more,
                    Some(if matches!(self.driver, Driver::Presto | Driver::Trino) {
                        "连接器未提供可验证的行键，按可排序标量列预览，同值行顺序可能变化"
                    } else {
                        "此适配器的网格提交尚未启用"
                    }),
                    None,
                )
            }
        };
        Ok(TableData {
            columns,
            rows,
            editable: reason.is_none(),
            read_only_reason: reason,
            has_more,
            write_mode,
            table_revision: table_revision.filter(|_| reason.is_none()),
            grid_access: None,
            supports_time_range,
        })
    }

    pub async fn execute(
        &self,
        credentials: NetworkCredentials,
        sql: &str,
        read_only: bool,
        stop: Arc<AtomicBool>,
    ) -> Result<QueryOutput> {
        let mut session =
            match NetworkSession::open(self.clone(), credentials, read_only, Arc::clone(&stop))
                .await
            {
                Ok(Some(session)) => session,
                Ok(None) => {
                    return Ok(QueryOutput {
                        cancelled: true,
                        ..QueryOutput::default()
                    });
                }
                Err(error) => {
                    return Ok(QueryOutput {
                        error: Some(error.to_string()),
                        ..QueryOutput::default()
                    });
                }
            };
        session.run(sql, stop, false, &mut |_, _, _| {}).await
    }
}

async fn postgres_columns(
    db: &mut PgConnection,
    driver: Driver,
    schema: &str,
    name: &str,
) -> Result<Vec<(String, String)>> {
    if driver == Driver::Questdb {
        return quest_columns(db, schema, name)
            .await?
            .into_iter()
            .map(|row| {
                Ok((
                    row.try_get("column").map_err(database_error)?,
                    row.try_get("type").map_err(database_error)?,
                ))
            })
            .collect();
    }
    if driver == Driver::Kwdb {
        let relation = format!("{}.{}", grid::identifier(schema), grid::identifier(name));
        return sqlx::raw_sql(AssertSqlSafe(format!(
            "SELECT column_name, data_type FROM [SHOW COLUMNS FROM {relation}] WHERE NOT is_hidden"
        )))
        .fetch_all(db)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| {
            Ok((
                row.try_get("column_name").map_err(database_error)?,
                row.try_get("data_type").map_err(database_error)?,
            ))
        })
        .collect();
    }
    sqlx::query_as(
        "SELECT column_name::text, data_type::text FROM information_schema.columns
                    WHERE table_schema = $1 AND table_name = $2 ORDER BY ordinal_position",
    )
    .bind(schema)
    .bind(name)
    .fetch_all(db)
    .await
    .map_err(database_error)
}

async fn quest_objects(db: &mut PgConnection) -> Result<Vec<SchemaObject>> {
    sqlx::raw_sql("SHOW TABLES")
        .fetch_all(db)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| {
            Ok(SchemaObject {
                schema: Some("public".into()),
                name: row.try_get("table_name").map_err(database_error)?,
                kind: "table".into(),
            })
        })
        .collect()
}

async fn quest_columns(db: &mut PgConnection, schema: &str, table: &str) -> Result<Vec<PgRow>> {
    if schema != "public" {
        return Err(Error::Invalid("请选择 QuestDB 的 public 命名空间".into()));
    }
    let relation = grid::identifier(table);
    sqlx::raw_sql(AssertSqlSafe(format!("SHOW COLUMNS FROM {relation}")))
        .fetch_all(db)
        .await
        .map_err(database_error)
}

pub(crate) async fn tidb_metadata_lock_enabled(db: &mut MySqlConnection) -> Result<bool> {
    let enabled: i64 =
        sqlx::query_scalar("SELECT CAST(@@GLOBAL.tidb_enable_metadata_lock AS SIGNED)")
            .fetch_one(db)
            .await
            .map_err(database_error)?;
    Ok(enabled == 1)
}

pub(crate) fn mysql_string_literal(value: &str) -> String {
    let quote = char::from(39);
    let escaped = value.replace('\\', "\\\\").replace(quote, "''");
    format!("{quote}{escaped}{quote}")
}

pub(crate) async fn mysql_show_tables(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
) -> Result<Vec<SchemaObject>> {
    let sql = if driver == Driver::Sphinx {
        "SHOW TABLES".into()
    } else {
        format!(
            "SHOW FULL TABLES FROM {}",
            crate::mysql_grid::identifier(schema)
        )
    };
    let rows = sqlx::raw_sql(AssertSqlSafe(sql))
        .fetch_all(db)
        .await
        .map_err(database_error)?;
    rows.into_iter()
        .map(|row| {
            let kind = if driver == Driver::Sphinx {
                "index"
            } else if row
                .try_get::<String, _>(1)
                .map_err(database_error)?
                .eq_ignore_ascii_case("VIEW")
            {
                "view"
            } else {
                "table"
            };
            Ok(SchemaObject {
                schema: Some(schema.into()),
                name: row.try_get(0).map_err(database_error)?,
                kind: kind.into(),
            })
        })
        .collect()
}

async fn mysql_show_indexes(
    db: &mut MySqlConnection,
    schema: &str,
    name: &str,
) -> Result<Vec<ObjectIndex>> {
    use crate::mysql_grid::identifier;
    let sql = format!(
        "SHOW INDEX FROM {} FROM {}",
        identifier(name),
        identifier(schema)
    );
    let rows = sqlx::raw_sql(AssertSqlSafe(sql))
        .fetch_all(db)
        .await
        .map_err(database_error)?;
    let mut indexes = std::collections::BTreeMap::new();
    for row in rows {
        let name: String = row.try_get(2).map_err(database_error)?;
        let non_unique: i64 = row.try_get(1).map_err(database_error)?;
        indexes.entry(name.clone()).or_insert_with(|| ObjectIndex {
            primary_key: name.eq_ignore_ascii_case("PRIMARY"),
            unique: non_unique == 0,
            name,
        });
    }
    Ok(indexes.into_values().collect())
}

pub(crate) async fn mysql_columns(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
    name: &str,
) -> Result<Vec<(String, String)>> {
    if matches!(driver, Driver::Sphinx | Driver::Yashandb) {
        use crate::mysql_grid::identifier;
        let sql = if driver == Driver::Sphinx {
            if schema != "default" {
                return Err(Error::Invalid("Sphinx 使用默认索引命名空间".into()));
            }
            format!("DESCRIBE {}", identifier(name))
        } else {
            format!(
                "SHOW COLUMNS FROM {} FROM {}",
                identifier(name),
                identifier(schema)
            )
        };
        let rows = sqlx::raw_sql(AssertSqlSafe(sql))
            .fetch_all(db)
            .await
            .map_err(database_error)?;
        return rows
            .into_iter()
            .map(|row| {
                Ok((
                    row.try_get(0).map_err(database_error)?,
                    row.try_get(1).map_err(database_error)?,
                ))
            })
            .collect();
    }
    if matches!(driver, Driver::Diros | Driver::Starrocks) {
        let schema = mysql_string_literal(schema);
        let name = mysql_string_literal(name);
        return sqlx::raw_sql(AssertSqlSafe(format!(
            "SELECT column_name, column_type FROM information_schema.columns\n             WHERE table_schema = {schema} AND table_name = {name} ORDER BY ordinal_position"
        )))
        .fetch_all(db)
        .await
        .map_err(database_error)?
        .into_iter()
        .map(|row| {
            Ok((
                row.try_get(0).map_err(database_error)?,
                row.try_get(1).map_err(database_error)?,
            ))
        })
        .collect();
    }
    let sql = match driver {
        // OceanBase 需要直接等值条件将目录查询限定到目标库表，再按字节核对名称。
        Driver::Oceanbase => {
            "SELECT column_name, column_type FROM information_schema.columns
             WHERE table_schema = ? AND table_name = ?
               AND BINARY table_schema = BINARY DATABASE()
               AND BINARY table_schema = BINARY ? AND BINARY table_name = BINARY ?
             ORDER BY ordinal_position"
        }
        Driver::Greptimedb => {
            "SELECT column_name, data_type FROM information_schema.columns
                    WHERE table_schema = ? AND table_name = ? ORDER BY ordinal_position"
        }
        _ => {
            "SELECT column_name, column_type FROM information_schema.columns
                    WHERE BINARY table_schema = BINARY DATABASE() AND BINARY table_schema = BINARY ?
                      AND BINARY table_name = BINARY ? ORDER BY ordinal_position"
        }
    };
    let mut query = sqlx::query_as(sql).bind(schema).bind(name);
    if driver == Driver::Oceanbase {
        query = query.bind(schema).bind(name);
    }
    query.fetch_all(db).await.map_err(database_error)
}

pub(crate) fn preview_columns(columns: Vec<(String, String)>) -> Vec<grid::TableColumn> {
    columns
        .into_iter()
        .map(|(name, declared_type)| grid::TableColumn {
            name,
            declared_type,
            primary_key: false,
            writable: false,
        })
        .collect()
}

pub struct NetworkSession {
    target: NetworkTarget,
    credentials: NetworkCredentials,
    marker: String,
    connection: Option<NetworkQuery>,
    read_only: bool,
    transaction: TransactionState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TransactionState {
    Idle,
    Active,
    Aborted,
}

impl NetworkSession {
    pub async fn open(
        target: NetworkTarget,
        credentials: NetworkCredentials,
        read_only: bool,
        stop: Arc<AtomicBool>,
    ) -> Result<Option<Self>> {
        Self::open_in_schema(target, credentials, read_only, stop, None).await
    }

    pub async fn open_in_schema(
        target: NetworkTarget,
        credentials: NetworkCredentials,
        read_only: bool,
        stop: Arc<AtomicBool>,
        schema: Option<&str>,
    ) -> Result<Option<Self>> {
        if schema.is_some() && !target.driver.supports_query_schema() && !target.mysql_server() {
            return Err(Error::Invalid(
                "此连接使用已保存的数据库作为查询目标".into(),
            ));
        }
        let marker = format!("dbspoke-{}", uuid::Uuid::new_v4());
        let connection = async {
            match target.driver.protocol() {
                SqlProtocol::Postgres => {
                    let mut db = target.postgres(&credentials).await?;
                    if let Some(schema) = schema.filter(|_| target.driver != Driver::Questdb) {
                        let configured: Option<String> = sqlx::query_scalar(
                            "SELECT pg_catalog.set_config('search_path', pg_catalog.quote_ident(nspname), false)
                             FROM pg_catalog.pg_namespace WHERE nspname = $1
                               AND pg_catalog.has_schema_privilege(oid, 'USAGE')",
                        )
                        .bind(schema)
                        .fetch_optional(&mut *db)
                        .await
                        .map_err(database_error)?;
                        if configured.is_none() {
                            return Err(Error::Invalid(
                                "所选 Schema 已不存在或没有使用权限".into(),
                            ));
                        }
                    }
                    let marked = matches!(target.driver, Driver::Postgres | Driver::Timescaledb)
                        && sqlx::query("SELECT set_config('application_name', $1, false)")
                            .bind(&marker)
                            .execute(&mut *db)
                            .await
                            .is_ok();
                    if read_only && target.driver != Driver::Questdb {
                        sqlx::raw_sql("BEGIN READ ONLY")
                            .execute(&mut *db)
                            .await
                            .map_err(database_error)?;
                    }
                    let pid = if marked {
                        Some(
                            sqlx::query_scalar("SELECT pg_backend_pid()")
                                .fetch_one(&mut *db)
                                .await
                                .map_err(database_error)?,
                        )
                    } else {
                        None
                    };
                    Ok::<_, Error>(NetworkQuery::Postgres(db, pid))
                }
                SqlProtocol::Mysql => {
                    let mut db = target.mysql_in_database(&credentials, schema).await?;
                    if read_only
                        && !matches!(
                            target.driver,
                            Driver::Sphinx | Driver::Diros | Driver::Starrocks
                        )
                    {
                        sqlx::raw_sql(target.driver.mysql_read_transaction())
                            .execute(&mut *db)
                            .await
                            .map_err(database_error)?;
                    }
                    if !matches!(target.driver, Driver::Mysql | Driver::Mariadb) {
                        return Ok(NetworkQuery::Mysql(db, None));
                    }
                    let id: u64 = sqlx::query_scalar("SELECT CAST(CONNECTION_ID() AS UNSIGNED)")
                        .fetch_one(&mut *db)
                        .await
                        .map_err(database_error)?;
                    let lock: sqlx::Result<Option<i64>> =
                        sqlx::query_scalar("SELECT GET_LOCK(?, 0)")
                            .bind(&marker)
                            .fetch_one(&mut *db)
                            .await;
                    Ok(NetworkQuery::Mysql(
                        db,
                        matches!(lock, Ok(Some(1))).then_some(id),
                    ))
                }
                SqlProtocol::Native => {
                    let mut db =
                        native_sql::Session::open(&target, &credentials, read_only).await?;
                    if let Some(schema) = schema {
                        db.set_gauss_schema(schema).await?;
                    }
                    Ok(NetworkQuery::Native(db))
                }
                SqlProtocol::Oracle => {
                    let mut db = oracle::Connection::open(&target, &credentials).await?;
                    if read_only {
                        db.query("SET TRANSACTION READ ONLY", &[], 0, 0).await?;
                    }
                    Ok(NetworkQuery::Oracle(Box::new(db)))
                }
                SqlProtocol::Http => {
                    let mut db = http_sql::Session::new(&target, read_only)?;
                    db.set_schema(schema);
                    Ok(NetworkQuery::Http(Box::new(db)))
                }
            }
        };
        let connection = tokio::select! {
            biased;
            () = wait_to_stop(stop) => return Ok(None),
            result = connection => result?,
        };
        Ok(Some(Self {
            target,
            credentials,
            marker,
            connection: Some(connection),
            read_only,
            transaction: TransactionState::Idle,
        }))
    }

    pub fn in_transaction(&self) -> bool {
        self.transaction != TransactionState::Idle
    }

    pub fn transaction_aborted(&self) -> bool {
        self.transaction == TransactionState::Aborted
    }

    pub async fn close(self) -> Result<()> {
        let Some(connection) = self.connection else {
            return Ok(());
        };
        let rollback = async {
            match connection {
                NetworkQuery::Postgres(mut db, _) => sqlx::raw_sql("ROLLBACK")
                    .execute(&mut *db)
                    .await
                    .map(|_| ())
                    .map_err(database_error),
                NetworkQuery::Mysql(mut db, _) => {
                    let sql = if matches!(self.target.driver, Driver::Oceanbase | Driver::Yashandb)
                    {
                        "ROLLBACK"
                    } else {
                        "ROLLBACK AND NO CHAIN NO RELEASE"
                    };
                    sqlx::raw_sql(sql)
                        .execute(&mut *db)
                        .await
                        .map(|_| ())
                        .map_err(database_error)
                }
                NetworkQuery::Oracle(mut db) => db.query("ROLLBACK", &[], 0, 0).await.map(|_| ()),
                NetworkQuery::Native(mut db) => db.rollback().await,
                NetworkQuery::Http(_) => Ok(()),
            }
        };
        tokio::time::timeout(CANCEL_TIMEOUT, rollback)
            .await
            .map_err(|_| Error::ConnectionLost)?
    }

    pub async fn execute(&mut self, sql: &str, stop: Arc<AtomicBool>) -> Result<QueryOutput> {
        self.execute_with_batches(sql, stop, &mut |_, _, _| {})
            .await
    }

    pub async fn execute_with_batches(
        &mut self,
        sql: &str,
        stop: Arc<AtomicBool>,
        batch: &mut RowBatch<'_>,
    ) -> Result<QueryOutput> {
        self.run(sql, stop, true, batch).await
    }

    async fn run(
        &mut self,
        sql: &str,
        stop: Arc<AtomicBool>,
        track_transaction: bool,
        batch: &mut RowBatch<'_>,
    ) -> Result<QueryOutput> {
        let start = Instant::now();
        let mut output = QueryOutput::default();
        if stop.load(Ordering::Relaxed) {
            output.cancelled = true;
            return Ok(output);
        }
        let normalized;
        let sql = if self.target.driver.uses_mysql() {
            normalized = crate::mysql_script::server_sql(sql)?;
            normalized.as_deref().unwrap_or(sql)
        } else {
            sql
        };
        let checked;
        let sql = if self.read_only
            && matches!(
                self.target.driver.protocol(),
                SqlProtocol::Mysql | SqlProtocol::Postgres
            ) {
            checked = readonly_sql(self.target.driver, sql)?;
            checked.as_str()
        } else {
            sql
        };
        let raw = sqlx::raw_sql(AssertSqlSafe(sql.to_owned()));
        let connection = self.connection.as_mut().ok_or(Error::ConnectionLost)?;
        let execution = match connection {
            NetworkQuery::Postgres(db, pid) => {
                run_with_cancel(
                    collect(
                        raw.fetch_many(&mut **db),
                        &mut output,
                        StatementMode::Postgres,
                        batch,
                        |result| (result.rows_affected(), column_names(result.columns())),
                        |row, index| postgres_value(self.target.driver, row, index),
                    ),
                    async {
                        let Some(pid) = *pid else { return Ok(false) };
                        let mut control = self.target.postgres(&self.credentials).await?;
                        let accepted: Option<bool> = sqlx::query_scalar(
                            "SELECT pg_cancel_backend(pid) FROM pg_catalog.pg_stat_activity
                             WHERE pid = $1 AND application_name = $2",
                        )
                        .bind(pid)
                        .bind(&self.marker)
                        .fetch_optional(&mut *control)
                        .await
                        .map_err(database_error)?;
                        Ok(accepted == Some(true))
                    },
                    Arc::clone(&stop),
                )
                .await
            }
            NetworkQuery::Native(db) => {
                db.run(
                    self.target.driver,
                    self.read_only,
                    sql,
                    &mut output,
                    batch,
                    Arc::clone(&stop),
                )
                .await
            }
            NetworkQuery::Oracle(db) => {
                oracle::run_script(
                    db,
                    sql,
                    self.read_only,
                    &mut output,
                    batch,
                    Arc::clone(&stop),
                )
                .await
            }
            NetworkQuery::Http(db) => {
                db.execute(
                    &self.credentials,
                    sql,
                    Arc::clone(&stop),
                    &mut output,
                    batch,
                )
                .await
            }
            NetworkQuery::Mysql(db, id) => {
                run_with_cancel(
                    collect(
                        raw.fetch_many(&mut **db),
                        &mut output,
                        StatementMode::mysql(sql),
                        batch,
                        |result| (result.rows_affected(), column_names(result.columns())),
                        mysql_value,
                    ),
                    async {
                        let Some(id) = *id else { return Ok(false) };
                        let mut control = self.target.mysql(&self.credentials).await?;
                        let owner: Option<u64> =
                            sqlx::query_scalar("SELECT CAST(IS_USED_LOCK(?) AS UNSIGNED)")
                                .bind(&self.marker)
                                .fetch_one(&mut *control)
                                .await
                                .map_err(database_error)?;
                        if owner != Some(id) {
                            return Ok(false);
                        }
                        sqlx::raw_sql(AssertSqlSafe(format!("KILL QUERY {id}")))
                            .execute(&mut *control)
                            .await
                            .map_err(database_error)?;
                        Ok(true)
                    },
                    Arc::clone(&stop),
                )
                .await
            }
        };
        let lost = matches!(
            execution,
            Err(Error::ConnectionLost | Error::CancelUnconfirmed)
        );
        let uncertain = matches!(
            execution,
            Err(Error::StatementCompletionUnknown | Error::InfluxPartialWrite)
        );
        match execution {
            Ok(cancelled) => output.cancelled = cancelled,
            Err(error) => output.error = Some(error.to_string()),
        }
        output.outcome_unknown = (lost || uncertain) && !self.read_only;
        if track_transaction
            && !self.read_only
            && !lost
            && self.target.driver.adapter().tab_transactions
        {
            match tokio::time::timeout(
                CANCEL_TIMEOUT,
                connection.transaction_state(self.target.driver),
            )
            .await
            {
                Ok(Ok(state)) => self.transaction = state,
                _ => {
                    self.transaction = TransactionState::Idle;
                    self.connection = None;
                    output
                        .error
                        .get_or_insert_with(|| "无法确认事务状态，已释放查询会话".into());
                }
            }
        } else {
            self.transaction = TransactionState::Idle;
            if lost {
                self.connection = None;
            }
        }
        output.elapsed_ms = start.elapsed().as_millis() as u64;
        Ok(output)
    }
}

pub(crate) struct DatabaseConnection<C> {
    connection: C,
    _forward: Option<Forward>,
}

impl<C> Deref for DatabaseConnection<C> {
    type Target = C;

    fn deref(&self) -> &C {
        &self.connection
    }
}

impl<C> DerefMut for DatabaseConnection<C> {
    fn deref_mut(&mut self) -> &mut C {
        &mut self.connection
    }
}

enum NetworkQuery {
    Postgres(DatabaseConnection<PgConnection>, Option<i32>),
    Mysql(DatabaseConnection<MySqlConnection>, Option<u64>),
    Oracle(Box<oracle::Connection>),
    Native(native_sql::Session),
    Http(Box<http_sql::Session>),
}

impl NetworkQuery {
    async fn transaction_state(&mut self, driver: Driver) -> sqlx::Result<TransactionState> {
        // SQLx 的公开事务深度只覆盖由 SQLx 自身开始的事务。
        // 每次使用独立名称，避免覆盖用户在脚本中设置的保存点。
        let name = format!("dbspoke_{}", uuid::Uuid::new_v4().simple());
        let save = AssertSqlSafe(format!("SAVEPOINT {name}"));
        let release = AssertSqlSafe(format!("RELEASE SAVEPOINT {name}"));
        match self {
            Self::Postgres(db, _) if driver == Driver::Cockroachdb => {
                // 扩展协议会让 SHOW 读取命令自身的隐式事务。
                let row = sqlx::raw_sql("SHOW TRANSACTION STATUS")
                    .fetch_one(&mut **db)
                    .await?;
                let state: &str = row.try_get(0)?;
                match state {
                    "NoTxn" => Ok(TransactionState::Idle),
                    "Open" | "CommitWait" => Ok(TransactionState::Active),
                    "Aborted" | "RestartWait" => Ok(TransactionState::Aborted),
                    _ => Err(sqlx::Error::Protocol("unknown transaction state".into())),
                }
            }
            Self::Postgres(db, _) => match sqlx::raw_sql(save).execute(&mut **db).await {
                Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("25P01") => {
                    Ok(TransactionState::Idle)
                }
                Err(sqlx::Error::Database(error)) if error.code().as_deref() == Some("25P02") => {
                    Ok(TransactionState::Aborted)
                }
                Err(error) => Err(error),
                Ok(_) => {
                    sqlx::raw_sql(release).execute(&mut **db).await?;
                    Ok(TransactionState::Active)
                }
            },
            Self::Mysql(db, _) => {
                sqlx::raw_sql(save).execute(&mut **db).await?;
                match sqlx::raw_sql(release).execute(&mut **db).await {
                    // MySQL 在自动提交且事务外接受 SAVEPOINT，但不会创建保存点。
                    Err(sqlx::Error::Database(error))
                        if error.try_downcast_ref::<MySqlDatabaseError>().is_some_and(
                            |error| {
                                error.number() == 1305
                                    || (driver == Driver::Yashandb && error.number() == 2022)
                            },
                        ) =>
                    {
                        Ok(TransactionState::Idle)
                    }
                    Err(error) => Err(error),
                    Ok(_) => Ok(TransactionState::Active),
                }
            }
            Self::Oracle(db) => Ok(if db.transaction {
                TransactionState::Active
            } else {
                TransactionState::Idle
            }),
            Self::Http(_) => Ok(TransactionState::Idle),
            Self::Native(db) => match db.transaction_state().await {
                Ok(0) => Ok(TransactionState::Idle),
                Ok(1) => Ok(TransactionState::Active),
                Ok(-1) => Ok(TransactionState::Aborted),
                _ => Err(sqlx::Error::Protocol("unknown transaction state".into())),
            },
        }
    }
}

async fn run_with_cancel(
    execution: impl Future<Output = Result<()>>,
    cancel: impl Future<Output = Result<bool>>,
    stop: Arc<AtomicBool>,
) -> Result<bool> {
    tokio::pin!(execution);
    tokio::select! {
        biased;
        result = &mut execution => return result.map(|()| false),
        () = wait_to_stop(stop) => {}
    }
    match tokio::time::timeout(CANCEL_TIMEOUT, async {
        if matches!(cancel.await, Ok(true)) {
            execution.await
        } else {
            tokio::select! {
                biased;
                result = &mut execution => result,
                () = std::future::ready(()) => Err(Error::CancelUnconfirmed),
            }
        }
    })
    .await
    {
        Ok(Ok(())) => Ok(false),
        Ok(Err(Error::QueryInterrupted)) => Ok(true),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(Error::CancelUnconfirmed),
    }
}

async fn kwdb_time_filter(
    db: &mut PgConnection,
    schema: &str,
    name: &str,
    range: &crate::TimeRange,
) -> Result<String> {
    use chrono::{DateTime, SecondsFormat, Utc};

    let (start, stop) = crate::time_range::parse_bounds(&range.start, &range.stop)?;
    let relation = format!("{}.{}", grid::identifier(schema), grid::identifier(name));
    let query = format!(
        "SELECT column_name, data_type FROM [SHOW COLUMNS FROM {relation}]
         WHERE 'primary' = ANY(indices) AND NOT is_tag AND NOT is_hidden"
    );
    let row = sqlx::raw_sql(AssertSqlSafe(query))
        .fetch_optional(db)
        .await
        .map_err(database_error)?
        .ok_or_else(|| Error::Invalid("所选 KWDB 对象没有可见的主时间列".into()))?;
    let column = grid::identifier(row.try_get("column_name").map_err(database_error)?);
    let kind: &str = row.try_get("data_type").map_err(database_error)?;
    let (precision, units, fraction) = match kind {
        "TIMESTAMPTZ(3)" => ("ms", 1_000, SecondsFormat::Millis),
        "TIMESTAMPTZ(6)" => ("us", 1_000_000, SecondsFormat::Micros),
        "TIMESTAMPTZ(9)" => ("ns", 1_000_000_000, SecondsFormat::Nanos),
        _ => return Err(Error::Invalid("无法识别 KWDB 主时间列精度".into())),
    };
    let (start, stop) = crate::time_range::integer_bounds(start, stop, precision)?;
    if start == stop {
        return Ok(" WHERE false".into());
    }
    let timestamp = |value: i64| {
        let nanos = value.rem_euclid(units) * (1_000_000_000 / units);
        DateTime::<Utc>::from_timestamp(value.div_euclid(units), nanos as u32)
            .map(|time| time.to_rfc3339_opts(fraction, true))
            .ok_or_else(|| Error::Invalid("起止时间超出 KWDB 时间戳范围".into()))
    };
    // KWDB 3.1 的时序引擎用 BETWEEN 保留纳秒边界。终点转换为最后一个包含的时刻。
    let start = timestamp(start)?;
    let stop = timestamp(stop - 1)?;
    Ok(format!(" WHERE {column} BETWEEN '{start}' AND '{stop}'"))
}

async fn quest_browse_sql(
    db: &mut PgConnection,
    schema: &str,
    name: &str,
    offset: u32,
    range: Option<&crate::TimeRange>,
) -> Result<(Vec<grid::TableColumn>, String, bool)> {
    let bounds = range
        .map(|range| crate::time_range::parse_bounds(&range.start, &range.stop))
        .transpose()?;
    let mut fields = Vec::new();
    let mut timestamp = None;
    for row in quest_columns(db, schema, name).await? {
        let field: String = row.try_get("column").map_err(database_error)?;
        let kind: String = row.try_get("type").map_err(database_error)?;
        if row.try_get("designated").map_err(database_error)? {
            timestamp = Some((grid::identifier(&field), kind.clone()));
        }
        fields.push((field, kind));
    }
    if fields.is_empty() {
        return Err(Error::Invalid("对象不存在或没有可见字段".into()));
    }
    let projection = fields
        .iter()
        .map(|(field, _)| grid::identifier(field))
        .collect::<Vec<_>>()
        .join(", ");
    let mut query = format!("SELECT {projection} FROM {}", grid::identifier(name));
    let supports_time_range = timestamp.is_some();
    if let Some((field, kind)) = timestamp {
        if let Some((start, stop)) = bounds {
            let (precision, sql_type) = match kind.as_str() {
                "TIMESTAMP" => ("us", "TIMESTAMP"),
                "TIMESTAMP_NS" => ("ns", "TIMESTAMP_NS"),
                _ => return Err(Error::Invalid("无法识别 QuestDB 时间列精度".into())),
            };
            let (start, stop) = crate::time_range::integer_bounds(start, stop, precision)?;
            query.push_str(&format!(
                " WHERE {field} >= CAST({start} AS {sql_type}) AND {field} < CAST({stop} AS {sql_type})"
            ));
        }
        query.push_str(&format!(" ORDER BY {field} DESC"));
    } else if bounds.is_some() {
        return Err(Error::Invalid("所选 QuestDB 对象没有指定时间列".into()));
    }
    let end = u64::from(offset) + grid::PAGE_SIZE as u64 + 1;
    query.push_str(&format!(" LIMIT {offset},{end}"));
    Ok((preview_columns(fields), query, supports_time_range))
}

async fn greptime_browse_sql(
    db: &mut MySqlConnection,
    schema: &str,
    name: &str,
    offset: u32,
    range: Option<&crate::TimeRange>,
) -> Result<(Vec<grid::TableColumn>, String, bool)> {
    use crate::{mysql_grid::identifier, time_range};

    let bounds = range
        .map(|range| time_range::parse_bounds(&range.start, &range.stop))
        .transpose()?;
    let fields: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT column_name, data_type, semantic_type FROM information_schema.columns
         WHERE table_schema = ? AND table_name = ? ORDER BY ordinal_position",
    )
    .bind(schema)
    .bind(name)
    .fetch_all(db)
    .await
    .map_err(database_error)?;
    let time_index = fields.iter().find(|(_, _, role)| role == "TIMESTAMP");
    let columns = preview_columns(
        fields
            .iter()
            .map(|(name, kind, _)| (name.clone(), kind.clone()))
            .collect(),
    );
    let Some((column, kind, _)) = time_index else {
        if bounds.is_some() {
            return Err(Error::Invalid("所选 GreptimeDB 对象没有时间索引".into()));
        }
        let sql = browse_sql(
            Driver::Greptimedb,
            schema,
            name,
            offset,
            &columns,
            BrowseOrder::Primary,
            "",
        )?;
        return Ok((columns, sql, false));
    };
    let time = identifier(column);
    let filter = if let Some((start, stop)) = bounds {
        let (precision, arrow_unit) = match kind.as_str() {
            "timestamp(3)" => ("ms", "Millisecond"),
            "timestamp(6)" => ("us", "Microsecond"),
            "timestamp(9)" => ("ns", "Nanosecond"),
            "timestamp(0)" => ("s", "Second"),
            _ => return Err(Error::Invalid("无法识别 GreptimeDB 时间索引精度".into())),
        };
        let (start, stop) = time_range::integer_bounds(start, stop, precision)?;
        let arrow = format!("Timestamp({arrow_unit}, None)");
        format!(
            " WHERE {time} >= arrow_cast({start}, '{arrow}') AND {time} < arrow_cast({stop}, '{arrow}')"
        )
    } else {
        String::new()
    };
    let mut order = format!("{time} DESC");
    for (name, _, role) in &fields {
        if role == "TAG" {
            order.push_str(", ");
            order.push_str(&identifier(name));
        }
    }
    let schema = identifier(schema);
    let table = identifier(name);
    let projection = fields
        .iter()
        .map(|(name, _, _)| identifier(name))
        .collect::<Vec<_>>()
        .join(", ");
    let size = grid::PAGE_SIZE + 1;
    let sql = format!(
        "SELECT {projection} FROM {schema}.{table}{filter} ORDER BY {order} LIMIT {size} OFFSET {offset}"
    );
    Ok((columns, sql, true))
}

pub(crate) enum BrowseOrder {
    Primary,
    Projection,
    Analytic(Vec<String>),
}

pub(crate) fn browse_sql(
    driver: Driver,
    schema: &str,
    name: &str,
    offset: u32,
    columns: &[grid::TableColumn],
    order: BrowseOrder,
    filter: &str,
) -> Result<String> {
    if columns.is_empty() {
        return Err(Error::Invalid("对象不存在或没有可见字段".into()));
    }
    let quote = |value: &str| match driver.protocol() {
        SqlProtocol::Postgres | SqlProtocol::Oracle | SqlProtocol::Http | SqlProtocol::Native => {
            grid::identifier(value)
        }
        SqlProtocol::Mysql => crate::mysql_grid::identifier(value),
    };
    let fields = columns
        .iter()
        .map(|column| quote(&column.name))
        .collect::<Vec<_>>();
    if driver == Driver::Sphinx {
        let size = grid::PAGE_SIZE + 1;
        let matches = u64::from(offset) + size as u64;
        return Ok(format!(
            "SELECT {} FROM {} ORDER BY id ASC LIMIT {offset},{size} OPTION max_matches={matches}",
            fields.join(", "),
            quote(name)
        ));
    }
    let keys = match order {
        BrowseOrder::Primary => columns
            .iter()
            .filter(|column| column.primary_key)
            .map(|column| quote(&column.name))
            .collect::<Vec<_>>(),
        BrowseOrder::Projection => fields.clone(),
        BrowseOrder::Analytic(keys) => keys.iter().map(|name| quote(name)).collect(),
    };
    let order = if keys.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", keys.join(", "))
    };
    let relation = format!("{}.{}", quote(schema), quote(name));
    Ok(format!(
        "SELECT {} FROM {relation}{filter}{order} LIMIT {} OFFSET {offset}",
        fields.join(", "),
        grid::PAGE_SIZE + 1
    ))
}

pub(crate) async fn browse_rows<R: Row, Q>(
    mut stream: BoxStream<'_, sqlx::Result<Either<Q, R>>>,
    value: impl Fn(&R, usize) -> Result<Cell>,
) -> Result<(Vec<Vec<Cell>>, bool)> {
    let mut rows = Vec::new();
    let mut remaining = grid::PAGE_BYTES;
    while let Some(item) = stream.try_next().await.map_err(database_error)? {
        let Either::Right(row) = item else { continue };
        if rows.len() == grid::PAGE_SIZE {
            return Ok((rows, true));
        }
        let mut cells = Vec::with_capacity(row.len());
        for index in 0..row.len() {
            let cell = value(&row, index)?;
            let bytes = cell.display().len().saturating_mul(6).saturating_add(32);
            if bytes > remaining {
                if rows.is_empty() {
                    return Err(Error::Invalid("单行超过预览大小上限".into()));
                }
                return Ok((rows, true));
            }
            remaining -= bytes;
            cells.push(cell);
        }
        rows.push(cells);
    }
    Ok((rows, false))
}

// 只竞争 TCP 建连。先按系统顺序尝试首选地址族，选中后仅在这一条连接上握手。
async fn connect_addresses(
    mut addresses: impl Iterator<Item = SocketAddr>,
) -> std::io::Result<TcpStream> {
    let first = addresses
        .next()
        .ok_or_else(|| std::io::Error::other("主机名未解析到地址"))?;
    let mut preferred = vec![first];
    let mut alternate = Vec::new();
    for address in addresses {
        if address.is_ipv4() == first.is_ipv4() {
            preferred.push(address);
        } else {
            alternate.push(address);
        }
    }
    let primary = TcpStream::connect(preferred.as_slice());
    tokio::pin!(primary);
    if alternate.is_empty() {
        return primary.await;
    }
    match tokio::time::timeout(Duration::from_millis(250), &mut primary).await {
        Ok(Ok(socket)) => return Ok(socket),
        Ok(Err(_)) => return TcpStream::connect(alternate.as_slice()).await,
        Err(_) => {}
    }
    let fallback = TcpStream::connect(alternate.as_slice());
    tokio::pin!(fallback);
    tokio::select! {
        biased;
        result = &mut primary => match result {
            Ok(socket) => Ok(socket),
            Err(_) => fallback.await,
        },
        result = &mut fallback => match result {
            Ok(socket) => Ok(socket),
            Err(_) => primary.await,
        },
    }
}

async fn connect<C>(handshake: impl Future<Output = sqlx::Result<C>>) -> Result<C> {
    tokio::time::timeout(CONNECT_TIMEOUT, handshake)
        .await
        .map_err(|_| Error::Invalid("数据库连接超时".into()))?
        .map_err(|error| match &error {
            sqlx::Error::Database(db)
                if matches!(db.code().as_deref(), Some("28P01" | "28000"))
                    || db
                        .try_downcast_ref::<MySqlDatabaseError>()
                        .is_some_and(|error| error.number() == 1045) =>
            {
                Error::Invalid("数据库拒绝认证，请核对账号和密码".into())
            }
            sqlx::Error::Tls(_) => Error::Invalid("TLS 握手或证书验证失败".into()),
            sqlx::Error::Io(io) if io.kind() == std::io::ErrorKind::TimedOut => {
                Error::Invalid("数据库连接超时".into())
            }
            sqlx::Error::Io(io)
                if io
                    .get_ref()
                    .is_some_and(|source| source.is::<rustls::Error>()) =>
            {
                Error::Invalid("TLS 握手或证书验证失败".into())
            }
            _ => Error::Invalid("无法连接数据库，请核对服务器、端口和数据库名称".into()),
        })
}

pub(crate) fn database_error(error: sqlx::Error) -> Error {
    match error {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("40003") => {
            Error::StatementCompletionUnknown
        }
        sqlx::Error::Database(db)
            if db.code().as_deref() == Some("57014")
                || db
                    .try_downcast_ref::<MySqlDatabaseError>()
                    .is_some_and(|error| error.number() == 1317) =>
        {
            Error::QueryInterrupted
        }
        sqlx::Error::Database(db) => Error::Invalid(format!(
            "数据库拒绝操作（错误码 {}）",
            db.try_downcast_ref::<MySqlDatabaseError>()
                .map(|error| error.number().to_string())
                .or_else(|| db.code().map(|code| code.into_owned()))
                .unwrap_or_else(|| "未知".into())
        )),
        sqlx::Error::Io(_) | sqlx::Error::Tls(_) | sqlx::Error::Protocol(_) => {
            Error::ConnectionLost
        }
        _ => Error::Invalid("数据库返回的结果无法读取".into()),
    }
}

pub(crate) async fn wait_to_stop(stop: Arc<AtomicBool>) {
    while !stop.load(Ordering::Relaxed) {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
}

#[derive(Clone, Copy)]
enum StatementMode {
    Postgres,
    Mysql(usize),
    ResultsOnly,
}

impl StatementMode {
    fn mysql(sql: &str) -> Self {
        crate::mysql_script::single_result_count(sql).map_or(Self::ResultsOnly, Self::Mysql)
    }
}

async fn collect<R: Row, Q>(
    mut stream: BoxStream<'_, sqlx::Result<Either<Q, R>>>,
    output: &mut QueryOutput,
    mode: StatementMode,
    batch_ready: &mut RowBatch<'_>,
    summary: impl Fn(Q) -> (u64, Vec<String>),
    value: impl Fn(&R, usize) -> Result<Cell>,
) -> Result<()> {
    let mut current: Option<ResultSet> = None;
    let mut budget = sqlite::RESULT_BYTES;
    let results = &mut output.results;
    let mut completed = 0;
    loop {
        let item = match stream.try_next().await {
            Ok(Some(item)) => item,
            Ok(None) => {
                if matches!(mode, StatementMode::Postgres)
                    || matches!(mode, StatementMode::Mysql(expected) if expected == completed)
                {
                    output.completed_statements = Some(completed);
                }
                return Ok(());
            }
            Err(error) => {
                // PostgreSQL 在执行前解析整批 SQL，语法错误可能来自后面的语句。
                if let sqlx::Error::Database(db) = &error {
                    match mode {
                        StatementMode::Postgres => {
                            output.completed_statements = Some(completed);
                            if completed > 0 || db.code().as_deref() == Some("57014") {
                                output.stopped_at_statement = Some(completed + 1);
                            }
                        }
                        StatementMode::Mysql(expected) if completed < expected => {
                            output.completed_statements = Some(completed);
                            output.stopped_at_statement = Some(completed + 1);
                        }
                        _ => {}
                    }
                }
                return Err(database_error(error));
            }
        };
        if item.is_left() {
            completed += 1;
        }
        if results.len() == sqlite::RESULT_SETS {
            // 继续接收服务器终态，保留已经发送的脚本和事务语义。
            output.results_truncated = true;
            continue;
        }
        match item {
            Either::Left(completion) => {
                if let Some(result) = &current {
                    let end = result.rows.len();
                    let sent = end / sqlite::BATCH_ROWS * sqlite::BATCH_ROWS;
                    if sent < end {
                        batch_ready(results.len(), result, sent..end);
                    }
                }
                results.push(current.take().unwrap_or_else(|| {
                    let (affected, columns) = summary(completion);
                    ResultSet {
                        affected: columns.is_empty().then_some(affected),
                        columns,
                        rows: Vec::new(),
                        truncated: false,
                    }
                }));
            }
            Either::Right(row) => {
                let result = current.get_or_insert_with(|| ResultSet {
                    columns: column_names(row.columns()),
                    rows: Vec::new(),
                    affected: None,
                    truncated: false,
                });
                if result.truncated {
                    continue;
                }
                if result.rows.len() == sqlite::ROW_LIMIT {
                    result.truncated = true;
                    continue;
                }
                let mut cells = Vec::with_capacity(row.len());
                for index in 0..row.len() {
                    let cell = value(&row, index)?;
                    let size = cell.display().len().saturating_mul(6).saturating_add(32);
                    if size > budget {
                        result.truncated = true;
                        break;
                    }
                    budget -= size;
                    cells.push(cell);
                }
                if !result.truncated {
                    result.rows.push(cells);
                    let end = result.rows.len();
                    if end.is_multiple_of(sqlite::BATCH_ROWS) {
                        batch_ready(results.len(), result, end - sqlite::BATCH_ROWS..end);
                    }
                }
            }
        }
    }
}

fn column_names(columns: &[impl Column]) -> Vec<String> {
    columns
        .iter()
        .map(|column| column.name().to_owned())
        .collect()
}

fn postgres_value(driver: Driver, row: &PgRow, index: usize) -> Result<Cell> {
    let value = row.try_get_raw(index).map_err(database_error)?;
    if value.is_null() {
        return Ok(Cell::Null);
    }
    let type_info = row.columns()[index].type_info();
    let text = value
        .as_str()
        .map_err(|_| Error::Invalid("无法解码 PostgreSQL 文本值".into()))?;
    // 简单查询仅携带自定义类型的 OID，KWDB 的 VARBYTES 使用 VARBYTEA。
    let kind = if driver == Driver::Kwdb && type_info.oid().is_some_and(|oid| oid.0 == 91006) {
        "BYTEA"
    } else {
        type_info.name()
    };
    Ok(match kind {
        "BYTEA" => Cell::Blob(
            text.strip_prefix(r"\x")
                .map_or_else(|| text.to_owned(), |hex| format!("0x{hex}")),
        ),
        "INT2" | "INT4" | "INT8" | "OID" => Cell::Integer(text.into()),
        "FLOAT4" | "FLOAT8" => Cell::Real(text.into()),
        "NUMERIC" => Cell::Decimal(text.into()),
        _ => Cell::Text(text.into()),
    })
}

pub(crate) fn mysql_value(row: &MySqlRow, index: usize) -> Result<Cell> {
    if row.try_get_raw(index).map_err(database_error)?.is_null() {
        return Ok(Cell::Null);
    }
    let type_info = row.columns()[index].type_info();
    let kind = type_info.name();
    // MariaDB 的 JSON 是使用二进制排序规则的文本，协议可能同时设置 BINARY 标记。
    if !<String as Type<sqlx::MySql>>::compatible(type_info)
        && matches!(
            kind,
            "BINARY"
                | "VARBINARY"
                | "TINYBLOB"
                | "BLOB"
                | "MEDIUMBLOB"
                | "LONGBLOB"
                | "BIT"
                | "GEOMETRY"
                | "VECTOR"
        )
    {
        let bytes = row
            .try_get_unchecked::<&[u8], _>(index)
            .map_err(database_error)?;
        return Ok(sqlite::blob(bytes));
    }
    let text = row
        .try_get_unchecked::<String, _>(index)
        .map_err(database_error)?;
    Ok(match kind {
        "FLOAT" | "DOUBLE" => Cell::Real(text),
        "DECIMAL" => Cell::Decimal(text),
        _ if kind
            .split_ascii_whitespace()
            .next()
            .is_some_and(|kind| kind.ends_with("INT")) =>
        {
            Cell::Integer(text)
        }
        _ => Cell::Text(text),
    })
}

// SphinxQL 的 MATCH 是普通单参数函数，MySQL 方言会强制解析为 MATCH ... AGAINST。
#[derive(Debug)]
struct SphinxDialect;

impl Dialect for SphinxDialect {
    fn is_identifier_start(&self, ch: char) -> bool {
        MySqlDialect {}.is_identifier_start(ch)
    }

    fn is_identifier_part(&self, ch: char) -> bool {
        MySqlDialect {}.is_identifier_part(ch)
    }

    fn is_delimited_identifier_start(&self, ch: char) -> bool {
        MySqlDialect {}.is_delimited_identifier_start(ch)
    }

    fn supports_string_literal_backslash_escape(&self) -> bool {
        true
    }

    fn supports_limit_comma(&self) -> bool {
        true
    }
}

pub(crate) fn readonly_sql(driver: Driver, sql: &str) -> Result<String> {
    let dialect: &dyn Dialect = match driver.protocol() {
        SqlProtocol::Postgres => &PostgreSqlDialect {},
        SqlProtocol::Mysql if driver == Driver::Sphinx => &SphinxDialect,
        SqlProtocol::Mysql => &MySqlDialect {},
        SqlProtocol::Oracle => &OracleDialect {},
        SqlProtocol::Native if driver == Driver::Sqlserver => &MsSqlDialect {},
        SqlProtocol::Native if driver.uses_iris() => &MsSqlDialect {},
        SqlProtocol::Native if driver == Driver::Hive => &HiveDialect {},
        SqlProtocol::Native if driver.uses_gauss() => &PostgreSqlDialect {},
        SqlProtocol::Native if matches!(driver, Driver::Dameng | Driver::Gbase8s) => {
            &OracleDialect {}
        }
        SqlProtocol::Http | SqlProtocol::Native => {
            return Err(Error::Invalid("此驱动使用专用的只读检查".into()));
        }
    };
    let denied = || Error::Invalid("此只读连接仅接受可识别的查询语句".into());
    let statements = Parser::parse_sql(dialect, sql).map_err(|_| denied())?;
    if statements.is_empty() || statements.visit(&mut ReadOnly).is_break() {
        return Err(denied());
    }
    Ok(statements
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(";\n"))
}

struct ReadOnly;

impl Visitor for ReadOnly {
    type Break = ();

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        if matches!(statement, Statement::Query(_)) {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        fn reads(body: &SetExpr) -> bool {
            match body {
                SetExpr::Select(select) => select.into.is_none(),
                SetExpr::SetOperation { left, right, .. } => reads(left) && reads(right),
                SetExpr::Query(_) | SetExpr::Values(_) | SetExpr::Table(_) => true,
                _ => false,
            }
        }
        // StarRocks and Doris reject MySQL's START TRANSACTION READ ONLY.
        // Both use this parser-guarded auto-commit read path.
        if query.locks.is_empty() && reads(&query.body) {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(())
        }
    }
}

#[cfg(test)]
mod readonly_tests {
    use super::{Driver, readonly_sql};

    #[test]
    fn analytics_mysql_readonly_checks_queries_without_transactions() {
        for driver in [Driver::Diros, Driver::Starrocks] {
            assert!(readonly_sql(driver, "SELECT 1").is_ok());
            assert!(readonly_sql(driver, "DELETE FROM records").is_err());
            assert!(readonly_sql(driver, "SELECT 1; DELETE FROM records").is_err());
            assert!(readonly_sql(driver, "SELECT * FROM records FOR UPDATE").is_err());
        }
    }
}
