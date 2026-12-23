use std::path::PathBuf;

use percent_encoding::{NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::Serialize;
use url::{Host, Url};

use crate::{
    Driver, Error, FileDriver, HiveTransport, InfluxOptions, InfluxVersion, NetworkTarget, Result,
    TlsMode, network::SqlProtocol,
};

#[derive(Serialize)]
pub struct ImportedConnection {
    pub target: NetworkTarget,
    pub password: Option<String>,
}

// url::Url 只接受一个主机。凭据、路径和查询参数只解析一次，每个种子地址单独校验。
pub(crate) struct SeedUri {
    pub url: Url,
    hosts: Vec<Url>,
}

impl SeedUri {
    pub fn parse(input: &str, schemes: &[&str]) -> Result<Self> {
        if input.chars().any(char::is_control) {
            return Err(malformed());
        }
        let (scheme, rest) = input.trim().split_once("://").ok_or_else(malformed)?;
        let scheme = scheme.to_ascii_lowercase();
        if !schemes.contains(&scheme.as_str()) || rest.contains('#') {
            return Err(malformed());
        }
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let (authority, suffix) = rest.split_at(end);
        let start = authority.find('@').map_or(0, |index| index + 1);
        let (credentials, addresses) = authority.split_at(start);
        if credentials.contains(',')
            || suffix
                .split('?')
                .next()
                .unwrap_or_default()
                .split('/')
                .any(|segment| matches!(decode(segment).as_deref(), Ok("." | "..")))
        {
            return Err(malformed());
        }
        let mut hosts = Vec::new();
        for address in addresses.split(',') {
            if address.is_empty() || address.ends_with(':') || address.contains(['%', '@', '\\']) {
                return Err(malformed());
            }
            let parsed = Url::parse(&format!("{scheme}://{address}")).map_err(|_| malformed())?;
            if parsed.host().is_none()
                || parsed.port() == Some(0)
                || address.chars().any(char::is_whitespace)
            {
                return Err(malformed());
            }
            hosts.push(parsed);
        }
        let first = addresses.split(',').next().ok_or_else(malformed)?;
        let url = Url::parse(&format!("{scheme}://{credentials}{first}{suffix}"))
            .map_err(|_| malformed())?;
        Ok(Self { url, hosts })
    }

    pub fn base(&self) -> String {
        let hosts = self
            .hosts
            .iter()
            .map(|host| &host[url::Position::BeforeHost..url::Position::AfterPort])
            .collect::<Vec<_>>();
        format!("{}://{}", self.url.scheme(), hosts.join(","))
    }

    pub fn single_host(&self) -> bool {
        self.hosts.len() == 1
    }

    pub fn addresses(&self, default_port: u16) -> String {
        self.hosts
            .iter()
            .map(|host| {
                format!(
                    "{}:{}",
                    &host[url::Position::BeforeHost..url::Position::AfterHost],
                    host.port().unwrap_or(default_port)
                )
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ImportedCustom {
    Network(ImportedConnection),
    Search(crate::meilisearch::ImportedSearch),
    File {
        driver: FileDriver,
        path: String,
    },
    Redis {
        target: crate::redis_store::Target,
        password: Option<String>,
    },
}

pub fn parse_custom_uri(input: &str) -> Result<ImportedCustom> {
    parse_custom(input, None)
}

pub fn parse_custom(input: &str, file_driver: Option<FileDriver>) -> Result<ImportedCustom> {
    use crate::meilisearch::{SearchEngine, import_uri};

    let input = input.trim();
    // JDBC 文件地址通常直接携带本地路径，只有 SQLite 的 file: 形式按 URI 解码。
    for (prefix, driver) in [
        ("jdbc:sqlite:", FileDriver::Sqlite),
        ("jdbc:duckdb:", FileDriver::Duckdb),
    ] {
        if let Some(path) = input.strip_prefix(prefix) {
            if path.contains('?')
                || path.starts_with("//")
                || path.starts_with(r"\\")
                || driver == FileDriver::Duckdb && path.contains(';')
            {
                return Err(Error::Invalid(
                    "JDBC 文件地址仅支持无参数的本地绝对路径".into(),
                ));
            }
            let file_uri = driver == FileDriver::Sqlite && path.starts_with("file:");
            return import_file(path, driver, file_driver, file_uri);
        }
    }
    let scheme = input
        .split_once("://")
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    let detected_file = match scheme.as_deref() {
        Some("sqlite" | "sqlite3") => Some(FileDriver::Sqlite),
        Some("duckdb") => Some(FileDriver::Duckdb),
        _ => None,
    };
    if let Some(driver) = detected_file.or(file_driver) {
        let file_uri = detected_file.is_some() || scheme.as_deref() == Some("file");
        return import_file(input, driver, file_driver, file_uri);
    }
    let engine = match scheme.as_deref() {
        Some("mongodb" | "mongodb+srv") => SearchEngine::Mongodb,
        Some("mqtt" | "mqtts") => SearchEngine::Mqtt,
        Some("kafka" | "kafkas") => SearchEngine::Kafka,
        Some("zookeeper" | "zookeepers") => SearchEngine::Zookeeper,
        Some("pulsar" | "pulsar+ssl") => SearchEngine::Pulsar,
        Some("rocketmq") => SearchEngine::Rocketmq,
        Some("redis" | "rediss") => return parse_redis_uri(input),
        Some("file") => return Err(Error::Invalid("请先选择 SQLite 或 DuckDB".into())),
        Some("http" | "https") => {
            return Err(Error::Invalid("请先选择使用 HTTP 地址的数据源".into()));
        }
        _ => return parse_network_dsn(input, None).map(ImportedCustom::Network),
    };
    import_uri(input, engine).map(ImportedCustom::Search)
}

fn import_file(
    input: &str,
    driver: FileDriver,
    expected: Option<FileDriver>,
    file_uri: bool,
) -> Result<ImportedCustom> {
    if expected.is_some_and(|expected| expected != driver) {
        return Err(Error::Invalid("连接 URI 与所选文件数据库不匹配".into()));
    }
    let invalid = || Error::Invalid("请输入本地绝对路径或无参数的本地文件 URI".into());
    let path = if file_uri {
        let (_, address) = input.split_once(':').ok_or_else(invalid)?;
        if !address.starts_with('/') || input.chars().any(char::is_control) {
            return Err(invalid());
        }
        // 使用 file URL 规则保留系统盘符并统一解码经过转义的文件名。
        let uri = Url::parse(&format!("file:{address}")).map_err(|_| invalid())?;
        if uri.host().is_some()
            || uri.query().is_some()
            || uri.fragment().is_some()
            || decode(uri.path()).is_err()
        {
            return Err(invalid());
        }
        uri.to_file_path().map_err(|_| invalid())?
    } else {
        if input.contains("://") {
            return Err(invalid());
        }
        PathBuf::from(input)
    };
    let path = path
        .to_str()
        .filter(|path| !path.chars().any(char::is_control))
        .filter(|_| path.is_absolute() && path.file_name().is_some())
        .ok_or_else(invalid)?;
    Ok(ImportedCustom::File {
        driver,
        path: path.into(),
    })
}

fn parse_redis_uri(input: &str) -> Result<ImportedCustom> {
    let malformed =
        || Error::Invalid("请输入 redis:// 或 rediss:// 开头的单主机地址和可选数据库编号".into());
    let url = Url::parse(input.trim()).map_err(|_| malformed())?;
    if input.chars().any(char::is_control)
        || url.query().is_some()
        || url.fragment().is_some()
        || url.port() == Some(0)
    {
        return Err(malformed());
    }
    let host = url
        .host_str()
        .map(|host| host.trim_matches(['[', ']']))
        .filter(|host| !host.contains([',', '%', '\\']))
        .ok_or_else(malformed)?;
    let database = match url.path() {
        "" | "/" => 0,
        value => {
            let value = value.strip_prefix('/').ok_or_else(malformed)?;
            if !value.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(malformed());
            }
            value.parse().map_err(|_| malformed())?
        }
    };
    Ok(ImportedCustom::Redis {
        target: crate::redis_store::Target {
            host: host.into(),
            port: url.port().unwrap_or(6379),
            database,
            user: decode(url.username())?,
            tls: if url.scheme() == "rediss" {
                TlsMode::Verified
            } else {
                TlsMode::Disabled
            },
            ca_file: None,
        },
        password: url.password().map(decode).transpose()?,
    })
}

pub fn parse_network_dsn(input: &str, expected: Option<Driver>) -> Result<ImportedConnection> {
    let input = input.trim();
    if input.starts_with('(') {
        return parse_oracle_descriptor(input, expected);
    }
    if let Some(jdbc) = input.strip_prefix("jdbc:") {
        if let Some(address) = jdbc.strip_prefix("sqlserver://")
            && address
                .split_once(';')
                .is_some_and(|(host, _)| !host.contains(['/', '?', '#']))
        {
            return parse_sqlserver_jdbc(address, expected);
        }
        if let Some(address) = jdbc.strip_prefix("hive2://")
            && address
                .split(['?', '#'])
                .next()
                .is_some_and(|path| path.contains(';'))
        {
            return parse_hive_jdbc(address, expected);
        }
        if let Some(address) = jdbc.strip_prefix("oracle:thin:@") {
            if address.trim_start().starts_with('(') {
                return parse_oracle_descriptor(address, expected);
            }
            let (address, tls) = if let Some(address) = address.strip_prefix("tcps://") {
                (address, Some("verify-full"))
            } else if let Some(address) = address.strip_prefix("tcp://") {
                (address, Some("disable"))
            } else {
                (address.strip_prefix("//").unwrap_or(address), None)
            };
            let (host, _) = address.split_once('/').ok_or_else(malformed)?;
            if host.contains([';', ',', '@', '(', ')', '?', '#', '\\']) {
                return Err(malformed());
            }
            let mut uri = format!("oracle://{address}");
            if let Some(tls) = tls {
                let separator = if address.contains('?') { '&' } else { '?' };
                uri.push_str(&format!("{separator}sslmode={tls}"));
            }
            return parse_uri_options(&uri, expected, true);
        }
        return parse_uri_options(jdbc, expected, true);
    }
    if input.split_once("://").is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
    }) {
        return parse_uri(input, expected);
    }
    if expected == Some(Driver::Sqlserver) {
        return parse_sqlserver_dsn(input);
    }
    if expected == Some(Driver::Gbase8s) {
        return parse_gbase8s_dsn(input);
    }
    if let (Some(properties), Some(driver @ (Driver::Postgres | Driver::Mysql | Driver::Mariadb))) =
        (strip_odbc_prefix(input), expected)
    {
        return parse_relational_odbc(properties, driver);
    }
    match expected.map(Driver::protocol).zip(expected) {
        Some((SqlProtocol::Postgres, driver)) => parse_postgres_dsn(input, driver),
        Some((SqlProtocol::Mysql, driver)) => parse_mysql_dsn(input, driver),
        Some((SqlProtocol::Native, driver)) if driver.uses_gauss() => {
            parse_postgres_dsn(input, driver)
        }
        Some((SqlProtocol::Oracle | SqlProtocol::Http | SqlProtocol::Native, _)) | None => Err(
            Error::Invalid("请输入连接 URI，或选择驱动后输入该驱动的 DSN".into()),
        ),
    }
}

fn parse_oracle_descriptor(input: &str, expected: Option<Driver>) -> Result<ImportedConnection> {
    let (descriptor, options) = input.split_once('?').unwrap_or((input, ""));
    let mut root = oracle_descriptor_fields(descriptor)?;
    let mut description =
        oracle_descriptor_fields(root.remove("DESCRIPTION").ok_or_else(malformed)?)?;
    let address = match (
        description.remove("ADDRESS"),
        description.remove("ADDRESS_LIST"),
    ) {
        (Some(address), None) => address,
        (None, Some(list)) => {
            let mut addresses = oracle_descriptor_fields(list)?;
            let address = addresses.remove("ADDRESS").ok_or_else(malformed)?;
            if !addresses.is_empty() {
                return Err(malformed());
            }
            address
        }
        _ => return Err(malformed()),
    };
    let mut address = oracle_descriptor_fields(address)?;
    let mut connect =
        oracle_descriptor_fields(description.remove("CONNECT_DATA").ok_or_else(malformed)?)?;
    let protocol = address.remove("PROTOCOL").ok_or_else(malformed)?;
    let mode = if protocol.eq_ignore_ascii_case("TCP") {
        "disable"
    } else if protocol.eq_ignore_ascii_case("TCPS") {
        "verify-full"
    } else {
        return Err(malformed());
    };
    let host = address.remove("HOST").ok_or_else(malformed)?;
    if !host.bytes().all(|byte| {
        byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'.' | b'-' | b'_' | b'[' | b']')
    }) {
        return Err(malformed());
    }
    let host = if let Ok(ip) = host.parse::<std::net::Ipv6Addr>() {
        Host::Ipv6(ip)
    } else {
        Host::parse(host).map_err(|_| malformed())?
    };
    let port: u16 = address
        .remove("PORT")
        .ok_or_else(malformed)?
        .parse()
        .map_err(|_| malformed())?;
    let service = connect.remove("SERVICE_NAME").ok_or_else(malformed)?;
    if !root.is_empty()
        || !description.is_empty()
        || !address.is_empty()
        || !connect.is_empty()
        || port == 0
        || !service.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'$' | b'#')
        })
    {
        return Err(malformed());
    }
    let service = utf8_percent_encode(service, NON_ALPHANUMERIC);
    let mut uri = format!("oracle://{host}:{port}/{service}?sslmode={mode}");
    if !options.is_empty() {
        uri.push('&');
        uri.push_str(options);
    }
    parse_uri_options(&uri, expected, true)
}

