//! 连接选项与 DSN 解析。
//!
//! 支持 scheme：`dm://`、`dameng://`。
//! 实现 sqlx [`ConnectOptions`]，可供 `Pool::connect` / `DmConnection::connect` 使用。
//!
//! **安全：** `Debug` 已将 `password` 脱敏为 `***`；tracing 字段仍勿输出完整 DSN。

use std::collections::HashMap;
use std::str::FromStr;
use std::time::Duration;

use dameng_protocol::message::isolation::IsolationLevel;
use log::LevelFilter;
use percent_encoding::percent_decode_str;
use sqlx_core::connection::ConnectOptions;
use sqlx_core::error::Error as SqlxError;
use url::Url;

use sqlx_core::database::Database;

use crate::Dameng;
use crate::connection::DmConnection;
use crate::error::{DriverError, DriverResult};

/// Dameng 连接选项。
///
/// `Debug` 会将 `password` 脱敏为 `***`，避免误打日志泄漏凭证。
#[derive(Clone)]
pub struct DmConnectOptions {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub charset: Option<String>,
    pub schema: Option<String>,
    pub timezone: Option<i16>,
    pub ssl: bool,
    pub max_row_size: Option<i32>,
    pub connect_timeout: Option<Duration>,
    pub auto_commit: bool,
    pub isolation_level: IsolationLevel,
    /// 客户端 prepared 元数据缓存容量（0 = 禁用）。
    pub statement_cache_capacity: usize,
    pub(crate) log_settings: sqlx_core::connection::LogSettings,
}

impl std::fmt::Debug for DmConnectOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DmConnectOptions")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &"***")
            .field("charset", &self.charset)
            .field("schema", &self.schema)
            .field("timezone", &self.timezone)
            .field("ssl", &self.ssl)
            .field("max_row_size", &self.max_row_size)
            .field("connect_timeout", &self.connect_timeout)
            .field("auto_commit", &self.auto_commit)
            .field("isolation_level", &self.isolation_level)
            .field("statement_cache_capacity", &self.statement_cache_capacity)
            .finish_non_exhaustive()
    }
}

impl Default for DmConnectOptions {
    fn default() -> Self {
        Self::new("127.0.0.1", 5236, "", "")
    }
}

