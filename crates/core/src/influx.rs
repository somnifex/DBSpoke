use std::collections::{BTreeSet, HashMap};

use chrono::SecondsFormat;
use reqwest::{Client, Method, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    Error, InfluxOptions, InfluxVersion, NetworkCredentials, ObjectColumn, Result, TimeRange,
};

fn time_bounds(start: &str, stop: &str) -> Result<(String, String)> {
    let (start, stop) = crate::time_range::parse_bounds(start, stop)?;
    if start.timestamp_nanos_opt().is_none() || stop.timestamp_nanos_opt().is_none() {
        return Err(invalid("起止时间须为有效的纳秒时间戳"));
    }
    Ok((
        start.to_rfc3339_opts(SecondsFormat::AutoSi, true),
        stop.to_rfc3339_opts(SecondsFormat::AutoSi, true),
    ))
}

// Flux 目录默认只看最近 30 天，历史度量也需要出现在对象树中。
const FLUX_CATALOG_RANGE: &str =
    "start: 1677-09-21T00:12:43.145224194Z, stop: 2262-04-11T23:47:16.854775807Z";

pub(crate) fn measurements(options: &InfluxOptions, database: &str) -> String {
    match options.version {
        InfluxVersion::V1 => "SHOW MEASUREMENTS".into(),
        InfluxVersion::V2 => format!(
            "import \"influxdata/influxdb/schema\"\nschema.measurements(bucket: {}, {FLUX_CATALOG_RANGE})",
            flux_string(database)
        ),
        InfluxVersion::V3 => "SELECT table_name FROM information_schema.tables WHERE table_schema = 'iox' ORDER BY table_name".into(),
    }
}

pub(crate) fn agent_query_enabled(version: InfluxVersion) -> bool {
    version == InfluxVersion::V3
}

pub(crate) fn fields(
    options: &InfluxOptions,
    database: &str,
    table: &str,
) -> Vec<(String, Option<&'static str>)> {
    match options.version {
        InfluxVersion::V1 => {
            let table = influx_identifier(table);
            vec![
                (format!("SHOW TAG KEYS FROM {table}"), Some("tag")),
                (format!("SHOW FIELD KEYS FROM {table}"), None),
            ]
        }
        InfluxVersion::V2 => {
            let args = format!(
                "bucket: {}, measurement: {}, {FLUX_CATALOG_RANGE}",
                flux_string(database),
                flux_string(table)
            );
            let import = "import \"influxdata/influxdb/schema\"\n";
            vec![
                (
                    format!(
                        "{import}schema.measurementTagKeys({args}) |> filter(fn: (r) => not contains(value: r._value, set: [\"_start\", \"_stop\", \"_field\", \"_measurement\"]))"
                    ),
                    Some("tag"),
                ),
                (
                    format!("{import}schema.measurementFieldKeys({args})"),
                    Some("field"),
                ),
            ]
        }
        InfluxVersion::V3 => vec![(
            format!(
                "SELECT column_name, data_type FROM information_schema.columns WHERE table_schema = 'iox' AND table_name = '{}' ORDER BY ordinal_position",
                table.replace('\'', "''")
            ),
            None,
        )],
    }
}

pub(crate) fn preview(
    options: &InfluxOptions,
    database: &str,
    table: &str,
    columns: &[ObjectColumn],
    size: usize,
    offset: u32,
    range: Option<&TimeRange>,
) -> Result<String> {
    let bounds = range
        .map(|range| time_bounds(&range.start, &range.stop))
        .transpose()?;
    let sql_bounds = |literal: &str| match &bounds {
        Some((start, stop)) => {
            format!(" WHERE time >= {literal}'{start}' AND time < {literal}'{stop}'")
        }
        None => String::new(),
    };
    Ok(match options.version {
        InfluxVersion::V1 => format!(
            "SELECT * FROM {}{} ORDER BY time DESC LIMIT {size} OFFSET {offset}",
            influx_identifier(table),
            sql_bounds("")
        ),
        InfluxVersion::V2 => {
            // A Flux row is identified by its timestamp, field and complete tag set.
            let tags = columns
                .iter()
                .filter(|column| column.declared_type == "tag")
                .map(|column| column.name.as_str())
                .collect::<BTreeSet<_>>();
            let order = ["_time", "_field"]
                .into_iter()
                .chain(tags)
                .map(flux_string)
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                r#"from(bucket: {}) |> range({}) |> filter(fn: (r) => r._measurement == {}) |> drop(columns: ["_start", "_stop", "_measurement"]) |> map(fn: (r) => ({{r with _value: string(v: r._value)}})) |> group() |> sort(columns: [{order}], desc: true) |> limit(n: {size}, offset: {offset})"#,
                flux_string(database),
                bounds.as_ref().map_or_else(
                    || "start: -30d".to_owned(),
                    |(start, stop)| format!("start: {start}, stop: {stop}")
                ),
                flux_string(table)
            )
        }
        InfluxVersion::V3 => {
            let mut order = String::from("time DESC");
            for column in columns.iter().filter(|column| column.name != "time") {
                order.push_str(", ");
                order.push_str(&crate::grid::identifier(&column.name));
            }
            format!(
                "SELECT * FROM {}{} ORDER BY {order} LIMIT {size} OFFSET {offset}",
                crate::grid::identifier(table),
                sql_bounds("TIMESTAMP ")
            )
        }
    })
}