fn oracle_descriptor_fields(mut input: &str) -> Result<std::collections::BTreeMap<String, &str>> {
    let mut fields = std::collections::BTreeMap::new();
    while !input.trim_start().is_empty() {
        let group = input.trim_start().strip_prefix('(').ok_or_else(malformed)?;
        let mut depth = 0;
        let end = group
            .char_indices()
            .find_map(|(index, character)| match character {
                '(' => {
                    depth += 1;
                    None
                }
                ')' if depth == 0 => Some(index),
                ')' => {
                    depth -= 1;
                    None
                }
                _ => None,
            })
            .ok_or_else(malformed)?;
        let (key, value) = group[..end].split_once('=').ok_or_else(malformed)?;
        let key = key.trim();
        let value = value.trim();
        if key.is_empty()
            || !key
                .bytes()
                .all(|byte| byte.is_ascii_alphabetic() || byte == b'_')
            || value.is_empty()
            || fields.insert(key.to_ascii_uppercase(), value).is_some()
        {
            return Err(malformed());
        }
        input = &group[end + 1..];
    }
    Ok(fields)
}

fn parse_sqlserver_jdbc(address: &str, expected: Option<Driver>) -> Result<ImportedConnection> {
    let (host, mut properties) = address.split_once(';').ok_or_else(malformed)?;
    if host.contains(['@', '\\']) {
        return Err(malformed());
    }
    let mut database = None;
    let mut options = Vec::new();
    while !properties.is_empty() {
        let (key, value) = properties.split_once('=').ok_or_else(malformed)?;
        let (value, remaining) = jdbc_property(value)?;
        properties = remaining;
        match key.to_ascii_lowercase().as_str() {
            "databasename" | "database" if database.is_none() => database = Some(value),
            "user" | "username" => options.push(("user", value)),
            "password" => options.push(("password", value)),
            "encrypt" if value.eq_ignore_ascii_case("true") => {
                options.push(("sslmode", "verify-full".into()));
            }
            "encrypt" if value.eq_ignore_ascii_case("false") => {
                options.push(("sslmode", "disable".into()));
            }
            _ => return Err(unsupported_jdbc_property()),
        }
    }
    let database = database
        .filter(|value| !value.is_empty())
        .ok_or_else(malformed)?;
    let database = utf8_percent_encode(&database, NON_ALPHANUMERIC);
    parse_jdbc_properties(&format!("sqlserver://{host}/{database}"), expected, options)
}

fn jdbc_property(input: &str) -> Result<(String, &str)> {
    if let Some(rest) = input.strip_prefix('{') {
        return quoted_property(rest, '}', false);
    }
    let (value, remaining) = input.split_once(';').unwrap_or((input, ""));
    if value.contains(['{', '}']) {
        return Err(malformed());
    }
    Ok((value.into(), remaining))
}

fn quoted_property(mut input: &str, quote: char, trim: bool) -> Result<(String, &str)> {
    let mut value = String::new();
    loop {
        let (prefix, after) = input.split_once(quote).ok_or_else(malformed)?;
        value.push_str(prefix);
        if let Some(rest) = after.strip_prefix(quote) {
            value.push(quote);
            input = rest;
            continue;
        }
        let after = if trim { after.trim_start() } else { after };
        if after.is_empty() {
            return Ok((value, after));
        }
        return Ok((value, after.strip_prefix(';').ok_or_else(malformed)?));
    }
}

fn parse_sqlserver_dsn(input: &str) -> Result<ImportedConnection> {
    let invalid =
        || Error::Invalid("请输入 SQL Server 单主机 TCP DSN，检查连接属性与 TLS 参数".into());
    if input.chars().any(char::is_control) {
        return Err(invalid());
    }
    let odbc = strip_odbc_prefix(input);
    let mut properties = odbc.unwrap_or(input);
    let mut server = None;
    let mut options = Vec::new();
    while !properties.trim_matches([';', ' ']).is_empty() {
        properties = properties.trim_start_matches([';', ' ']);
        let (key, input) = properties.split_once('=').ok_or_else(invalid)?;
        let (value, remaining) = dsn_property(input, odbc.is_some())?;
        properties = remaining;
        match key.trim().to_ascii_lowercase().as_str() {
            "server" | "data source" if server.is_none() => server = Some(value),
            "database" | "initial catalog" => options.push(("database", value)),
            "user id" | "uid" | "user" => options.push(("user", value)),
            "password" | "pwd" => options.push(("password", value)),
            "encrypt" => match value.to_ascii_lowercase().as_str() {
                "true" | "yes" | "mandatory" => options.push(("sslmode", "verify-full".into())),
                "disable" => options.push(("sslmode", "disable".into())),
                _ => return Err(invalid()),
            },
            "trustservercertificate" if value.eq_ignore_ascii_case("false") => {
                options.push(("trustServerCertificate", value));
            }
            "certificate" => options.push(("certificate", value)),
            _ => return Err(invalid()),
        }
    }
    let server = server.ok_or_else(invalid)?;
    let server = server
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("tcp:"))
        .map_or(server.as_str(), |_| &server[4..]);
    let (host, port) = server.split_once(',').unzip();
    let host = host.unwrap_or(server).trim();
    if host.is_empty()
        || host.contains(['/', '@', '\\', '?', '#', '%'])
        || (host.contains(':') && !(host.starts_with('[') && host.ends_with(']')))
    {
        return Err(invalid());
    }
    let mut uri = format!("sqlserver://{host}");
    if let Some(port) = port {
        let port = port.trim().parse::<u16>().map_err(|_| invalid())?;
        uri.push_str(&format!(":{port}"));
    }
    parse_jdbc_properties(&uri, Some(Driver::Sqlserver), options)
}

fn strip_odbc_prefix(input: &str) -> Option<&str> {
    input
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("odbc:"))
        .map(|_| &input[5..])
}

fn dsn_property(input: &str, odbc: bool) -> Result<(String, &str)> {
    let input = input.trim_start();
    match input.chars().next() {
        Some('{') if odbc => quoted_property(&input[1..], '}', true),
        Some(quote @ ('\'' | '"')) if !odbc => quoted_property(&input[1..], quote, true),
        _ => {
            let (value, remaining) = input.split_once(';').unwrap_or((input, ""));
            Ok((value.trim_end().into(), remaining))
        }
    }
}