impl DmConnectOptions {
    pub fn new(
        host: impl Into<String>,
        port: u16,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            username: username.into(),
            password: password.into(),
            charset: None,
            schema: None,
            timezone: None,
            ssl: false,
            max_row_size: None,
            connect_timeout: None,
            auto_commit: true,
            isolation_level: IsolationLevel::ReadCommitted,
            statement_cache_capacity: 100,
            log_settings: Default::default(),
        }
    }

    pub fn charset(mut self, charset: impl Into<String>) -> Self {
        self.charset = Some(charset.into());
        self
    }

    pub fn schema(mut self, schema: impl Into<String>) -> Self {
        self.schema = Some(schema.into());
        self
    }

    pub fn timezone(mut self, timezone: i16) -> Self {
        self.timezone = Some(timezone);
        self
    }

    pub fn ssl(mut self, ssl: bool) -> Self {
        self.ssl = ssl;
        self
    }

    pub fn max_row_size(mut self, max_row_size: i32) -> Self {
        self.max_row_size = Some(max_row_size);
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.connect_timeout = Some(timeout);
        self
    }

    pub fn auto_commit(mut self, auto_commit: bool) -> Self {
        self.auto_commit = auto_commit;
        self
    }

    pub fn isolation_level(mut self, level: IsolationLevel) -> Self {
        self.isolation_level = level;
        self
    }

    pub fn statement_cache_capacity(mut self, capacity: usize) -> Self {
        self.statement_cache_capacity = capacity;
        self
    }

    /// Parse a DSN / URL string (`dm://` or `dameng://`).
    pub fn from_url_str(url: &str) -> DriverResult<Self> {
        let rest = if let Some(r) = url.strip_prefix("dm://") {
            r
        } else if let Some(r) = url.strip_prefix("dameng://") {
            r
        } else {
            return Err(DriverError::Config(format!(
                "invalid URL scheme (expected one of {:?}): {url}",
                Dameng::URL_SCHEMES
            )));
        };

        let (authority_path, query) = match rest.split_once('?') {
            Some((before, after)) => (before, Some(after)),
            None => (rest, None),
        };

        let (userinfo, host_path) = match authority_path.split_once('@') {
            Some((ui, hp)) => (Some(ui), hp),
            None => (None, authority_path),
        };

        let (host_port, schema) = match host_path.split_once('/') {
            Some((hp, sc)) if !sc.is_empty() => (hp, Some(decode(sc)?)),
            Some((hp, _)) => (hp, None),
            None => (host_path, None),
        };

        let (host, port) = match host_port.rsplit_once(':') {
            Some((h, p)) => {
                let port = p
                    .parse::<u16>()
                    .map_err(|_| DriverError::Config(format!("invalid port: {p}")))?;
                (h.to_string(), port)
            }
            None => (host_port.to_string(), 5236),
        };

        if host.is_empty() {
            return Err(DriverError::Config("missing host".into()));
        }

        let (username, password) = match userinfo {
            Some(ui) => match ui.split_once(':') {
                Some((u, p)) => (decode(u)?, decode(p)?),
                None => (decode(ui)?, String::new()),
            },
            None => (String::new(), String::new()),
        };

        let mut opts = Self::new(host, port, username, password);
        opts.schema = schema;

        if let Some(q) = query {
            apply_query(&mut opts, &parse_query(q))?;
        }

        Ok(opts)
    }

    pub(crate) fn parse_from_url(url: &Url) -> Result<Self, SqlxError> {
        Self::from_url_str(url.as_str()).map_err(|e| SqlxError::Configuration(e.to_string().into()))
    }
}

impl FromStr for DmConnectOptions {
    type Err = SqlxError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_url_str(s).map_err(|e| SqlxError::Configuration(e.to_string().into()))
    }
}

impl ConnectOptions for DmConnectOptions {
    type Connection = DmConnection;

    fn from_url(url: &Url) -> Result<Self, SqlxError> {
        Self::parse_from_url(url)
    }

    fn to_url_lossy(&self) -> Url {
        // 不回显真实密码，避免日志 / Debug 路径泄漏。
        let mut url = Url::parse(&format!(
            "dm://{}:***@{}:{}/",
            self.username, self.host, self.port
        ))
        .expect("valid dm url");
        if let Some(schema) = &self.schema {
            url.set_path(schema);
        }
        url
    }

    fn connect(
        &self,
    ) -> impl std::future::Future<Output = Result<Self::Connection, SqlxError>> + Send + '_ {
        DmConnection::establish(self)
    }

    fn log_statements(mut self, level: LevelFilter) -> Self {
        self.log_settings.log_statements(level);
        self
    }

    fn log_slow_statements(mut self, level: LevelFilter, duration: Duration) -> Self {
        self.log_settings.log_slow_statements(level, duration);
        self
    }
}

fn decode(s: &str) -> DriverResult<String> {
    percent_decode_str(s)
        .decode_utf8()
        .map(|c| c.into_owned())
        .map_err(|e| DriverError::Config(format!("invalid percent-encoding: {e}")))
}

fn parse_query(params: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in params.split('&') {
        if pair.is_empty() {
            continue;
        }
        if let Some((k, v)) = pair.split_once('=')
            && let (Ok(k), Ok(v)) = (decode(k), decode(v))
        {
            map.insert(k, v);
        }
    }
    map
}