pub(crate) fn request(
    client: &Client,
    mut url: Url,
    target: (&str, &str),
    credentials: &NetworkCredentials,
    options: &InfluxOptions,
    query: &str,
    read_only: bool,
) -> Result<RequestBuilder> {
    let (database, user) = target;
    let query = query.trim_start();
    let secret = credentials.database.as_str();
    if options.version == InfluxVersion::V2 && secret.is_empty() {
        return Err(invalid("InfluxDB 2.x 需要 API Token"));
    }
    let request = if let Some(lines) = write_lines(query) {
        if read_only {
            return Err(invalid("只读连接无法写入 InfluxDB"));
        }
        if lines.trim().is_empty() {
            return Err(invalid("请输入要写入的 Line Protocol 数据"));
        }
        let (path, pairs) = match options.version {
            InfluxVersion::V1 => ("/write", vec![("db", database), ("precision", "ns")]),
            InfluxVersion::V2 => (
                "/api/v2/write",
                vec![
                    ("org", options.organization.as_str()),
                    ("bucket", database),
                    ("precision", "ns"),
                ],
            ),
            InfluxVersion::V3 => (
                "/api/v3/write_lp",
                vec![
                    ("db", database),
                    ("precision", "nanosecond"),
                    ("accept_partial", "false"),
                ],
            ),
        };
        url.set_path(path);
        client
            .post(url)
            .query(&pairs)
            .header("Content-Type", "text/plain; charset=utf-8")
            .body(lines.to_owned())
    } else if let Some(body) = command_body(query, ":delete-range") {
        if read_only {
            return Err(invalid("只读连接无法删除 InfluxDB 数据点"));
        }
        let scope: DeleteRange = serde_json::from_str(body)
            .map_err(|_| invalid("请输入度量（measurement）和 RFC 3339 起止时间（start、stop）"))?;
        if scope.measurement.trim().is_empty() || scope.measurement.chars().any(char::is_control) {
            return Err(invalid("度量名称无效"));
        }
        let (start, stop) = time_bounds(&scope.start, &scope.stop)?;
        let measurement = influx_identifier(&scope.measurement);
        match options.version {
            InfluxVersion::V1 => {
                url.set_path("/query");
                let statement = format!(
                    "DELETE FROM {measurement} WHERE time >= '{start}' AND time <= '{stop}'"
                );
                client
                    .post(url)
                    .query(&[("db", database), ("q", &statement)])
            }
            InfluxVersion::V2 => {
                url.set_path("/api/v2/delete");
                client
                    .post(url)
                    .query(&[("org", options.organization.as_str()), ("bucket", database)])
                    .json(&json!({"start": start, "stop": stop, "predicate": format!("_measurement={measurement}")}))
            }
            InfluxVersion::V3 => return Err(invalid("InfluxDB 3 Core 不支持按时间范围删除数据点")),
        }
    } else if let Some(body) = command_body(query, ":delete-measurement") {
        if read_only {
            return Err(invalid("只读连接无法删除 InfluxDB 度量"));
        }
        if options.version != InfluxVersion::V3 {
            return Err(invalid("删除整个度量命令仅适用于 InfluxDB 3 Core"));
        }
        let scope: DeleteMeasurement =
            serde_json::from_str(body).map_err(|_| invalid("请输入要删除的度量（measurement）"))?;
        if scope.measurement.trim().is_empty() || scope.measurement.chars().any(char::is_control) {
            return Err(invalid("度量名称无效"));
        }
        url.set_path("/api/v3/configure/table");
        client
            .delete(url)
            .query(&[("db", database), ("table", scope.measurement.as_str())])
    } else {
        match options.version {
            InfluxVersion::V1 => {
                url.set_path("/query");
                let method = if read_only { Method::GET } else { Method::POST };
                client
                    .request(method, url)
                    .query(&[("db", database), ("q", query)])
            }
            InfluxVersion::V2 => {
                url.set_path("/api/v2/query");
                client.post(url).query(&[("org", &options.organization)]).header("Accept", "text/csv").json(&json!({
                    "query": query, "type": "flux", "dialect": {"header": true, "annotations": ["datatype", "default"]}
                }))
            }
            InfluxVersion::V3 => {
                url.set_path("/api/v3/query_sql");
                client
                    .post(url)
                    .json(&json!({"db": database, "q": query, "format": "json"}))
            }
        }
    };
    Ok(match options.version {
        InfluxVersion::V1 if !user.is_empty() => request.basic_auth(user, Some(secret)),
        InfluxVersion::V2 => request.header("Authorization", format!("Token {secret}")),
        InfluxVersion::V3 if !secret.is_empty() => request.bearer_auth(secret),
        _ => request,
    })
}