fn parse_relational_odbc(mut input: &str, driver: Driver) -> Result<ImportedConnection> {
    let invalid = || Error::Invalid("请输入单主机 ODBC 连接串，检查地址、认证和 TLS 参数".into());
    if input.chars().any(char::is_control) {
        return Err(invalid());
    }
    let mut fields = std::collections::BTreeMap::new();
    while !input.trim_matches([';', ' ']).is_empty() {
        let (key, value) = input
            .trim_start_matches([';', ' '])
            .split_once('=')
            .ok_or_else(invalid)?;
        let (value, rest) = dsn_property(value, true)?;
        let key = match (driver, key.trim().to_ascii_lowercase().as_str()) {
            (Driver::Postgres, "servername") | (Driver::Mysql | Driver::Mariadb, "server") => {
                "host"
            }
            (_, "port") => "port",
            (_, "database") | (Driver::Mysql, "db") => "database",
            (_, "uid") | (Driver::Mysql, "user") => "user",
            (_, "pwd" | "password") => "password",
            (Driver::Postgres, "sslmode") | (Driver::Mysql, "sslmode" | "ssl_mode") => "tls",
            (Driver::Mariadb, "sslverify") => "tls",
            (Driver::Mysql, "ssl_ca") | (Driver::Mysql | Driver::Mariadb, "sslca") => "ca",
            (Driver::Postgres, "pqopt") => "pqopt",
            _ => return Err(invalid()),
        };
        if fields.insert(key, value).is_some() {
            return Err(invalid());
        }
        input = rest;
    }

    let host = fields.remove("host").ok_or_else(invalid)?;
    if host.contains([',', '%']) {
        return Err(invalid());
    }
    let host = if let Ok(address) = host.parse::<std::net::Ipv6Addr>() {
        Host::Ipv6(address)
    } else {
        Host::parse(&host).map_err(|_| invalid())?
    };
    let host = match host {
        Host::Domain(domain) if domain.is_empty() || domain.contains([',', '%']) => {
            return Err(invalid());
        }
        Host::Ipv6(address) => address.to_string(),
        host => host.to_string(),
    };
    let port = match fields.remove("port") {
        Some(port) => port.parse().map_err(|_| invalid())?,
        None => driver.adapter().default_port.expect("网络适配器应声明端口"),
    };
    let tls = match (
        driver,
        fields
            .remove("tls")
            .map(|value| value.to_ascii_lowercase())
            .as_deref(),
    ) {
        (_, None)
        | (Driver::Postgres, Some("verify-full"))
        | (Driver::Mysql, Some("verify_identity"))
        | (Driver::Mariadb, Some("1")) => TlsMode::Verified,
        (Driver::Postgres, Some("disable")) | (Driver::Mysql, Some("disabled")) => {
            TlsMode::Disabled
        }
        _ => return Err(invalid()),
    };
    let ca_file = if let Some(pqopt) = fields.remove("pqopt") {
        let mut options = postgres_dsn_fields(&pqopt)?;
        let ca = options.remove("sslrootcert").ok_or_else(invalid)?;
        if !options.is_empty() {
            return Err(invalid());
        }
        Some(PathBuf::from(ca))
    } else {
        fields.remove("ca").map(PathBuf::from)
    };
    if ca_file.is_some() && tls == TlsMode::Disabled {
        return Err(invalid());
    }
    let target = NetworkTarget {
        driver,
        host,
        port,
        database: match fields.remove("database") {
            Some(database) => database,
            None if driver == Driver::Mysql => String::new(),
            None => return Err(invalid()),
        },
        user: fields.remove("user").ok_or_else(invalid)?,
        tls,
        ca_file,
        ssh: None,
        influx: None,
        server_name: None,
        hive_transport: None,
        hive_http_path: None,
    };
    target.validate()?;
    Ok(ImportedConnection {
        target,
        password: fields.remove("password"),
    })
}

fn parse_gbase8s_dsn(input: &str) -> Result<ImportedConnection> {
    let invalid =
        || Error::Invalid("请输入 GBase 8s 单主机 SQLI DSN，检查主机、服务端口、实例和属性".into());
    if input.chars().any(char::is_control) {
        return Err(invalid());
    }
    let mut remaining = strip_odbc_prefix(input).unwrap_or(input);
    let mut properties = std::collections::BTreeMap::new();
    while !remaining.trim_matches([';', ' ']).is_empty() {
        let (key, input) = remaining
            .trim_start_matches([';', ' '])
            .split_once('=')
            .ok_or_else(invalid)?;
        let (value, rest) = dsn_property(input, true)?;
        let key = key.trim().to_ascii_lowercase();
        if properties.insert(key, value).is_some() {
            return Err(invalid());
        }
        remaining = rest;
    }
    let host = properties.remove("host").ok_or_else(invalid)?;
    if host.is_empty()
        || host.contains(['/', '@', '\\', '?', '#', '%', ','])
        || (host.contains(':') && !(host.starts_with('[') && host.ends_with(']')))
    {
        return Err(invalid());
    }
    let database = properties
        .remove("database")
        .filter(|name| !name.is_empty())
        .ok_or_else(invalid)?;
    let mut uri = format!("gbase8s://{host}");
    if let Some(port) = properties.remove("service") {
        let port = port.parse::<u16>().map_err(|_| invalid())?;
        uri.push_str(&format!(":{port}"));
    }
    uri.push('/');
    uri.extend(utf8_percent_encode(&database, NON_ALPHANUMERIC));
    let mut options = Vec::new();
    for (key, value) in properties {
        match key.as_str() {
            "server" => options.push(("server", value)),
            "uid" => options.push(("user", value)),
            "pwd" => options.push(("password", value)),
            "protocol" if value.eq_ignore_ascii_case("onsoctcp") => {}
            "client_locale" if value.eq_ignore_ascii_case("en_US.utf8") => {}
            "delimident" if value.eq_ignore_ascii_case("y") => {}
            _ => return Err(invalid()),
        }
    }
    parse_jdbc_properties(&uri, Some(Driver::Gbase8s), options)
}

fn parse_hive_jdbc(address: &str, expected: Option<Driver>) -> Result<ImportedConnection> {
    let (host, properties) = address.split_once(';').ok_or_else(malformed)?;
    if address.contains(['?', '#']) || host.contains('@') {
        return Err(malformed());
    }
    let mut options = Vec::new();
    let mut binary_transport = false;
    let mut no_sasl = false;
    for property in properties.trim_end_matches(';').split(';') {
        let (key, value) = property.split_once('=').ok_or_else(malformed)?;
        match (key, value) {
            ("user", _) => options.push(("user", value.into())),
            ("password", _) => options.push(("password", value.into())),
            ("transportMode", "http") => options.push(("transport", "http".into())),
            ("transportMode", "binary") if !binary_transport => binary_transport = true,
            ("auth", "noSasl") if !no_sasl => no_sasl = true,
            ("httpPath", value) if !value.is_empty() => {
                let path = if value.starts_with('/') {
                    value.into()
                } else {
                    format!("/{value}")
                };
                options.push(("http_path", path));
            }
            ("ssl", "true") => options.push(("sslmode", "verify-full".into())),
            ("ssl", "false") => options.push(("sslmode", "disable".into())),
            _ => return Err(unsupported_jdbc_property()),
        }
    }
    let http = options.iter().any(|(key, _)| *key == "transport");
    if http && (binary_transport || no_sasl) {
        return Err(unsupported_jdbc_property());
    }
    if !http && !no_sasl {
        options.push(("transport", "sasl_plain".into()));
    }
    let mut url = format!("hive2://{host}");
    if !host.contains('/') {
        url.push('/');
    }
    if url.ends_with('/') {
        url.push_str("default");
    }
    parse_jdbc_properties(&url, expected, options)
}

fn parse_jdbc_properties(
    base: &str,
    expected: Option<Driver>,
    properties: Vec<(&str, String)>,
) -> Result<ImportedConnection> {
    let mut uri = zeroize::Zeroizing::new(base.to_owned());
    for (index, (key, value)) in properties.into_iter().enumerate() {
        if value.chars().any(char::is_control) {
            return Err(malformed());
        }
        uri.push(if index == 0 { '?' } else { '&' });
        uri.push_str(key);
        uri.push('=');
        uri.extend(utf8_percent_encode(&value, NON_ALPHANUMERIC));
    }
    parse_uri_options(&uri, expected, true)
}

fn unsupported_jdbc_property() -> Error {
    Error::Invalid("JDBC 连接包含重复或尚未支持的属性".into())
}

fn parse_mysql_dsn(input: &str, driver: Driver) -> Result<ImportedConnection> {
    let invalid = || Error::Invalid("请输入单主机 TCP DSN 或连接 URI，检查地址和 TLS 参数".into());
    if input.chars().any(char::is_control) {
        return Err(invalid());
    }
    let (endpoint, suffix) = input.rsplit_once(")/").ok_or_else(invalid)?;
    let (credentials, address) = endpoint.rsplit_once("@tcp(").ok_or_else(invalid)?;
    if address.is_empty() || address.contains(['/', '@', '?', '#', '\\', ',', '(', ')']) {
        return Err(invalid());
    }
    let (database, tls) = match suffix.split_once('?') {
        None => (suffix, "VERIFY_IDENTITY"),
        Some((db, "tls=true")) => (db, "VERIFY_IDENTITY"),
        Some((db, "tls=false")) => (db, "DISABLED"),
        _ => return Err(invalid()),
    };
    if database.contains(['/', '#']) {
        return Err(invalid());
    }
    let (user, password) = credentials.split_once(':').unzip();
    let user = utf8_percent_encode(user.unwrap_or(credentials), NON_ALPHANUMERIC);
    let password =
        password.map(|value| format!(":{}", utf8_percent_encode(value, NON_ALPHANUMERIC)));
    let scheme = if driver == Driver::Mariadb {
        "mariadb"
    } else {
        "mysql"
    };
    parse_uri(
        &format!(
            "{scheme}://{user}{}@{address}/{database}?ssl-mode={tls}",
            password.as_deref().unwrap_or_default()
        ),
        Some(driver),
    )
}

fn parse_postgres_dsn(input: &str, driver: Driver) -> Result<ImportedConnection> {
    let invalid = || Error::Invalid("PostgreSQL DSN 格式无效或包含不支持的参数".into());
    let mut fields = postgres_dsn_fields(input)?;
    let tls = match fields.remove("sslmode").as_deref() {
        None | Some("verify-full") => TlsMode::Verified,
        Some("disable") => TlsMode::Disabled,
        _ => return Err(invalid()),
    };
    let ca_file = fields.remove("sslrootcert").map(PathBuf::from);
    if ca_file
        .as_ref()
        .is_some_and(|path| path.as_os_str().is_empty() || tls == TlsMode::Disabled)
    {
        return Err(invalid());
    }
    let port = match fields.remove("port") {
        Some(port) => port.parse().map_err(|_| invalid())?,
        None => driver.adapter().default_port.expect("网络适配器应声明端口"),
    };
    let target = NetworkTarget {
        driver,
        host: fields
            .remove("host")
            .filter(|host| !host.contains([',', '%', '\\']))
            .ok_or_else(invalid)?,
        port,
        database: fields.remove("dbname").ok_or_else(invalid)?,
        user: fields.remove("user").ok_or_else(invalid)?,
        tls,
        ca_file,
        ssh: None,
        influx: None,
        server_name: None,
        hive_transport: None,
        hive_http_path: None,
    };
    let password = fields.remove("password");
    if !fields.is_empty() {
        return Err(invalid());
    }
    target.validate()?;
    Ok(ImportedConnection { target, password })
}