fn apply_query(opts: &mut DmConnectOptions, params: &HashMap<String, String>) -> DriverResult<()> {
    if let Some(v) = params.get("charset") {
        opts.charset = Some(v.clone());
    }
    if let Some(v) = params.get("schema") {
        opts.schema = Some(v.clone());
    }
    if let Some(v) = params.get("timezone") {
        opts.timezone = Some(
            v.parse()
                .map_err(|_| DriverError::Config(format!("invalid timezone: {v}")))?,
        );
    }
    if let Some(v) = params.get("ssl") {
        opts.ssl = matches!(v.as_str(), "true" | "1" | "yes");
    }
    if let Some(v) = params.get("max_row_size") {
        opts.max_row_size = Some(
            v.parse()
                .map_err(|_| DriverError::Config(format!("invalid max_row_size: {v}")))?,
        );
    }
    if let Some(v) = params.get("connect_timeout") {
        let secs: u64 = v
            .parse()
            .map_err(|_| DriverError::Config(format!("invalid connect_timeout: {v}")))?;
        opts.connect_timeout = Some(Duration::from_secs(secs));
    }
    if let Some(v) = params.get("auto_commit") {
        opts.auto_commit = matches!(v.as_str(), "true" | "1" | "yes");
    }
    if let Some(v) = params.get("isolation_level") {
        opts.isolation_level = match v.as_str() {
            "read_uncommitted" => IsolationLevel::ReadUncommitted,
            "read_committed" => IsolationLevel::ReadCommitted,
            "repeatable_read" => IsolationLevel::RepeatableRead,
            "serializable" => IsolationLevel::Serializable,
            other => {
                return Err(DriverError::Config(format!(
                    "invalid isolation_level: {other}"
                )));
            }
        };
    }
    if let Some(v) = params.get("statement_cache_capacity") {
        opts.statement_cache_capacity = v
            .parse()
            .map_err(|_| DriverError::Config(format!("invalid statement_cache_capacity: {v}")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsn_basic() {
        let opts = DmConnectOptions::from_url_str("dm://SYSDBA:SYSDBA@127.0.0.1:5236/").unwrap();
        assert_eq!(opts.host, "127.0.0.1");
        assert_eq!(opts.port, 5236);
        assert_eq!(opts.username, "SYSDBA");
        assert_eq!(opts.password, "SYSDBA");
    }

    #[test]
    fn dameng_scheme_and_params() {
        let opts = DmConnectOptions::from_url_str(
            "dameng://u:p@db.example:5237/HR?charset=utf8&ssl=true&auto_commit=false&isolation_level=serializable",
        )
        .unwrap();
        assert_eq!(opts.host, "db.example");
        assert_eq!(opts.port, 5237);
        assert_eq!(opts.schema.as_deref(), Some("HR"));
        assert_eq!(opts.charset.as_deref(), Some("utf8"));
        assert!(opts.ssl);
        assert!(!opts.auto_commit);
        assert_eq!(opts.isolation_level, IsolationLevel::Serializable);
    }

    #[test]
    fn percent_encoded_password() {
        let opts = DmConnectOptions::from_url_str("dm://u:p%40ss@127.0.0.1").unwrap();
        assert_eq!(opts.password, "p@ss");
        assert_eq!(opts.port, 5236);
    }

    #[test]
    fn reject_other_schemes() {
        assert!(DmConnectOptions::from_url_str("postgres://x").is_err());
    }

    #[test]
    fn debug_redacts_password() {
        let opts = DmConnectOptions::new("127.0.0.1", 5236, "u", "secret-password");
        let dbg = format!("{opts:?}");
        assert!(dbg.contains("password: \"***\""));
        assert!(!dbg.contains("secret-password"));
    }

    #[test]
    fn default_port_when_omitted() {
        let opts = DmConnectOptions::from_url_str("dm://u:p@localhost").unwrap();
        assert_eq!(opts.port, 5236);
        assert_eq!(opts.host, "localhost");
    }

    #[test]
    fn isolation_and_timeout_params() {
        let opts = DmConnectOptions::from_url_str(
            "dm://u:p@h:5236/?isolation_level=repeatable_read&connect_timeout=5&auto_commit=0",
        )
        .unwrap();
        assert_eq!(opts.isolation_level, IsolationLevel::RepeatableRead);
        assert_eq!(opts.connect_timeout, Some(Duration::from_secs(5)));
        assert!(!opts.auto_commit);
    }
}