type Rows = (Vec<String>, Vec<Vec<Value>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteRange {
    measurement: String,
    start: String,
    stop: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteMeasurement {
    measurement: String,
}

pub(crate) fn write_lines(query: &str) -> Option<&str> {
    command_body(query, ":write")
}

fn command_body<'a>(query: &'a str, command: &str) -> Option<&'a str> {
    if query.trim() == command {
        return Some("");
    }
    let (verb, lines) = query.trim_start().split_once('\n')?;
    (verb.trim_end() == command).then_some(lines)
}

pub(crate) fn decode(options: &InfluxOptions, query: &str, body: &[u8]) -> Result<Rows> {
    if write_lines(query).is_some()
        || (options.version == InfluxVersion::V2 && command_body(query, ":delete-range").is_some())
        || (options.version == InfluxVersion::V3
            && command_body(query, ":delete-measurement").is_some())
    {
        return Ok((Vec::new(), Vec::new()));
    }
    match options.version {
        InfluxVersion::V1 => {
            let response: InfluxQlResponse =
                serde_json::from_slice(body).map_err(|_| Error::ConnectionLost)?;
            if response.error.is_some()
                || response.results.iter().any(|result| result.error.is_some())
            {
                return Err(invalid("InfluxDB 拒绝执行 InfluxQL 请求"));
            }
            let mut documents = Vec::new();
            for series in response
                .results
                .into_iter()
                .flat_map(|result| result.series)
            {
                for row in series.values {
                    if row.len() != series.columns.len() {
                        return Err(Error::ConnectionLost);
                    }
                    let mut document: HashMap<_, _> =
                        series.columns.iter().cloned().zip(row).collect();
                    for (tag, value) in &series.tags {
                        document
                            .entry(tag.clone())
                            .or_insert_with(|| Value::String(value.clone()));
                    }
                    documents.push(document);
                }
            }
            let ordered = response_column_order(query);
            if !ordered.is_empty() {
                return project(
                    ordered.iter().map(|column| (*column).to_owned()).collect(),
                    documents,
                );
            }
            tabulate(documents)
        }
        InfluxVersion::V2 => decode_flux(body),
        InfluxVersion::V3 => {
            let documents = serde_json::from_slice(body).map_err(|_| Error::ConnectionLost)?;
            if query
                .starts_with("SELECT column_name, data_type FROM information_schema.columns WHERE ")
            {
                return project(vec!["column_name".into(), "data_type".into()], documents);
            }
            tabulate(documents)
        }
    }
}

fn response_column_order(query: &str) -> &[&str] {
    if query == "SHOW MEASUREMENTS" {
        &["name"]
    } else if query.starts_with("SHOW TAG KEYS FROM ") {
        &["tagKey"]
    } else if query.starts_with("SHOW FIELD KEYS FROM ") {
        &["fieldKey", "fieldType"]
    } else {
        &[]
    }
}

#[derive(Deserialize)]
struct InfluxQlResponse {
    error: Option<String>,
    #[serde(default)]
    results: Vec<InfluxQlResult>,
}

#[derive(Deserialize)]
struct InfluxQlResult {
    error: Option<String>,
    #[serde(default)]
    series: Vec<InfluxQlSeries>,
}

#[derive(Deserialize)]
struct InfluxQlSeries {
    columns: Vec<String>,
    values: Vec<Vec<Value>>,
    #[serde(default)]
    tags: HashMap<String, String>,
}