fn postgres_dsn_fields(input: &str) -> Result<std::collections::HashMap<String, String>> {
    let invalid = || Error::Invalid("PostgreSQL DSN 格式无效或包含不支持的参数".into());
    let mut fields = std::collections::HashMap::new();
    let mut chars = input.chars().peekable();
    while let Some(first) = chars.next() {
        if first.is_ascii_whitespace() {
            continue;
        }
        let mut key = String::from(first);
        while let Some(&next) = chars.peek() {
            if next == '=' || next.is_ascii_whitespace() {
                break;
            }
            key.push(chars.next().expect("已检查下一字符"));
        }
        while chars.next_if(|ch| ch.is_ascii_whitespace()).is_some() {}
        if chars.next_if_eq(&'=').is_none() {
            return Err(invalid());
        }
        while chars.next_if(|ch| ch.is_ascii_whitespace()).is_some() {}
        let quoted = chars.next_if_eq(&'\'').is_some();
        let mut value = String::new();
        loop {
            match chars.peek().copied() {
                None if quoted => return Err(invalid()),
                None => break,
                Some(ch) if !quoted && ch.is_ascii_whitespace() => break,
                Some('\'') if quoted => {
                    chars.next();
                    if chars.peek().is_some_and(|ch| !ch.is_ascii_whitespace()) {
                        return Err(invalid());
                    }
                    break;
                }
                Some(ch) => {
                    chars.next();
                    value.push(if ch == '\\' {
                        chars.next().ok_or_else(invalid)?
                    } else {
                        ch
                    });
                }
            }
        }
        if value.contains('\0') || fields.insert(key, value).is_some() {
            return Err(invalid());
        }
    }
    Ok(fields)
}

pub fn parse_network_uri(input: &str) -> Result<ImportedConnection> {
    parse_uri(input, None)
}

fn parse_uri(input: &str, expected: Option<Driver>) -> Result<ImportedConnection> {
    parse_uri_options(input, expected, false)
}

fn parse_uri_options(
    input: &str,
    expected: Option<Driver>,
    jdbc: bool,
) -> Result<ImportedConnection> {
    let input = input.trim();
    if input.chars().any(char::is_control) {
        return Err(malformed());
    }
    let uri = Url::parse(input).map_err(|_| malformed())?;
    let http_tls = match uri.scheme() {
        "http" => Some(TlsMode::Disabled),
        "https" => Some(TlsMode::Verified),
        _ => None,
    };
    let scheme_driver = match uri.scheme() {
        "http" | "https" => expected
            .filter(|driver| driver.protocol() == SqlProtocol::Http)
            .ok_or_else(|| Error::Invalid("请先选择使用 HTTP 地址的数据源".into()))?,
        "postgres" | "postgresql" => Driver::Postgres,
        "timescale" | "timescaledb" => Driver::Timescaledb,
        "mysql" => Driver::Mysql,
        "mariadb" => Driver::Mariadb,
        "tidb" => Driver::Tidb,
        "kingbase" => Driver::Kingbase,
        "highgo" => Driver::Highgo,
        "vastbase" => Driver::Vastbase,
        "opengauss" => Driver::Opengauss,
        "goldendb" => Driver::Goldendb,
        "oceanbase" => Driver::Oceanbase,
        "oceanbase+tns" => Driver::OceanbaseOracle,
        "yashandb" => Driver::Yashandb,
        "gbase8a" => Driver::Gbase8a,
        "diros" | "doris" => Driver::Diros,
        "starrocks" => Driver::Starrocks,
        "greptimedb" | "greptime" => Driver::Greptimedb,
        "sphinx" | "sphinxql" => Driver::Sphinx,
        "cockroachdb" | "cockroach" | "crdb" => Driver::Cockroachdb,
        "kwdb" | "kaiwudb" => Driver::Kwdb,
        "questdb" => Driver::Questdb,
        "trino" => Driver::Trino,
        "presto" => Driver::Presto,
        "clickhouse" => Driver::Clickhouse,
        "tdengine" | "taosrestful" => Driver::Tdengine,
        "influxdb" => Driver::Influxdb,
        "iotdb+rest" => Driver::Iotdb,
        "oracle" => Driver::Oracle,
        "sqlserver" | "mssql" => Driver::Sqlserver,
        "firebird" => Driver::Firebird,
        "firebirdsql" if jdbc => Driver::Firebird,
        "gaussdb" => Driver::Gaussdb,
        "gbase8c" => Driver::Gbase8c,
        "gbase8s" => Driver::Gbase8s,
        "hive" | "hive2" => Driver::Hive,
        "iris" => Driver::Iris,
        "cache" => Driver::Cache,
        "dm" | "dameng" => Driver::Dameng,
        _ => return Err(Error::Invalid("此连接 URI 协议尚未支持".into())),
    };
    let driver = match (scheme_driver, expected) {
        (Driver::Postgres, Some(driver)) if driver.uses_postgres() => driver,
        (Driver::Postgres, Some(driver)) if driver.uses_gauss() => driver,
        (Driver::Mysql, Some(driver)) if driver.uses_mysql() && driver != Driver::Mariadb => driver,
        (Driver::Oracle, Some(driver)) if driver.uses_oracle() => driver,
        (actual, None) => actual,
        (actual, Some(expected)) if actual == expected => actual,
        _ => return Err(Error::Invalid("连接 URI 与所选驱动不匹配".into())),
    };
    if uri.fragment().is_some() || (http_tls.is_some() && input.contains('\\')) {
        return Err(malformed());
    }
    let host = match uri.host().ok_or_else(malformed)? {
        Host::Ipv6(address) => address.to_string(),
        Host::Ipv4(address) => address.to_string(),
        Host::Domain(domain) if !domain.contains([',', '%']) => domain.to_owned(),
        Host::Domain(_) => return Err(malformed()),
    };
    // URL 解析器会折叠点号路径，数据库名称需要保留原值。
    let (_, address) = input.split_once("://").ok_or_else(malformed)?;
    if http_tls.is_some() && address.starts_with('/') {
        return Err(malformed());
    }
    let address = address.split('?').next().ok_or_else(malformed)?;
    let path_database = address
        .split_once('/')
        .map(|(_, path)| path)
        .filter(|path| !path.is_empty());
    let database = match path_database {
        Some(database) => database,
        None if driver == Driver::Sphinx => "default",
        None if matches!(driver, Driver::Dameng | Driver::Mysql) => "",
        None if driver == Driver::Sqlserver => "master",
        _ => return Err(malformed()),
    };
    if database.contains('/') && !(jdbc && driver == Driver::Firebird) {
        return Err(malformed());
    }
    let mut tls = None;
    let mut ca_file = None;
    let mut influx_version = None;
    let mut organization = None;
    let mut token = None;
    let mut schema = None;
    let mut server_name = None;
    let mut hive_transport = None;
    let mut hive_http_path = None;
    let mut sqlserver_database = None;
    let mut sqlserver_trust = false;
    let mut user = (!uri.username().is_empty())
        .then(|| decode(uri.username()))
        .transpose()?;
    let mut password = uri.password().map(decode).transpose()?;
    for pair in uri
        .query()
        .filter(|query| !query.is_empty())
        .into_iter()
        .flat_map(|query| query.split('&'))
    {
        let (name, value) = pair.split_once('=').ok_or_else(malformed)?;
        let value = decode(&value.replace('+', " "))?;
        if driver == Driver::Sqlserver {
            match decode(name)?.to_ascii_lowercase().as_str() {
                "database" | "databasename"
                    if path_database.is_none()
                        && sqlserver_database.is_none()
                        && !value.is_empty() =>
                {
                    sqlserver_database = Some(value);
                    continue;
                }
                "encrypt"
                    if tls.is_none()
                        && matches!(
                            value.to_ascii_lowercase().as_str(),
                            "true" | "false" | "disable"
                        ) =>
                {
                    tls = Some(if value.eq_ignore_ascii_case("true") {
                        TlsMode::Verified
                    } else {
                        TlsMode::Disabled
                    });
                    continue;
                }
                "trustservercertificate"
                    if !sqlserver_trust && value.eq_ignore_ascii_case("false") =>
                {
                    sqlserver_trust = true;
                    continue;
                }
                "certificate" if ca_file.is_none() && !value.is_empty() => {
                    ca_file = Some(PathBuf::from(value));
                    continue;
                }
                _ => {}
            }
        }
        if jdbc {
            match name {
                "user" if user.is_none() => {
                    user = Some(value);
                    continue;
                }
                "password" if password.is_none() => {
                    password = Some(value);
                    continue;
                }
                _ => {}
            }
        }
        if driver == Driver::Hive {
            match (name, value.as_str()) {
                ("transport", "sasl_plain" | "http") if hive_transport.is_none() => {
                    hive_transport = Some(if value == "http" {
                        HiveTransport::Http
                    } else {
                        HiveTransport::SaslPlain
                    });
                    continue;
                }
                ("http_path", _) if hive_http_path.is_none() => {
                    hive_http_path = Some(value);
                    continue;
                }
                _ => {}
            }
        }
        if driver == Driver::Gbase8s && name == "server" && server_name.is_none() {
            server_name = Some(value);
            continue;
        }
        if driver == Driver::Dameng && name == "schema" {
            if schema.is_some()
                || address
                    .split_once('/')
                    .is_some_and(|(_, path)| !path.is_empty())
            {
                return Err(malformed());
            }
            schema = Some(value);
            continue;
        }
        if driver == Driver::Influxdb {
            match (name, value.as_str()) {
                ("version", "1" | "2" | "3") if influx_version.is_none() => {
                    influx_version = Some(match value.as_str() {
                        "1" => InfluxVersion::V1,
                        "2" => InfluxVersion::V2,
                        _ => InfluxVersion::V3,
                    });
                    continue;
                }
                ("org", _) if organization.is_none() && !value.trim().is_empty() => {
                    organization = Some(value);
                    continue;
                }
                ("token", _) if token.is_none() && !value.is_empty() => {
                    token = Some(value);
                    continue;
                }
                _ => {}
            }
        }
        // 将 JDBC 驱动的原生选项归一到同一套 TLS 校验和重复参数检查。
        let (name, tls_value) = match (driver, jdbc, name, value.as_str()) {
            (Driver::Postgres, true, "ssl", value) if value.eq_ignore_ascii_case("true") => {
                ("sslmode", "verify-full")
            }
            (Driver::Mysql, true, "sslMode", value) if value.eq_ignore_ascii_case("DISABLED") => {
                ("ssl-mode", "DISABLED")
            }
            (Driver::Mysql, true, "sslMode", value)
                if value.eq_ignore_ascii_case("VERIFY_IDENTITY") =>
            {
                ("ssl-mode", "VERIFY_IDENTITY")
            }
            (Driver::Mariadb, true, "sslMode", "disable") => ("ssl-mode", "DISABLED"),
            (Driver::Mariadb, true, "sslMode", "verify-full") => ("ssl-mode", "VERIFY_IDENTITY"),
            _ => (name, value.as_str()),
        };
        match (driver.protocol(), name, tls_value) {
            (
                SqlProtocol::Postgres
                | SqlProtocol::Oracle
                | SqlProtocol::Http
                | SqlProtocol::Native,
                "sslmode",
                "disable",
            )
            | (SqlProtocol::Mysql, "ssl-mode", "DISABLED")
                if tls.is_none() =>
            {
                tls = Some(TlsMode::Disabled)
            }
            (
                SqlProtocol::Postgres
                | SqlProtocol::Oracle
                | SqlProtocol::Http
                | SqlProtocol::Native,
                "sslmode",
                "verify-full",
            )
            | (SqlProtocol::Mysql, "ssl-mode", "VERIFY_IDENTITY")
                if tls.is_none() =>
            {
                tls = Some(TlsMode::Verified);
            }
            (
                SqlProtocol::Postgres
                | SqlProtocol::Oracle
                | SqlProtocol::Http
                | SqlProtocol::Native,
                "sslrootcert",
                _,
            )
            | (SqlProtocol::Mysql, "ssl-ca", _)
                if ca_file.is_none() && !value.is_empty() =>
            {
                ca_file = Some(PathBuf::from(value));
            }
            _ => return Err(Error::Invalid("连接 URI 包含重复或尚未支持的参数".into())),
        }
    }
    if http_tls
        .zip(tls)
        .is_some_and(|(scheme, option)| scheme != option)
    {
        return Err(Error::Invalid("HTTP 地址协议与 TLS 参数冲突".into()));
    }
    let tls = http_tls
        .or(tls)
        .unwrap_or(if driver.adapter().verified_tls {
            TlsMode::Verified
        } else {
            TlsMode::Disabled
        });
    if tls == TlsMode::Disabled && ca_file.is_some() {
        return Err(Error::Invalid("关闭 TLS 的连接无法使用 CA 证书".into()));
    }
    let target = NetworkTarget {
        driver,
        host,
        port: uri.port_or_known_default().unwrap_or_else(|| {
            if hive_transport == Some(HiveTransport::Http) {
                10001
            } else {
                driver.adapter().default_port.expect("网络适配器应声明端口")
            }
        }),
        database: match schema.or(sqlserver_database) {
            Some(schema) => schema,
            None if driver == Driver::Dameng && path_database.is_none() => {
                user.clone().unwrap_or_default()
            }
            None => decode(database)?,
        },
        user: user.unwrap_or_default(),
        tls,
        ca_file,
        ssh: None,
        server_name,
        hive_transport,
        hive_http_path,
        influx: influx_version.map(|version| InfluxOptions {
            version,
            organization: organization.clone().unwrap_or_default(),
        }),
    };
    if organization.is_some() && target.influx.is_none() {
        return Err(malformed());
    }
    target.validate()?;
    if token.is_some()
        && (password.is_some()
            || !matches!(influx_version, Some(InfluxVersion::V2 | InfluxVersion::V3)))
    {
        return Err(Error::Invalid(
            "Token 仅适用于 InfluxDB 2.x 或 3.x，凭据只能指定一次".into(),
        ));
    }
    let password = token.or(password);
    Ok(ImportedConnection { target, password })
}