fn decode_flux(body: &[u8]) -> Result<Rows> {
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .from_reader(body);
    let mut header = csv::StringRecord::new();
    let mut types = csv::StringRecord::new();
    let mut defaults = csv::StringRecord::new();
    let mut columns = Vec::new();
    let mut documents = Vec::new();
    for row in reader.records() {
        let row = row.map_err(|_| Error::ConnectionLost)?;
        match row.get(0) {
            Some("#datatype") => {
                types = row;
                header.clear();
                defaults.clear();
            }
            Some("#default") => defaults = row,
            Some(annotation) if annotation.starts_with('#') => {}
            _ if header.is_empty() => {
                if row.iter().any(|name| name == "error")
                    && row.iter().any(|name| name == "reference")
                {
                    return Err(invalid("InfluxDB 拒绝执行 Flux 请求"));
                }
                for name in row
                    .iter()
                    .skip(1)
                    .filter(|name| !matches!(*name, "result" | "table" | ""))
                {
                    if !columns.iter().any(|column| column == name) {
                        columns.push(name.to_owned());
                    }
                }
                header = row;
            }
            _ => {
                if row.len() != header.len() {
                    return Err(Error::ConnectionLost);
                }
                let mut document = HashMap::new();
                for (index, name) in header.iter().enumerate().skip(1) {
                    let raw = row.get(index).unwrap_or_default();
                    let raw = if raw.is_empty() {
                        defaults.get(index).unwrap_or_default()
                    } else {
                        raw
                    };
                    let value = match types.get(index) {
                        Some("long" | "unsignedLong" | "double" | "boolean") => {
                            serde_json::from_str(raw).unwrap_or_else(|_| json!(raw))
                        }
                        _ => json!(raw),
                    };
                    document.insert(name.to_owned(), value);
                }
                documents.push(document);
            }
        }
    }
    project(columns, documents)
}

fn tabulate(documents: Vec<HashMap<String, Value>>) -> Result<Rows> {
    let columns: BTreeSet<_> = documents
        .iter()
        .flat_map(|row| row.keys().cloned())
        .collect();
    project(columns.into_iter().collect(), documents)
}

fn project(columns: Vec<String>, documents: Vec<HashMap<String, Value>>) -> Result<Rows> {
    if columns.len().saturating_mul(documents.len()) > 1_000_000 {
        return Err(invalid("InfluxDB 结果列与行的组合超过上限，请缩小查询范围"));
    }
    let rows = documents
        .into_iter()
        .map(|mut row| {
            columns
                .iter()
                .map(|column| row.remove(column).unwrap_or(Value::Null))
                .collect()
        })
        .collect();
    Ok((columns, rows))
}

fn influx_identifier(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

fn flux_string(value: &str) -> String {
    let mut quoted = String::from("\"");
    for character in value.chars() {
        match character {
            '$' => quoted.push_str("\\x24"),
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if c.is_ascii_control() => quoted.push_str(&format!("\\x{:02x}", c as u8)),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::{FLUX_CATALOG_RANGE, fields, measurements, preview};
    use crate::{InfluxOptions, InfluxVersion};

    fn options(version: InfluxVersion) -> InfluxOptions {
        InfluxOptions {
            version,
            organization: "dbspoke".into(),
        }
    }

    #[test]
    fn agent_queries_are_enabled_only_for_influxdb_v3() {
        use super::agent_query_enabled;

        assert!(!agent_query_enabled(InfluxVersion::V1));
        assert!(!agent_query_enabled(InfluxVersion::V2));
        assert!(agent_query_enabled(InfluxVersion::V3));
    }

    #[test]
    fn flux_schema_queries_use_unescaped_string_literals_and_real_newlines() {
        let options = options(InfluxVersion::V2);
        assert_eq!(
            measurements(&options, "bucket"),
            format!(
                "import \"influxdata/influxdb/schema\"\nschema.measurements(bucket: \"bucket\", {FLUX_CATALOG_RANGE})"
            )
        );
        let (field_query, _) = &fields(&options, "bucket", "cpu")[1];
        assert!(
            field_query
                .starts_with("import \"influxdata/influxdb/schema\"\nschema.measurementFieldKeys(")
        );
        assert!(field_query.contains("bucket: \"bucket\", measurement: \"cpu\""));
    }

    #[test]
    fn flux_preview_uses_valid_column_string_literals() {
        let tags = ["city", "_zone", "a\"b"].map(|name| crate::ObjectColumn {
            name: name.into(),
            declared_type: "tag".into(),
        });
        let query = preview(
            &options(InfluxVersion::V2),
            "bucket",
            "cpu",
            &tags,
            50,
            0,
            None,
        )
        .unwrap();
        assert!(query.contains("drop(columns: [\"_start\", \"_stop\", \"_measurement\"])"));
        assert!(query.contains(
            r#"sort(columns: ["_time", "_field", "_zone", "a\"b", "city"], desc: true)"#
        ));
    }
}