pub(crate) fn decode(value: &str) -> Result<String> {
    for (index, byte) in value.bytes().enumerate() {
        if byte == b'%'
            && !value
                .as_bytes()
                .get(index + 1..index + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        {
            return Err(malformed());
        }
    }
    let value = percent_decode_str(value)
        .decode_utf8()
        .map_err(|_| malformed())?;
    if value.contains('\0') {
        return Err(malformed());
    }
    Ok(value.into_owned())
}

fn malformed() -> Error {
    Error::Invalid("连接 URI 格式无效，请检查主机、端口、数据库及转义字符".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_local_database_files_through_the_normal_profile_store() {
        let workspace = tempfile::tempdir().unwrap();
        let store_path = workspace.path().join("profiles.sqlite3");
        let store = crate::Store::open(store_path.clone()).unwrap();
        for (scheme, driver) in [
            ("sqlite", FileDriver::Sqlite),
            ("duckdb", FileDriver::Duckdb),
        ] {
            let path = workspace.path().join(format!("测试 #1.{scheme}"));
            match driver {
                FileDriver::Sqlite => drop(rusqlite::Connection::open(&path).unwrap()),
                FileDriver::Duckdb => crate::duck::initialize_file(&path).unwrap(),
            }
            let file_url = Url::from_file_path(&path).unwrap();
            let uri = file_url
                .as_str()
                .replacen("file:", &format!("{scheme}:"), 1);
            let imported = parse_custom_uri(&uri).unwrap();
            let value = serde_json::to_value(imported).unwrap();
            assert_eq!(value["kind"], "file");
            assert_eq!(value["driver"], scheme);
            assert_eq!(value["path"], path.to_str().unwrap());
            assert!(matches!(
                parse_custom(file_url.as_str(), Some(driver)),
                Ok(ImportedCustom::File { .. })
            ));
            let jdbc = format!("jdbc:{scheme}:{}", path.display());
            for address in [path.to_str().unwrap(), &jdbc] {
                let imported = parse_custom(address, Some(driver)).unwrap();
                assert_eq!(serde_json::to_value(imported).unwrap(), value);
            }
            if driver == FileDriver::Sqlite {
                let imported = parse_custom_uri(&format!("jdbc:sqlite:{file_url}")).unwrap();
                assert_eq!(serde_json::to_value(imported).unwrap(), value);
            }
            let ImportedCustom::File { driver, path } = parse_custom_uri(&jdbc).unwrap() else {
                panic!("应解析为文件数据库");
            };
            let input = crate::ProfileInput {
                name: scheme.into(),
                path,
                read_only: false,
                file_driver: driver,
            };
            store.test(&input).unwrap();
            let profile = store.save(None, input).unwrap();
            let reopened = crate::Store::open(store_path.clone())
                .unwrap()
                .get(&profile.id)
                .unwrap();
            assert_eq!(reopened.file_driver, driver);
            assert_eq!(reopened.path, profile.path);
        }
        for uri in [
            "sqlite://other-host/example.db",
            "sqlite:///test.db?mode=memory",
            "sqlite:///test%ZZ.db",
            "sqlite:///test%00.db",
            "sqlite:///test.db#fragment",
            "jdbc:sqlite::memory:",
            "jdbc:sqlite:file:relative.db",
            "jdbc:sqlite:file://host/other.db",
            "jdbc:sqlite:file:///test.db?mode=ro",
            "jdbc:duckdb:",
            "jdbc:duckdb:relative.db",
            "jdbc:duckdb://host/test.db",
            "jdbc:duckdb:/test.db;access_mode=read_only",
            "jdbc:duckdb:file:///test.db",
        ] {
            assert!(parse_custom_uri(uri).is_err(), "{uri}");
        }
        assert!(parse_custom("relative.db", Some(FileDriver::Sqlite)).is_err());
        assert!(parse_custom("sqlite:///test.db", Some(FileDriver::Duckdb)).is_err());
        assert!(parse_custom("jdbc:sqlite:/test.db", Some(FileDriver::Duckdb)).is_err());
    }

    #[test]
    fn mysql_can_connect_without_a_default_database() {
        for uri in [
            "mysql://root@localhost",
            "mysql://reader@localhost:3306/",
            "mysql://reader@localhost/?ssl-mode=DISABLED",
        ] {
            let target = parse_network_uri(uri).unwrap().target;
            assert!(target.mysql_server());
            assert!(target.validate().is_ok());
        }
        let mut target = parse_network_uri("mysql://reader@localhost/app")
            .unwrap()
            .target;
        assert!(!target.mysql_server());
        target.database = " ".into();
        assert!(target.validate().is_err());
        assert!(parse_network_uri("postgres://reader@localhost").is_err());
        assert!(parse_network_uri("mariadb://reader@localhost").is_err());
    }

    #[test]
    fn imports_http_sql_for_an_explicit_driver() {
        for (driver, database, query) in [
            (Driver::Trino, "memory", ""),
            (Driver::Presto, "memory", ""),
            (Driver::Clickhouse, "default", ""),
            (Driver::Tdengine, "metrics", ""),
            (
                Driver::Influxdb,
                "metrics",
                "?version=2&org=ops&token=test%2Ftoken",
            ),
            (Driver::Iotdb, "root.metrics", ""),
        ] {
            let auth = if driver == Driver::Influxdb {
                ""
            } else {
                "test:test%2Ftoken@"
            };
            let address = format!("{auth}[::1]/{database}{query}");
            for (scheme, port, tls) in [
                ("http", 80, TlsMode::Disabled),
                ("https", 443, TlsMode::Verified),
            ] {
                let imported =
                    parse_network_dsn(&format!("{scheme}://{address}"), Some(driver)).unwrap();
                assert_eq!(imported.target.driver, driver);
                assert_eq!(imported.target.host, "::1");
                assert_eq!(imported.target.database, database);
                assert_eq!(imported.target.port, port);
                assert_eq!(imported.target.tls, tls);
                assert_eq!(imported.password.as_deref(), Some("test/token"));
                assert!(
                    !serde_json::to_string(&imported.target)
                        .unwrap()
                        .contains("token")
                );
            }
        }
        let imported = parse_network_dsn(
            "https://user@localhost:8443/memory?sslmode=verify-full",
            Some(Driver::Trino),
        )
        .unwrap();
        assert_eq!(imported.target.port, 8443);
        for uri in [
            "https://user:fixture@localhost/memory?sslmode=disable",
            "http://user:fixture@localhost/memory?sslmode=verify-full",
            "http://user:fixture@localhost/memory?sslrootcert=ca.pem",
            "http://user:fixture@localhost/memory/default",
            "http://user:fixture@localhost/memory#fragment",
            "http:///user:fixture@localhost",
        ] {
            let error = parse_network_dsn(uri, Some(Driver::Trino)).err().unwrap();
            assert!(!error.to_string().contains("fixture"));
        }
        assert!(
            parse_network_dsn("https://user@localhost/memory", Some(Driver::Postgres)).is_err()
        );
    }

    #[test]
    fn imports_sqlserver_query_database_without_weakening_certificate_checks() {
        let uri = "sqlserver://team:a%2Bb@[::1]:1444?database=test+db&encrypt=true&trustServerCertificate=false";
        let ImportedCustom::Network(imported) = parse_custom_uri(uri).unwrap() else {
            panic!("应解析为网络数据源");
        };
        assert_eq!(imported.target.database, "test db");
        assert_eq!(imported.target.host, "::1");
        assert_eq!(imported.target.port, 1444);
        assert_eq!(imported.target.tls, TlsMode::Verified);
        assert_eq!(imported.password.as_deref(), Some("a+b"));
        let default = parse_network_uri("mssql://team@localhost").unwrap();
        assert_eq!(default.target.database, "master");
        for address in [
            "localhost/app?database=duplicate",
            "localhost?database=app&database=duplicate",
            "localhost?encrypt=true&sslmode=disable",
            "localhost?trustServerCertificate=true",
            "localhost?trustServerCertificate=false&trustservercertificate=false",
        ] {
            assert!(parse_network_uri(&format!("sqlserver://team@{address}")).is_err());
        }
    }

    #[test]
    fn multi_host_import_preserves_all_seeds_and_separates_credentials() {
        for (uri, endpoint) in [
            (
                "mongodb://user:fixture%2C%40@db:27018,[::1]/app?replicaSet=rs0&authSource=admin&tls=true",
                "mongodb://db:27018,[::1]?tls=true&authSource=admin&replicaSet=rs0",
            ),
            (
                "mongodb+srv://user:fixture%2C%40@cluster.example.test/app",
                "mongodb+srv://cluster.example.test?tls=true",
            ),
            (
                "kafkas://user:fixture%2C%40@host,[::1]:9093",
                "kafkas://host,[::1]:9093",
            ),
            (
                "zookeepers://user:fixture%2C%40@[::1],host:2182/team",
                "zookeepers://[::1],host:2182",
            ),
        ] {
            let ImportedCustom::Search(imported) = parse_custom_uri(uri).unwrap() else {
                panic!("应识别原生协议")
            };
            assert_eq!(imported.target.endpoint, endpoint);
            assert_eq!(imported.target.user, "user");
            assert_eq!(imported.api_key.as_deref(), Some("fixture,@"));
            let client = crate::meilisearch::SearchClient::new(
                &imported.target,
                imported.api_key.unwrap().into(),
                false,
            )
            .unwrap();
            if endpoint.starts_with("kafkas:") {
                assert_eq!(client.seed_addresses, "host:9092,[::1]:9093");
            } else if endpoint.starts_with("zookeepers:") {
                assert_eq!(client.seed_addresses, "[::1]:2281,host:2182");
                assert_eq!(imported.target.namespace, "/team");
            } else {
                assert_eq!(imported.target.database, "app");
            }
        }
        for uri in [
            "kafka://a:1,,b",
            "kafka://a:1,b:0",
            "kafka://a:1,b:",
            "kafka://a:1,b/topic",
            "kafka://a:1,second:fixture@b",
            "kafka://a%2Cb",
            "zookeeper://a,b/../admin",
            "zookeeper://a,b?bad=fixture",
            "zookeeper://a,https://b",
            "mongodb://a,b//db",
            "mongodb://a,b/app?replicaSet=rs0&replicaSet=rs1",
            "mongodb://a,b/app?tlsInsecure=true",
            "mongodb+srv://db.example.test:27017/app",
            "mongodb+srv://a,b/app",
            "mongodb+srv://db.example.test/app?tls=false",
            "mongodb+srv://127.0.0.1/app",
        ] {
            let error = parse_custom_uri(uri).err().expect("应拒绝含糊的地址或选项");
            assert!(!error.to_string().contains("fixture"));
        }
    }

    #[test]
    fn custom_uri_routes_by_scheme_and_keeps_credentials_out_of_targets() {
        for (uri, kind) in [
            ("rediss://acl:fixture%2Ftoken@[::1]:6380/4", "redis"),
            ("mqtts://user:fixture%2Ftoken@localhost:8883", "search"),
            ("pulsar+ssl://:fixture%2Ftoken@localhost:6651", "search"),
            (
                "dm://SYSDBA:fixture%2Ftoken@localhost?schema=APP",
                "network",
            ),
        ] {
            let imported = serde_json::to_value(parse_custom_uri(uri).unwrap()).unwrap();
            assert_eq!(imported["kind"], kind);
            assert!(!imported["target"].to_string().contains("fixture"));
        }
        let ImportedCustom::Redis { target, password } =
            parse_custom_uri("rediss://acl:fixture%2Ftoken@[::1]:6380/4").unwrap()
        else {
            panic!("应解析为 Redis")
        };
        assert_eq!(target.host, "::1");
        assert_eq!((target.port, target.database), (6380, 4));
        assert_eq!(target.tls, TlsMode::Verified);
        assert_eq!(password.as_deref(), Some("fixture/token"));
        assert!(parse_custom_uri("https://user:fixture@localhost").is_err());
        assert!(parse_custom_uri("redis://localhost/1/2").is_err());
    }

    #[test]
    fn dameng_uri_supports_schema_in_path_or_query() {
        for uri in [
            "dm://SYSDBA@localhost?schema=APP",
            "dameng://SYSDBA@localhost/APP",
        ] {
            let target = parse_network_dsn(uri, Some(Driver::Dameng)).unwrap().target;
            assert_eq!(target.database, "APP");
            assert_eq!(target.port, 5236);
            assert_eq!(target.tls, TlsMode::Disabled);
        }
        let target = parse_network_uri("dm://SYSDBA@localhost").unwrap().target;
        assert_eq!(target.database, "SYSDBA");
        assert!(parse_network_uri("dm://SYSDBA@localhost/APP?schema=OTHER").is_err());
        assert!(parse_network_uri("dm://SYSDBA@localhost/APP?sslmode=verify-full").is_err());
        assert!(parse_network_dsn("dm://SYSDBA@localhost/APP", Some(Driver::Oracle)).is_err());
    }

    #[test]
    fn oceanbase_tns_keeps_the_tenant_protocol_on_import() {
        for (uri, expected) in [
            ("oceanbase+tns://team@localhost:2883/tenant", None),
            (
                "jdbc:oracle:thin:@//localhost:2883/tenant?user=team",
                Some(Driver::OceanbaseOracle),
            ),
        ] {
            let target = parse_network_dsn(uri, expected).unwrap().target;
            assert_eq!(target.driver, Driver::OceanbaseOracle);
            assert_eq!((target.port, target.database.as_str()), (2883, "tenant"));
            assert_eq!(target.user, "team");
            assert!(target.driver.uses_oracle());
            assert!(!target.driver.adapter().agent_query);
        }
        assert!(
            parse_network_dsn(
                "oceanbase://team@localhost/tenant",
                Some(Driver::OceanbaseOracle),
            )
            .is_err()
        );
    }

    #[test]
    fn yashandb_uses_the_mysql_listener() {
        for input in [
            "yashandb://app@localhost/sales",
            "app@tcp(localhost)/sales?tls=false",
        ] {
            let target = parse_network_dsn(input, Some(Driver::Yashandb))
                .unwrap()
                .target;
            assert_eq!(target.driver, Driver::Yashandb);
            assert_eq!(target.port, 1690);
            assert_eq!(target.database, "sales");
        }
    }

    #[test]
    fn tidb_import_uses_its_default_port_and_preserves_explicit_ports() {
        for (input, port) in [
            ("tidb://user@localhost/db", 4000),
            ("mysql://user@localhost/db", 4000),
            ("mysql://user@localhost:3306/db", 3306),
            ("user@tcp(localhost)/db", 4000),
        ] {
            let target = parse_network_dsn(input, Some(Driver::Tidb)).unwrap().target;
            assert_eq!(target.driver, Driver::Tidb);
            assert_eq!(target.port, port);
        }
    }

    #[test]
    fn timescaledb_import_preserves_the_selected_driver() {
        for (input, expected) in [
            ("timescaledb://user@localhost/metrics", None),
            (
                "postgresql://user@localhost/metrics",
                Some(Driver::Timescaledb),
            ),
            (
                "host=localhost user=user dbname=metrics",
                Some(Driver::Timescaledb),
            ),
        ] {
            let target = parse_network_dsn(input, expected).unwrap().target;
            assert_eq!(target.driver, Driver::Timescaledb);
            assert_eq!(target.port, 5432);
            assert_eq!(target.database, "metrics");
            assert_eq!(target.tls, TlsMode::Verified);
        }
        assert!(
            parse_network_dsn(
                "timescaledb://user@localhost/metrics",
                Some(Driver::Postgres)
            )
            .is_err()
        );
    }

    #[test]
    fn custom_dsn_parses_quoted_values_and_rejects_mismatched_drivers() {
        let imported = parse_network_dsn(
            r"host=::1 port=55432 user='db team' dbname=fixture password='a\'b\\c d' sslmode=disable",
            Some(Driver::Postgres),
        ).unwrap();
        assert_eq!(imported.target.driver, Driver::Postgres);
        assert_eq!(imported.target.host, "::1");
        assert_eq!(imported.target.port, 55432);
        assert_eq!(imported.target.user, "db team");
        assert_eq!(imported.target.database, "fixture");
        assert_eq!(imported.target.tls, TlsMode::Disabled);
        assert_eq!(imported.password.as_deref(), Some(r"a'b\c d"));

        for dsn in [
            "mariadb://user:secret-fixture@localhost/db",
            "odbc://user:secret-fixture@localhost/db",
            "host=localhost user=test dbname=db password='secret-fixture",
            "host=localhost user=test dbname=db password=secret-fixture sslmode=disable sslmode=verify-full",
            "host=localhost user=test dbname=db password=secret-fixture service=unregistered",
        ] {
            let error = parse_network_dsn(dsn, Some(Driver::Postgres))
                .err()
                .unwrap();
            assert!(!error.to_string().contains("secret-fixture"));
        }
    }

    #[test]
    fn jdbc_urls_reuse_existing_adapters_without_loading_a_jdbc_driver() {
        for (uri, driver, database) in [
            (
                "jdbc:postgresql://[::1]/app?user=team&password=a%2Bb&ssl=True",
                Driver::Postgres,
                "app",
            ),
            (
                "jdbc:mysql://[::1]/app?user=team&password=a%2Bb&sslMode=verify_identity",
                Driver::Mysql,
                "app",
            ),
            (
                "jdbc:mariadb://[::1]/app?user=team&password=a%2Bb&sslMode=verify-full",
                Driver::Mariadb,
                "app",
            ),
            (
                "jdbc:clickhouse://[::1]/app?user=team&password=a%2Bb&sslmode=verify-full",
                Driver::Clickhouse,
                "app",
            ),
            (
                "jdbc:oracle:thin:@//[::1]/app?user=team&password=a%2Bb&sslmode=verify-full",
                Driver::Oracle,
                "app",
            ),
        ] {
            let ImportedCustom::Network(result) = parse_custom_uri(uri).unwrap() else {
                panic!("应解析为网络数据源");
            };
            assert_eq!(result.target.driver, driver);
            assert_eq!(result.target.host, "::1");
            assert_eq!(result.target.database, database);
            assert_eq!(result.target.user, "team");
            assert_eq!(result.target.tls, TlsMode::Verified);
            assert_eq!(result.password.as_deref(), Some("a+b"));
            assert!(
                !serde_json::to_string(&result.target)
                    .unwrap()
                    .contains("a+b")
            );
        }
        for uri in [
            "jdbc:postgresql://team@[::1]/app?user=other",
            "jdbc:postgresql://[::1]/app?user=team&password=a&password=b",
            "jdbc:postgresql://[::1]/app?user=team&sslmode=require",
            "jdbc:postgresql://[::1]/app?user=team&unknown=x",
        ] {
            assert!(parse_custom_uri(uri).is_err());
        }
        assert!(
            parse_network_dsn("jdbc:mysql://team@localhost/app", Some(Driver::Oracle)).is_err()
        );
    }

    #[test]
    fn jdbc_tls_aliases_reject_conflicting_or_weaker_options() {
        let mysql = "jdbc:mysql://team:fixture@localhost/app";
        let postgres = "jdbc:postgresql://team:fixture@localhost/app";
        let plain = parse_network_dsn(&format!("{mysql}?sslMode=DISABLED"), None).unwrap();
        assert_eq!(plain.target.tls, TlsMode::Disabled);

        for (uri, options) in [
            (postgres, "ssl=false"),
            (postgres, "ssl=true&sslmode=disable"),
            (postgres, "sslmode=verify-full&ssl=true"),
            (mysql, "sslMode=PREFERRED"),
            (mysql, "sslMode=REQUIRED"),
            (mysql, "sslMode=VERIFY_CA"),
            (mysql, "sslMode=VERIFY_IDENTITY&sslMode=DISABLED"),
            (mysql, "ssl-mode=VERIFY_IDENTITY&sslMode=DISABLED"),
            (mysql, "sslMode=DISABLED&ssl-ca=fixture.pem"),
            (mysql, "sslMode=VERIFY_IDENTITY&useSSL=false"),
            ("mysql://team:fixture@localhost/app", "sslMode=DISABLED"),
        ] {
            let error = parse_custom_uri(&format!("{uri}?{options}"))
                .err()
                .expect("应拒绝此 JDBC 选项组合");
            assert!(!error.to_string().contains("fixture"));
        }
    }

    #[test]
    fn maria_jdbc_rejects_weaker_or_conflicting_tls_options() {
        let base = "jdbc:mariadb://localhost/app?user=team";
        let plain = parse_network_dsn(&format!("{base}&sslMode=disable"), None).unwrap();
        assert_eq!(plain.target.tls, TlsMode::Disabled);
        for options in [
            "sslMode=trust",
            "sslMode=verify-ca",
            "sslMode=verify-full&sslMode=disable",
            "sslMode=verify-full&ssl-mode=DISABLED",
            "sslMode=disable&ssl-ca=fixture.pem",
        ] {
            assert!(parse_custom_uri(&format!("{base}&{options}")).is_err());
        }
        assert!(parse_custom_uri("jdbc:mysql://team@localhost/app?sslMode=verify-full").is_err());
    }

    #[test]
    fn imports_namespace_and_schema_from_native_jdbc_urls() {
        for (uri, driver, database, port) in [
            (
                "jdbc:IRIS://[::1]/USER?user=team&password=a%2Bb",
                Driver::Iris,
                "USER",
                1972,
            ),
            (
                "jdbc:Cache://[::1]/SAMPLES?user=team&password=a%2Bb",
                Driver::Cache,
                "SAMPLES",
                1972,
            ),
            (
                "jdbc:dm://[::1]?user=team&password=a%2Bb",
                Driver::Dameng,
                "team",
                5236,
            ),
            (
                "jdbc:dm://[::1]/APP?user=team&password=a%2Bb",
                Driver::Dameng,
                "APP",
                5236,
            ),
        ] {
            let ImportedCustom::Network(imported) = parse_custom_uri(uri).unwrap() else {
                panic!("应解析为网络数据源");
            };
            assert_eq!(imported.target.driver, driver);
            assert_eq!(imported.target.host, "::1");
            assert_eq!(imported.target.port, port);
            assert_eq!(imported.target.database, database);
            assert_eq!(imported.target.user, "team");
            assert_eq!(imported.password.as_deref(), Some("a+b"));
        }
        assert!(parse_custom_uri("jdbc:dm://localhost?password=secret").is_err());
    }

    #[test]
    fn imports_oracle_easy_connect_and_firebird_jaybird_addresses() {
        for (uri, driver, database, tls) in [
            (
                "jdbc:oracle:thin:@[::1]:1522/app?user=team",
                Driver::Oracle,
                "app",
                TlsMode::Verified,
            ),
            (
                "jdbc:oracle:thin:@tcp://[::1]:1522/app?user=team",
                Driver::Oracle,
                "app",
                TlsMode::Disabled,
            ),
            (
                "jdbc:oracle:thin:@tcps://[::1]:1522/app?user=team",
                Driver::Oracle,
                "app",
                TlsMode::Verified,
            ),
            (
                "jdbc:firebirdsql://[::1]:3050//var/lib/example.fdb?user=team",
                Driver::Firebird,
                "/var/lib/example.fdb",
                TlsMode::Disabled,
            ),
            (
                "jdbc:firebirdsql://[::1]:3050/c:/example.fdb?user=team",
                Driver::Firebird,
                "c:/example.fdb",
                TlsMode::Disabled,
            ),
        ] {
            let imported = parse_network_dsn(uri, Some(driver)).unwrap();
            assert_eq!(imported.target.driver, driver);
            assert_eq!(imported.target.host, "::1");
            assert_eq!(imported.target.database, database);
            assert_eq!(imported.target.tls, tls);
        }
        for uri in [
            "jdbc:oracle:thin:@tcps://localhost/app?user=team&sslmode=disable",
            "jdbc:oracle:thin:@//one,two/app?user=team",
            "jdbc:oracle:thin:@//one;two/app?user=team",
            "jdbc:oracle:thin:@ldap://localhost/app?user=team",
            "jdbc:firebirdsql:embedded:/data/db.fdb?user=team",
            "jdbc:firebirdsql://localhost/employee?user=team&authPlugins=Legacy_Auth",
        ] {
            assert!(parse_custom_uri(uri).is_err());
        }
    }

    #[test]
    fn imports_single_listener_oracle_descriptors() {
        let uri = concat!(
            "jdbc:oracle:thin:@(description = (address=(host=::1)(port=2883)(protocol=tcps)) ",
            "(connect_data=(service_name=tenant.example)))?user=team%40tenant&password=a%2Bb",
        );
        let connection = parse_network_dsn(uri, Some(Driver::OceanbaseOracle)).unwrap();
        assert_eq!(connection.target.driver, Driver::OceanbaseOracle);
        assert_eq!(connection.target.host, "::1");
        assert_eq!(connection.target.port, 2883);
        assert_eq!(connection.target.database, "tenant.example");
        assert_eq!(connection.target.tls, TlsMode::Verified);
        assert_eq!(connection.target.user, "team@tenant");
        assert_eq!(connection.password.as_deref(), Some("a+b"));
        let descriptor = uri.strip_prefix("jdbc:oracle:thin:@").unwrap();
        let wrapped = descriptor
            .replace("(address=", "(address_list=(address=")
            .replace("(protocol=tcps))", "(protocol=tcps)))");
        for input in [descriptor, wrapped.as_str()] {
            let ImportedCustom::Network(imported) = parse_custom_uri(input).unwrap() else {
                panic!("应解析为网络数据源");
            };
            assert_eq!(imported.target.driver, Driver::Oracle);
            assert_eq!(imported.target.host, "::1");
            assert_eq!(imported.target.tls, TlsMode::Verified);
            assert_eq!(imported.password.as_deref(), Some("a+b"));
            assert!(parse_network_dsn(input, Some(Driver::Mysql)).is_err());
        }
        assert!(
            parse_custom_uri(&wrapped.replace(
                "(protocol=tcps)))",
                "(protocol=tcps))(address=(host=other)) )"
            ))
            .is_err()
        );
        assert!(parse_network_dsn(uri, Some(Driver::Mysql)).is_err());
        for (from, to) in [
            ("(host=::1)", "(host=[::1)"),
            ("(host=::1)", "(host=example.test@other.test)"),
            ("(port=2883)", "(port=0)"),
            ("(protocol=tcps)", "(protocol=tcps)(protocol=tcp)"),
            ("service_name", "sid"),
            ("(connect_data=", "(retry_count=2)(connect_data="),
            ("a%2Bb", "a%2Bb&sslmode=disable"),
        ] {
            let error = parse_custom_uri(&uri.replace(from, to)).err().unwrap();
            assert!(!error.to_string().contains("a%2Bb"));
        }
        let ImportedCustom::Network(connection) =
            parse_custom_uri(&uri.replace("host=::1", "host=[::1]")).unwrap()
        else {
            panic!("应解析为网络数据源");
        };
        assert_eq!(connection.target.driver, Driver::Oracle);
        assert_eq!(connection.target.host, "::1");
    }

    #[test]
    fn imports_sqlserver_jdbc_properties_and_preserves_literal_values() {
        let uri = "jdbc:sqlserver://[::1]:1444;databaseName={a/b};user=team;password={a;b}}+%};encrypt=true;";
        let ImportedCustom::Network(result) = parse_custom_uri(uri).unwrap() else {
            panic!("应解析为网络数据源");
        };
        assert_eq!(result.target.driver, Driver::Sqlserver);
        assert_eq!(result.target.host, "::1");
        assert_eq!(result.target.port, 1444);
        assert_eq!(result.target.database, "a/b");
        assert_eq!(result.target.user, "team");
        assert_eq!(result.target.tls, TlsMode::Verified);
        assert_eq!(result.password.as_deref(), Some("a;b}+%"));
        for tail in [
            "user=duplicate",
            "database=other",
            "encrypt=false",
            "trustServerCertificate=true",
            "unknown={example}",
        ] {
            let error = parse_custom_uri(&format!("{uri}{tail}")).err().unwrap();
            assert!(!error.to_string().contains("a;b"));
        }
        assert!(parse_network_dsn(uri, Some(Driver::Postgres)).is_err());
        assert!(
            parse_custom_uri(
                "jdbc:sqlserver://localhost;databaseName=app;user=team;password={unclosed"
            )
            .is_err()
        );
        assert!(parse_custom_uri("jdbc:sqlserver://localhost/app?user=team&password=a;b").is_ok());
    }

    #[test]
    fn imports_sqlserver_ado_and_odbc_tcp_dsn() {
        for dsn in [
            r#"Data Source=TCP:[::1],1444;Initial Catalog="a/b";User ID=team;Password=' a;''b} ';Encrypt=Mandatory;TrustServerCertificate=False"#,
            "ODBC:Server=tcp:[::1],1444;Database=a/b;UID=team;PWD={ a;'b}} };Encrypt=yes",
        ] {
            let imported = parse_network_dsn(dsn, Some(Driver::Sqlserver)).unwrap();
            assert_eq!(imported.target.driver, Driver::Sqlserver);
            assert_eq!(imported.target.host, "::1");
            assert_eq!(imported.target.port, 1444);
            assert_eq!(imported.target.database, "a/b");
            assert_eq!(imported.target.user, "team");
            assert_eq!(imported.target.tls, TlsMode::Verified);
            assert_eq!(imported.password.as_deref(), Some(" a;'b} "));
            assert!(
                !serde_json::to_string(&imported.target)
                    .unwrap()
                    .contains("a;'b}")
            );
            assert!(parse_network_dsn(dsn, Some(Driver::Postgres)).is_err());
        }
        let imported =
            parse_network_dsn("Server=localhost;UID=team", Some(Driver::Sqlserver)).unwrap();
        assert_eq!(imported.target.database, "master");
        assert_eq!(imported.target.port, 1433);
        assert_eq!(imported.target.tls, TlsMode::Verified);
        for extra in [
            "Server=other",
            "Database=app;Initial Catalog=other",
            "User ID=duplicate",
            "TrustServerCertificate=True",
            "Integrated Security=True",
            "Encrypt=Optional",
            "Driver={external}",
            "Password='unfinished",
            "Password='closed'junk",
        ] {
            let input = format!("Server=localhost;UID=team;PWD=fixture-secret;{extra}");
            let error = parse_network_dsn(&input, Some(Driver::Sqlserver))
                .err()
                .unwrap();
            assert!(!error.to_string().contains("fixture-secret"));
        }
        for server in [
            r"localhost\named",
            "127.0.0.1,0",
            "[::1]:1444",
            "localhost/path",
        ] {
            assert!(
                parse_network_dsn(
                    &format!("Server={server};UID=team"),
                    Some(Driver::Sqlserver)
                )
                .is_err()
            );
        }
    }

    #[test]
    fn relational_odbc_maps_literal_credentials_and_rejects_ambiguous_properties() {
        for (driver, host, tls_option, tls) in [
            (
                Driver::Postgres,
                "Servername=[::1]",
                "SSLmode=disable",
                TlsMode::Disabled,
            ),
            (
                Driver::Mysql,
                "Server=::1",
                "SSL_MODE=DISABLED",
                TlsMode::Disabled,
            ),
            (
                Driver::Mariadb,
                "Server=[::1]",
                "SSLVERIFY=1",
                TlsMode::Verified,
            ),
        ] {
            let dsn = format!(
                "ODBC:{host};Port=1234;Database={{db;name}};UID=team;PWD={{ a;b}}}}+% }};{tls_option}"
            );
            let imported = parse_network_dsn(&dsn, Some(driver)).unwrap();
            assert_eq!(imported.target.driver, driver);
            assert_eq!(imported.target.host, "::1");
            assert_eq!(imported.target.port, 1234);
            assert_eq!(imported.target.database, "db;name");
            assert_eq!(imported.target.tls, tls);
            assert_eq!(imported.password.as_deref(), Some(" a;b}+% "));
            assert!(parse_custom_uri(&dsn).is_err());
            for extra in [
                "Driver={external}",
                "DSN=external",
                "Password=duplicate",
                "Socket=/tmp/db.sock",
            ] {
                let error = parse_network_dsn(&format!("{dsn};{extra}"), Some(driver))
                    .err()
                    .unwrap();
                assert!(!error.to_string().contains("a;b}"));
            }
        }
        for (driver, settings) in [
            (Driver::Postgres, "Servername=localhost;SSLmode=require"),
            (Driver::Postgres, "Servername=first,second;SSLmode=disable"),
            (Driver::Postgres, "Servername=localhost;PQopt={host=other}"),
            (Driver::Mysql, "Server=localhost;SSL_MODE=VERIFY_CA"),
            (
                Driver::Mysql,
                "Server=localhost;SSL_MODE=DISABLED;SSLMODE=VERIFY_IDENTITY",
            ),
            (Driver::Mariadb, "Server=localhost;SSLVERIFY=0"),
        ] {
            let dsn = format!("odbc:Database=app;UID=team;{settings}");
            assert!(parse_network_dsn(&dsn, Some(driver)).is_err());
        }
    }

    #[test]
    fn imports_gbase8s_sqli_dsn() {
        let dsn = "odbc:HOST=[::1];SERVICE=19088;SERVER=gbase01;DATABASE=app;PROTOCOL=onsoctcp;UID=team;PWD={a;b}}+%};DELIMIDENT=y;CLIENT_LOCALE=en_US.utf8";
        let imported = parse_network_dsn(dsn, Some(Driver::Gbase8s)).unwrap();
        assert_eq!(imported.target.host, "::1");
        assert_eq!(imported.target.port, 19088);
        assert_eq!(imported.target.database, "app");
        assert_eq!(imported.target.server_name.as_deref(), Some("gbase01"));
        assert_eq!(imported.target.user, "team");
        assert_eq!(imported.target.tls, TlsMode::Disabled);
        assert_eq!(imported.password.as_deref(), Some("a;b}+%"));
        assert!(
            !serde_json::to_string(&imported.target)
                .unwrap()
                .contains("a;b}")
        );
        for extra in ["Host=other", "Driver={external}", "DB_LOCALE=other"] {
            let error = parse_network_dsn(&format!("{dsn};{extra}"), Some(Driver::Gbase8s))
                .err()
                .unwrap();
            assert!(!error.to_string().contains("a;b}"));
        }
        assert!(
            parse_network_dsn(
                "HOST=localhost;DATABASE=app;UID=team",
                Some(Driver::Gbase8s)
            )
            .is_err()
        );
        assert!(parse_network_dsn(dsn, Some(Driver::Sqlserver)).is_err());
    }

    #[test]
    fn maps_hiveserver2_jdbc_session_properties_to_native_transport() {
        for (properties, transport, port, path) in [
            (
                "transportMode=http;httpPath=team/cliservice",
                Some(HiveTransport::Http),
                10001,
                Some("/team/cliservice"),
            ),
            (
                "transportMode=binary",
                Some(HiveTransport::SaslPlain),
                10000,
                None,
            ),
            ("auth=noSasl", None, 10000, None),
        ] {
            let result = parse_network_dsn(
                &format!("jdbc:hive2://localhost/;{properties};user=team;ssl=false"),
                Some(Driver::Hive),
            )
            .unwrap();
            assert_eq!(result.target.database, "default");
            assert_eq!(result.target.port, port);
            assert_eq!(result.target.hive_transport, transport);
            assert_eq!(result.target.hive_http_path.as_deref(), path);
            assert_eq!(result.target.tls, TlsMode::Disabled);
        }
        for properties in [
            "transportMode=http;transportMode=binary",
            "transportMode=http;auth=noSasl",
            "transportMode=http;httpPath=//other",
            "auth=kerberos",
            "serviceDiscoveryMode=zooKeeper",
        ] {
            assert!(
                parse_custom_uri(&format!(
                    "jdbc:hive2://localhost/app;user=team;{properties}"
                ))
                .is_err()
            );
        }
    }

    #[test]
    fn custom_mysql_dsn_preserves_literal_credentials() {
        let target = parse_network_dsn(
            "user:p%20/@?://@tcp([::1]:3307)/test%20db?tls=false",
            Some(Driver::Mariadb),
        )
        .unwrap();
        assert_eq!(target.target.driver, Driver::Mariadb);
        assert_eq!(target.target.host, "::1");
        assert_eq!(target.target.port, 3307);
        assert_eq!(target.target.database, "test db");
        assert_eq!(target.target.tls, TlsMode::Disabled);
        assert_eq!(target.password.as_deref(), Some("p%20/@?://"));
        let rejected = parse_network_dsn(
            "user:fixture@tcp(localhost)/db?tls=skip-verify",
            Some(Driver::Mysql),
        );
        assert!(!rejected.err().unwrap().to_string().contains("fixture"));
    }

    #[test]
    fn decodes_connection_fields_and_defaults_to_verified_tls() {
        let imported =
            parse_network_uri("postgresql://data%40team:a%3A%2Fb@[::1]/test%20db").unwrap();
        assert_eq!(imported.target.driver, Driver::Postgres);
        assert_eq!(imported.target.host, "::1");
        assert_eq!(imported.target.port, 5432);
        assert_eq!(imported.target.database, "test db");
        assert_eq!(imported.target.user, "data@team");
        assert_eq!(imported.target.tls, TlsMode::Verified);
        assert_eq!(imported.password.as_deref(), Some("a:/b"));
        assert_eq!(
            parse_network_uri("mysql://user@localhost/..")
                .unwrap()
                .target
                .database,
            ".."
        );
        let mysql = parse_network_uri("mysql://user@localhost:3307/db?ssl-mode=DISABLED").unwrap();
        assert_eq!(mysql.target.port, 3307);
        assert_eq!(mysql.target.tls, TlsMode::Disabled);
        assert!(mysql.password.is_none());
        let mariadb =
            parse_network_uri("mariadb://user@localhost/db?ssl-mode=VERIFY_IDENTITY").unwrap();
        assert_eq!(mariadb.target.driver, Driver::Mariadb);
        assert_eq!(mariadb.target.port, 3306);
        assert_eq!(mariadb.target.tls, TlsMode::Verified);
    }

    #[test]
    fn rejects_ambiguous_targets_and_omits_uri_from_errors() {
        for uri in [
            "postgres://user:fixture%gg@localhost/db",
            "postgres://user:fixture@localhost,other/db",
            "postgres://user:fixture@localhost/db?sslmode=require",
            "postgres://user:fixture@localhost/db?sslmode=disable&sslmode=verify-full",
            "postgres://user:fixture@localhost/db?sslmode=disable&sslrootcert=fixture",
            "postgres://user:fixture@localhost/db?sslrootcert=%FF",
            "mysql://user:fixture@localhost/db#fixture",
        ] {
            let error = parse_network_uri(uri).err().expect("URI 应被拒绝");
            assert!(!error.to_string().contains("fixture"));
        }
    }
}
