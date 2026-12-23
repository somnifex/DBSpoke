use std::{
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use reqwest::{Client, Method, RequestBuilder, Url};
use serde::Deserialize;
use serde_json::Value;

use crate::agent::{FilterValue, PAGE_BYTES, RecordsPage, denied};
use crate::{
    Cell, Driver, Error, NetworkCredentials, NetworkTarget, ObjectColumn, QueryOutput, Result,
    ResultSet, RowBatch, SchemaObject, SqlCatalog, SqlCatalogField, TlsMode, grid, http_client,
    influx, iotdb, network, sqlite,
};

pub(crate) mod clickhouse_grid;

const RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const CANCEL_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) struct Session {
    client: Client,
    endpoint: Url,
    driver: Driver,
    database: String,
    user: String,
    schema: Option<String>,
    read_only: bool,
    influx: Option<crate::InfluxOptions>,
}

impl Session {
    pub(crate) fn new(target: &NetworkTarget, read_only: bool) -> Result<Self> {
        let mut endpoint = Url::parse("http://localhost/").expect("valid base URL");
        if target.tls == TlsMode::Verified {
            endpoint.set_scheme("https").expect("valid HTTPS scheme");
        }
        if let Ok(address) = target.host.parse::<std::net::IpAddr>() {
            endpoint
                .set_ip_host(address)
                .map_err(|_| invalid("HTTP 主机无效"))?;
        } else {
            endpoint
                .set_host(Some(&target.host))
                .map_err(|_| invalid("HTTP 主机无效"))?;
        }
        endpoint
            .set_port(Some(target.port))
            .map_err(|_| invalid("HTTP 端口无效"))?;
        Ok(Self {
            client: http_client::direct_client(target.ca_file.as_deref(), Duration::from_secs(60))?,
            endpoint,
            driver: target.driver,
            database: target.database.clone(),
            user: target.user.clone(),
            schema: None,
            read_only,
            influx: target.influx.clone(),
        })
    }

    pub(crate) fn set_schema(&mut self, schema: Option<&str>) {
        self.schema = schema.map(str::to_owned);
    }

    pub(crate) async fn test(&self, credentials: &NetworkCredentials) -> Result<()> {
        let sql = if let Some(options) = &self.influx {
            return self
                .catalog_query(credentials, &influx::measurements(options, &self.database))
                .await
                .map(|_| ());
        } else if self.driver == Driver::Iotdb {
            "SHOW VERSION"
        } else if self.driver == Driver::Tdengine {
            "SELECT SERVER_VERSION()"
        } else if matches!(self.driver, Driver::Trino | Driver::Presto) {
            // 分页中的检查也要取消服务端任务，给 DELETE 留出收尾时间。
            let stop = Arc::new(AtomicBool::new(false));
            let query = self.catalog_with_stop(credentials, "SELECT 1", Arc::clone(&stop));
            tokio::pin!(query);
            return tokio::select! {
                biased;
                result = &mut query => result.map(|_| ()),
                () = tokio::time::sleep(network::CHECK_TIMEOUT - CANCEL_TIMEOUT) => {
                    stop.store(true, std::sync::atomic::Ordering::Relaxed);
                    let _ = query.await;
                    Err(invalid("HTTP SQL 连接检查超时，请核对网络和服务状态"))
                }
            };
        } else {
            "SELECT version()"
        };
        self.catalog_query(credentials, sql).await.map(|_| ())
    }

    pub(crate) async fn schemas(&self, credentials: &NetworkCredentials) -> Result<Vec<String>> {
        if self.influx.is_some() {
            return Ok(vec![self.database.clone()]);
        }
        let query = match self.driver {
            Driver::Clickhouse | Driver::Tdengine | Driver::Iotdb => "SHOW DATABASES".into(),
            _ => format!("SHOW SCHEMAS FROM {}", grid::identifier(&self.database)),
        };
        let set = self.catalog_query(credentials, &query).await?;
        set.rows
            .into_iter()
            .map(|row| Ok(field(&row, 0)?.to_owned()))
            .collect()
    }

    pub(crate) async fn objects(
        &self,
        credentials: &NetworkCredentials,
        schema: &str,
    ) -> Result<Vec<SchemaObject>> {
        let (query, kind_column) = match self.driver {
            Driver::Influxdb => {
                self.check_influx_database(schema)?;
                (
                    influx::measurements(
                        self.influx.as_ref().expect("validated InfluxDB options"),
                        schema,
                    ),
                    false,
                )
            }
            Driver::Clickhouse => (
                format!(
                    "SELECT name, engine FROM system.tables WHERE database = {} ORDER BY name",
                    clickhouse_string(schema)
                ),
                true,
            ),
            Driver::Tdengine => (format!("SHOW {}.TABLES", self.quote(schema)), false),
            Driver::Iotdb => (format!("SHOW DEVICES {}.**", iotdb::path(schema)?), false),
            _ => (
                format!(
                    "SELECT table_name, table_type FROM {}.information_schema.tables WHERE table_schema = {} ORDER BY table_name",
                    grid::identifier(&self.database),
                    sql_string(schema)
                ),
                true,
            ),
        };
        let mut set = self.catalog_query(credentials, &query).await?;
        if self.driver == Driver::Tdengine {
            let stables = format!("SHOW {}.STABLES", self.quote(schema));
            set.rows
                .extend(self.catalog_query(credentials, &stables).await?.rows);
        }
        set.rows
            .into_iter()
            .map(|row| {
                let is_view = kind_column && field(&row, 1)?.to_ascii_lowercase().ends_with("view");
                Ok(SchemaObject {
                    name: field(&row, 0)?.to_owned(),
                    schema: Some(schema.into()),
                    kind: if is_view { "view" } else { "table" }.into(),
                })
            })
            .collect()
    }

    pub(crate) async fn columns(
        &self,
        credentials: &NetworkCredentials,
        schema: &str,
        table: &str,
    ) -> Result<Vec<ObjectColumn>> {
        if let Some(options) = &self.influx {
            self.check_influx_database(schema)?;
            let mut columns = Vec::new();
            for (sql, declared) in influx::fields(options, schema, table) {
                for row in self.catalog_query(credentials, &sql).await?.rows {
                    let name = field(&row, 0)?.to_owned();
                    let declared_type = if let Some(declared) = declared {
                        declared.to_owned()
                    } else {
                        field(&row, 1)?.to_owned()
                    };
                    columns.push(ObjectColumn {
                        name,
                        declared_type,
                    });
                }
            }
            if options.version != crate::InfluxVersion::V3 {
                columns.insert(
                    0,
                    ObjectColumn {
                        name: "time".into(),
                        declared_type: "timestamp".into(),
                    },
                );
            }
            return Ok(columns);
        }
        if self.driver == Driver::Iotdb {
            let sql = format!("SHOW TIMESERIES {}.*", iotdb::path(table)?);
            let set = self.catalog_query(credentials, &sql).await?;
            let kind = set
                .columns
                .iter()
                .position(|name| name.eq_ignore_ascii_case("datatype"));
            let mut columns = vec![ObjectColumn {
                name: "Time".into(),
                declared_type: "timestamp".into(),
            }];
            for row in set.rows {
                columns.push(ObjectColumn {
                    name: field(&row, 0)?.into(),
                    declared_type: kind
                        .map(|index| field(&row, index))
                        .transpose()?
                        .unwrap_or_default()
                        .into(),
                });
            }
            return Ok(columns);
        }
        let sql = format!("DESCRIBE {}", self.relation(schema, table));
        described_columns(self.catalog_query(credentials, &sql).await?)
    }

    pub(crate) async fn catalog(&self, credentials: &NetworkCredentials) -> Result<SqlCatalog> {
        if self.influx.is_some() || self.driver == Driver::Iotdb {
            // 时序字段通过对象树按需查询。
            return Ok(SqlCatalog {
                default_schema: Some(self.database.clone()),
                fields: Vec::new(),
            });
        }
        let (sql, default_schema) = match self.driver {
            Driver::Clickhouse => (
                format!(
                    "SELECT database, table, name FROM system.columns WHERE database = {} ORDER BY table, position",
                    clickhouse_string(&self.database)
                ),
                Some(self.database.clone()),
            ),
            Driver::Tdengine => (
                format!(
                    "SELECT db_name, table_name, col_name FROM information_schema.ins_columns WHERE db_name = {} ORDER BY table_name",
                    clickhouse_string(&self.database)
                ),
                Some(self.database.clone()),
            ),
            _ => (
                format!(
                    "SELECT table_schema, table_name, column_name FROM {}.information_schema.columns ORDER BY table_schema, table_name, ordinal_position",
                    grid::identifier(&self.database)
                ),
                None,
            ),
        };
        let fields = self
            .catalog_query(credentials, &sql)
            .await?
            .rows
            .into_iter()
            .map(|row| {
                Ok(SqlCatalogField {
                    schema: field(&row, 0)?.into(),
                    table: field(&row, 1)?.into(),
                    name: field(&row, 2)?.into(),
                })
            })
            .collect::<Result<_>>()?;
        Ok(SqlCatalog {
            default_schema,
            fields,
        })
    }

    pub(crate) async fn browse(
        &self,
        credentials: &NetworkCredentials,
        schema: &str,
        table: &str,
        offset: u32,
        time_range: Option<&crate::TimeRange>,
    ) -> Result<(Vec<(String, String)>, Vec<Vec<Cell>>, bool)> {
        let relation = self.relation(schema, table);
        let size = grid::PAGE_SIZE + 1;
        let mut described = None;
        let sql = match self.driver {
            Driver::Iotdb => {
                let device = iotdb::path(table)?;
                let bounds = if let Some(range) = time_range {
                    let (start, stop) = crate::time_range::parse_bounds(&range.start, &range.stop)?;
                    let settings = self.catalog_query(credentials, "SHOW VARIABLES").await?;
                    let precision = settings
                        .rows
                        .iter()
                        .find(|row| field(row, 0).is_ok_and(|name| name == "TimestampPrecision"))
                        .ok_or_else(|| invalid("IoTDB 未返回服务端时间精度"))?;
                    let (start, stop) =
                        crate::time_range::integer_bounds(start, stop, field(precision, 1)?)?;
                    format!(" WHERE time >= {start} AND time < {stop}")
                } else {
                    String::new()
                };
                format!(
                    "SELECT * FROM {device}{bounds} ORDER BY TIME DESC LIMIT {size} OFFSET {offset}"
                )
            }
            Driver::Influxdb => {
                self.check_influx_database(schema)?;
                let columns = self.columns(credentials, schema, table).await?;
                let query = influx::preview(
                    self.influx.as_ref().expect("validated InfluxDB options"),
                    schema,
                    table,
                    &columns,
                    size,
                    offset,
                    time_range,
                )?;
                described = Some(columns);
                query
            }
            Driver::Tdengine => {
                let metadata = self
                    .catalog_query(credentials, &format!("DESCRIBE {relation}"))
                    .await?;
                let time = metadata
                    .rows
                    .first()
                    .ok_or_else(|| invalid("TDengine 未返回主时间戳列"))?;
                let mut clauses = String::new();
                if field(time, 1)?.eq_ignore_ascii_case("timestamp") {
                    let time = self.quote(field(time, 0)?);
                    if let Some(range) = time_range {
                        let (start, stop) =
                            crate::time_range::parse_bounds(&range.start, &range.stop)?;
                        let databases = self.catalog_query(credentials, &format!(
                            "SELECT `precision` FROM information_schema.ins_databases WHERE name = {}",
                            clickhouse_string(schema),
                        )).await?;
                        let precision = databases
                            .rows
                            .first()
                            .ok_or_else(|| invalid("TDengine 未返回所选数据库的时间精度"))?;
                        let (start, stop) =
                            crate::time_range::integer_bounds(start, stop, field(precision, 0)?)?;
                        clauses = format!(" WHERE {time} >= {start} AND {time} < {stop}");
                    }
                    clauses.push_str(&format!(" ORDER BY {time} DESC"));
                    for row in metadata.rows.iter().skip(1) {
                        if let Some(Cell::Text(note)) = row.get(3)
                            && note.eq_ignore_ascii_case("COMPOSITE KEY")
                        {
                            clauses.push_str(", ");
                            clauses.push_str(&self.quote(field(row, 0)?));
                        }
                    }
                    if metadata.rows.iter().any(|row| {
                        matches!(row.get(3), Some(Cell::Text(note)) if note.eq_ignore_ascii_case("TAG"))
                    }) {
                        clauses.push_str(", TBNAME");
                    }
                } else if time_range.is_some() {
                    return Err(invalid("此 TDengine 对象没有主时间戳列"));
                }
                described = Some(described_columns(metadata)?);
                format!("SELECT * FROM {relation}{clauses} LIMIT {size} OFFSET {offset}")
            }
            Driver::Clickhouse => {
                format!(
                    "SELECT * FROM {relation} ORDER BY ALL LIMIT {size} OFFSET {offset} SETTINGS enable_order_by_all=1, use_query_cache=0"
                )
            }
            Driver::Presto | Driver::Trino => {
                let columns = self.columns(credentials, schema, table).await?;
                let order = grid::scalar_order(
                    columns
                        .iter()
                        .map(|column| (column.name.as_str(), column.declared_type.as_str())),
                    |name| self.quote(name),
                );
                described = Some(columns);
                let mut sql = format!("SELECT * FROM {relation}{order}");
                if offset > 0 {
                    sql.push_str(&format!(" OFFSET {offset}"));
                }
                format!("{sql} LIMIT {size}")
            }
            _ => return Err(invalid("HTTP SQL 驱动无效")),
        };
        let mut result = self.catalog_query(credentials, &sql).await?;
        let described: std::collections::HashMap<_, _> = match described {
            Some(columns) => columns,
            None => self.columns(credentials, schema, table).await?,
        }
        .into_iter()
        .map(|column| (column.name, column.declared_type))
        .collect();
        let columns = result
            .columns
            .into_iter()
            .map(|name| {
                let declared_type = described.get(&name).cloned().unwrap_or_default();
                (name, declared_type)
            })
            .collect();
        let mut remaining = grid::PAGE_BYTES;
        for (index, row) in result.rows.iter().enumerate() {
            if index == grid::PAGE_SIZE || row_size(row) > remaining {
                if index == 0 {
                    return Err(invalid("单行超过预览大小上限"));
                }
                result.rows.truncate(index);
                return Ok((columns, result.rows, true));
            }
            remaining -= row_size(row);
        }
        Ok((columns, result.rows, false))
    }

    pub(crate) async fn influx_agent_read(
        &self,
        credentials: &NetworkCredentials,
        scope: &crate::agent::ObjectGrant,
        columns: &[ObjectColumn],
        request: &crate::agent::RecordsRequest,
        offset: u32,
        limit: u32,
    ) -> Result<crate::agent::RecordsPage> {
        if !self.read_only
            || self.driver != Driver::Influxdb
            || self
                .influx
                .as_ref()
                .is_none_or(|options| options.version != crate::InfluxVersion::V3)
            || scope.schema.as_deref() != Some(self.database.as_str())
            || request.schema.as_deref() != Some(self.database.as_str())
            || request.object != scope.name
        {
            return Err(denied());
        }
        let column = |name: &str| {
            if scope.fields.iter().any(|field| field == name)
                && columns.iter().any(|field| field.name == name)
            {
                Ok(format!("src.{}", grid::identifier(name)))
            } else {
                Err(denied())
            }
        };
        let projection = request
            .fields
            .iter()
            .map(|name| column(name))
            .collect::<Result<Vec<_>>>()?;
        let mut params = serde_json::Map::new();
        let mut predicates = Vec::new();
        for (index, filter) in request.equals.iter().enumerate() {
            let field = column(&filter.field)?;
            let value = match &filter.value {
                FilterValue::Null => {
                    predicates.push(format!("{field} IS NULL"));
                    continue;
                }
                FilterValue::Integer(value) => serde_json::json!(
                    value
                        .parse::<i64>()
                        .map_err(|_| invalid("整数筛选值无效"))?
                ),
                FilterValue::Real(value) if value.is_finite() => serde_json::json!(value),
                FilterValue::Text(value) if value.len() <= 4096 => serde_json::json!(value),
                _ => return Err(invalid("筛选值无效或超过大小限制")),
            };
            let parameter = format!("p{index}");
            predicates.push(format!("{field} = ${parameter}"));
            params.insert(parameter, value);
        }
        let mut order = request
            .sort
            .iter()
            .map(|sort| {
                let direction = if sort.descending { "DESC" } else { "ASC" };
                Ok(format!("{} {direction}", column(&sort.field)?))
            })
            .collect::<Result<Vec<_>>>()?;
        order.extend(
            projection
                .iter()
                .zip(&request.fields)
                .filter(|(_, name)| !request.sort.iter().any(|sort| &sort.field == *name))
                .map(|(quoted, _)| format!("{quoted} ASC")),
        );
        let select = projection
            .iter()
            .enumerate()
            .map(|(index, field)| format!("{field} AS dbspoke_field_{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut sql = format!(
            "SELECT {select} FROM \"iox\".{} AS src",
            grid::identifier(&scope.name)
        );
        if !predicates.is_empty() {
            sql.push_str(&format!(" WHERE {}", predicates.join(" AND ")));
        }
        sql.push_str(&format!(
            " ORDER BY {} LIMIT {} OFFSET {offset}",
            order.join(", "),
            limit + 1
        ));

        let mut url = self.endpoint.clone();
        url.set_path("/api/v3/query_sql");
        let http = self.client.post(url).json(&serde_json::json!({
            "db": self.database, "q": sql, "format": "json", "params": params,
        }));
        let http = if credentials.database.is_empty() {
            http
        } else {
            http.bearer_auth(credentials.database.as_str())
        };
        let documents: Vec<serde_json::Map<String, Value>> =
            self.receive(http, &Arc::default()).await?;
        let mut rows = Vec::new();
        let mut remaining = PAGE_BYTES;
        let mut has_more = false;
        for mut document in documents {
            if rows.len() == limit as usize {
                has_more = true;
                break;
            }
            let row: Vec<_> = request
                .fields
                .iter()
                .enumerate()
                .map(|(index, _)| {
                    cell(
                        document
                            .remove(&format!("dbspoke_field_{index}"))
                            .unwrap_or(Value::Null),
                    )
                })
                .collect();
            let bytes = serde_json::to_vec(&row)?.len();
            if bytes > remaining {
                if rows.is_empty() {
                    return Err(invalid("单条记录超过 Agent 响应大小限制，请缩小字段范围"));
                }
                has_more = true;
                break;
            }
            remaining -= bytes;
            rows.push(row);
        }
        Ok(RecordsPage {
            fields: request.fields.clone(),
            rows,
            has_more,
            source_revision: None,
        })
    }

    async fn catalog_query(
        &self,
        credentials: &NetworkCredentials,
        sql: &str,
    ) -> Result<ResultSet> {
        self.catalog_with_stop(credentials, sql, Arc::new(AtomicBool::new(false)))
            .await
    }

    async fn catalog_with_stop(
        &self,
        credentials: &NetworkCredentials,
        sql: &str,
        stop: Arc<AtomicBool>,
    ) -> Result<ResultSet> {
        let mut remaining = sqlite::RESULT_BYTES;
        let result = self
            .query(
                credentials,
                sql,
                true,
                stop,
                &mut remaining,
                &mut |_, _, _| {},
            )
            .await?;
        if result.truncated {
            return Err(invalid("HTTP SQL 目录或预览超过结果上限"));
        }
        Ok(result)
    }

    pub(crate) async fn execute(
        &self,
        credentials: &NetworkCredentials,
        sql: &str,
        stop: Arc<AtomicBool>,
        output: &mut QueryOutput,
        batch: &mut RowBatch<'_>,
    ) -> Result<bool> {
        if self.read_only && self.driver != Driver::Clickhouse {
            return Err(invalid(
                "此只读连接目前仅支持目录和表预览，自由 SQL 需要服务器强制只读能力",
            ));
        }
        let mut remaining = sqlite::RESULT_BYTES;
        // Flux、行协议和 IoTDB 的 :exec 使用完整请求体。
        if matches!(self.driver, Driver::Influxdb | Driver::Iotdb) {
            let result = self
                .query(
                    credentials,
                    sql,
                    self.read_only,
                    stop,
                    &mut remaining,
                    batch,
                )
                .await?;
            output.results.push(result);
            return Ok(false);
        }
        let statements = crate::native_script::statements(self.driver, sql)?;
        output.completed_statements = Some(0);
        for (index, statement) in statements.into_iter().enumerate() {
            output.stopped_at_statement = Some(index + 1);
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(true);
            }
            let display = index < sqlite::RESULT_SETS;
            if !display {
                remaining = 0;
            }
            let result = self
                .query(
                    credentials,
                    statement,
                    self.read_only,
                    Arc::clone(&stop),
                    &mut remaining,
                    &mut |_, set, range| {
                        if display {
                            batch(index, set, range);
                        }
                    },
                )
                .await?;
            if display {
                output.results.push(result);
            } else {
                output.results_truncated = true;
            }
            output.completed_statements = Some(index + 1);
            output.stopped_at_statement = None;
        }
        Ok(false)
    }

    async fn query(
        &self,
        credentials: &NetworkCredentials,
        sql: &str,
        read_only: bool,
        stop: Arc<AtomicBool>,
        remaining: &mut usize,
        batch: &mut RowBatch<'_>,
    ) -> Result<ResultSet> {
        let mut url = self.endpoint.clone();
        let mut set = ResultSet {
            columns: Vec::new(),
            rows: Vec::new(),
            affected: None,
            truncated: false,
        };
        match self.driver {
            Driver::Iotdb => {
                let sql = sql.trim_start();
                let write = sql
                    .strip_prefix(":exec\n")
                    .or_else(|| sql.strip_prefix(":exec\r\n"));
                if write.is_some() && read_only {
                    return Err(invalid("只读连接无法写入 IoTDB"));
                }
                if write.is_some_and(|statement| statement.trim().is_empty()) {
                    return Err(invalid("请输入要执行的 IoTDB 写入语句"));
                }
                url.set_path(if write.is_some() {
                    "/rest/v2/nonQuery"
                } else {
                    "/rest/v2/query"
                });
                let request =
                    self.basic_request(Method::POST, url, credentials)
                        .json(&serde_json::json!({
                            "sql": write.unwrap_or(sql), "row_limit": sqlite::ROW_LIMIT,
                        }));
                let page: iotdb::Page = self.receive(request, &stop).await?;
                if let Some(code) = page.code.filter(|code| *code != 200) {
                    return Err(invalid(format!("IoTDB 拒绝请求（错误码 {code}）")));
                }
                if write.is_some() && page.code != Some(200) {
                    return Err(Error::ConnectionLost);
                }
                if write.is_none() {
                    let (columns, rows) = page.into_rows()?;
                    set.columns = columns;
                    append_rows(&mut set, remaining, rows, batch)?;
                }
            }
            Driver::Influxdb => {
                let options = self
                    .influx
                    .as_ref()
                    .ok_or_else(|| invalid("请选择 InfluxDB 主版本"))?;
                let request = influx::request(
                    &self.client,
                    url,
                    (&self.database, &self.user),
                    credentials,
                    options,
                    sql,
                    read_only,
                )?;
                let check_partial_write = matches!(
                    options.version,
                    crate::InfluxVersion::V1 | crate::InfluxVersion::V2
                ) && influx::write_lines(sql).is_some();
                let (body, _) = self
                    .receive_body(request, &stop, check_partial_write)
                    .await?;
                let (columns, rows) = influx::decode(options, sql, &body)?;
                set.columns = columns;
                append_rows(&mut set, remaining, rows, batch)?;
            }
            Driver::Presto | Driver::Trino => {
                url.set_path("/v1/statement");
                let mut request = self
                    .statement_request(Method::POST, url, credentials)
                    .header(self.protocol_header("Catalog"), &self.database)
                    .header("Content-Type", "text/plain; charset=utf-8")
                    .body(sql.to_owned());
                if let Some(schema) = &self.schema {
                    request = request.header(self.protocol_header("Schema"), schema);
                }
                if self.driver == Driver::Presto && read_only {
                    // Presto 默认关闭 OFFSET，目录与表格预览按请求启用。
                    request = request.header("X-Presto-Session", "offset_clause_enabled=true");
                }
                let mut page: StatementPage = self.receive(request, &stop).await?;
                loop {
                    if let Some(error) = page.error {
                        return Err(invalid(format!(
                            "服务器拒绝 SQL（错误码 {}）",
                            error.error_code
                        )));
                    }
                    let next = page
                        .next_uri
                        .as_deref()
                        .map(|uri| self.wait_uri(uri))
                        .transpose()
                        .map_err(|_| Error::ConnectionLost)?;
                    if set.columns.is_empty() {
                        set.columns = page.columns.into_iter().map(|column| column.name).collect();
                    }
                    if let Some(affected) = page.update_count {
                        set.affected = Some(affected);
                    }
                    if let Err(error) = append_rows(&mut set, remaining, page.data, batch) {
                        if let Some(url) = next {
                            self.cancel(url, credentials).await;
                        }
                        return Err(error);
                    }
                    let Some(url) = next else { break };
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        self.cancel(url, credentials).await;
                        return Err(Error::CancelUnconfirmed);
                    }
                    if set.truncated && read_only {
                        self.cancel(url, credentials).await;
                        break;
                    }
                    let request = self.statement_request(Method::GET, url.clone(), credentials);
                    page = match self.receive(request, &stop).await {
                        Ok(page) => page,
                        Err(error) => {
                            self.cancel(url, credentials).await;
                            return Err(error);
                        }
                    };
                }
            }
            Driver::Clickhouse => {
                let request = self.clickhouse_request(credentials, url, sql, read_only);
                let (body, _) = self.receive_body(request, &stop, false).await?;
                if !body.iter().all(u8::is_ascii_whitespace) {
                    let page: ClickHousePage =
                        serde_json::from_slice(&body).map_err(|_| Error::ConnectionLost)?;
                    set.columns = page.meta.into_iter().map(|column| column.name).collect();
                    append_rows(&mut set, remaining, page.data, batch)?;
                }
            }
            Driver::Tdengine => {
                url.path_segments_mut()
                    .expect("HTTP URL supports path segments")
                    .extend(["rest", "sql", &self.database]);
                let request = self
                    .basic_request(Method::POST, url, credentials)
                    .header("Content-Type", "text/plain; charset=utf-8")
                    .body(sql.to_owned());
                let page: TdPage = self.receive(request, &stop).await?;
                if page.code != 0 {
                    return Err(invalid(format!("服务器拒绝 SQL（错误码 {}）", page.code)));
                }
                set.columns = page
                    .column_meta
                    .into_iter()
                    .map(|(name, _, _)| name)
                    .collect();
                if set.columns.as_slice() == ["affected_rows"] {
                    set.affected = page
                        .data
                        .first()
                        .and_then(|row| row.first())
                        .and_then(Value::as_u64);
                }
                append_rows(&mut set, remaining, page.data, batch)?;
            }
            _ => return Err(invalid("HTTP SQL 驱动无效")),
        }
        Ok(set)
    }

    fn clickhouse_request(
        &self,
        credentials: &NetworkCredentials,
        mut url: Url,
        sql: &str,
        read_only: bool,
    ) -> RequestBuilder {
        url.query_pairs_mut()
            .append_pair("database", &self.database)
            .append_pair("default_format", "JSONCompact")
            .append_pair("wait_end_of_query", "1")
            .append_pair("output_format_json_quote_64bit_integers", "0")
            .append_pair("output_format_json_quote_decimals", "0");
        if read_only {
            url.query_pairs_mut().append_pair("readonly", "1");
        }
        self.basic_request(Method::POST, url, credentials)
            .body(sql.to_owned())
    }

    fn basic_request(
        &self,
        method: Method,
        url: Url,
        credentials: &NetworkCredentials,
    ) -> RequestBuilder {
        self.client
            .request(method, url)
            .basic_auth(&self.user, Some(credentials.database.as_str()))
    }

    fn protocol_header(&self, suffix: &str) -> String {
        let name = if self.driver == Driver::Trino {
            "Trino"
        } else {
            "Presto"
        };
        format!("X-{name}-{suffix}")
    }

    fn statement_request(
        &self,
        method: Method,
        url: Url,
        credentials: &NetworkCredentials,
    ) -> RequestBuilder {
        let request = if credentials.database.is_empty() {
            self.client.request(method, url)
        } else {
            self.basic_request(method, url, credentials)
        };
        request.header(self.protocol_header("User"), &self.user)
    }

    fn wait_uri(&self, uri: &str) -> Result<Url> {
        let url = self
            .endpoint
            .join(uri)
            .map_err(|_| invalid("SQL 分页地址无效"))?;
        if url.origin() != self.endpoint.origin()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || !url.path().starts_with("/v1/statement/")
        {
            return Err(invalid("SQL 分页地址超出所选连接"));
        }
        Ok(url)
    }

    async fn cancel(&self, url: Url, credentials: &NetworkCredentials) {
        let _ = self
            .statement_request(Method::DELETE, url, credentials)
            .timeout(CANCEL_TIMEOUT)
            .send()
            .await;
    }

    async fn receive<T: serde::de::DeserializeOwned>(
        &self,
        request: RequestBuilder,
        stop: &Arc<AtomicBool>,
    ) -> Result<T> {
        let (body, _) = self.receive_body(request, stop, false).await?;
        serde_json::from_slice(&body).map_err(|_| Error::ConnectionLost)
    }

    async fn receive_body(
        &self,
        request: RequestBuilder,
        stop: &Arc<AtomicBool>,
        check_partial_write: bool,
    ) -> Result<(Vec<u8>, reqwest::header::HeaderMap)> {
        let receive = async {
            let mut response = request.send().await.map_err(|error| {
                if !self.read_only {
                    return Error::ConnectionLost;
                }
                if error.is_timeout() {
                    return invalid("HTTP SQL 请求超时，请核对网络和服务状态");
                }
                if error.is_connect() {
                    return invalid("HTTP SQL 连接失败，请核对地址、端口和 TLS 证书");
                }
                Error::ConnectionLost
            })?;
            let status = response.status();
            if self.driver == Driver::Clickhouse
                && response
                    .headers()
                    .get("X-ClickHouse-Exception-Code")
                    .is_some_and(|code| code == "164")
            {
                return Err(invalid(
                    "ClickHouse 拒绝在只读模式下执行此语句（错误码 164）",
                ));
            }
            if status == reqwest::StatusCode::UNAUTHORIZED {
                return Err(invalid("HTTP SQL 认证失败，请核对连接凭据（状态 401）"));
            }
            if status == reqwest::StatusCode::FORBIDDEN {
                return Err(invalid("HTTP SQL 访问被拒绝，请核对账号权限（状态 403）"));
            }
            if status.is_server_error() {
                return Err(Error::ConnectionLost);
            }
            if !status.is_success() {
                if check_partial_write && matches!(status.as_u16(), 400 | 422) {
                    let body = http_client::bounded_body(response, RESPONSE_BYTES)
                        .await
                        .map_err(|_| Error::ConnectionLost)?;
                    let detail: Value =
                        serde_json::from_slice(&body).map_err(|_| Error::ConnectionLost)?;
                    let message = detail["error"]
                        .as_str()
                        .or_else(|| detail["message"].as_str())
                        .ok_or(Error::ConnectionLost)?;
                    if message.contains("partial write:") {
                        return Err(Error::InfluxPartialWrite);
                    }
                }
                return Err(invalid(format!(
                    "HTTP SQL 请求失败（状态 {}）",
                    status.as_u16()
                )));
            }
            let headers = std::mem::take(response.headers_mut());
            let body = http_client::bounded_body(response, RESPONSE_BYTES)
                .await
                .map_err(|_| Error::ConnectionLost)?;
            Ok((body, headers))
        };
        tokio::select! { biased;
            result = receive => result,
            () = network::wait_to_stop(Arc::clone(stop)) => Err(Error::CancelUnconfirmed),
        }
    }

    fn quote(&self, name: &str) -> String {
        if self.driver == Driver::Tdengine {
            crate::mysql_grid::identifier(name)
        } else if self.driver == Driver::Clickhouse {
            format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
        } else {
            grid::identifier(name)
        }
    }

    fn check_influx_database(&self, database: &str) -> Result<()> {
        if database != self.database {
            return Err(invalid("请选择此 InfluxDB 连接绑定的数据库或 Bucket"));
        }
        Ok(())
    }

    fn relation(&self, schema: &str, table: &str) -> String {
        let relation = format!("{}.{}", self.quote(schema), self.quote(table));
        if matches!(self.driver, Driver::Trino | Driver::Presto) {
            format!("{}.{relation}", self.quote(&self.database))
        } else {
            relation
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatementPage {
    next_uri: Option<String>,
    #[serde(default)]
    columns: Vec<NamedColumn>,
    #[serde(default)]
    data: Vec<Vec<Value>>,
    error: Option<StatementError>,
    update_count: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatementError {
    error_code: u64,
}

#[derive(Deserialize)]
struct NamedColumn {
    name: String,
}

#[derive(Deserialize)]
struct ClickHousePage {
    meta: Vec<NamedColumn>,
    data: Vec<Vec<Value>>,
}

#[derive(Deserialize)]
struct TdPage {
    code: i64,
    #[serde(default)]
    column_meta: Vec<(String, Value, Value)>,
    #[serde(default)]
    data: Vec<Vec<Value>>,
}

fn field(row: &[Cell], index: usize) -> Result<&str> {
    match row.get(index) {
        Some(Cell::Text(value)) => Ok(value),
        _ => Err(invalid("HTTP SQL 目录响应缺少名称或类型")),
    }
}

fn described_columns(set: ResultSet) -> Result<Vec<ObjectColumn>> {
    set.rows
        .into_iter()
        .map(|row| {
            Ok(ObjectColumn {
                name: field(&row, 0)?.into(),
                declared_type: field(&row, 1)?.into(),
            })
        })
        .collect()
}

fn append_rows(
    set: &mut ResultSet,
    remaining: &mut usize,
    rows: Vec<Vec<Value>>,
    batch: &mut RowBatch<'_>,
) -> Result<()> {
    let start = set.rows.len();
    for values in rows {
        if values.len() != set.columns.len() {
            return Err(Error::ConnectionLost);
        }
        if set.truncated {
            break;
        }
        let row = values.into_iter().map(cell).collect::<Vec<_>>();
        let bytes = row_size(&row);
        if set.rows.len() == sqlite::ROW_LIMIT || bytes > *remaining {
            set.truncated = true;
            break;
        }
        *remaining -= bytes;
        set.rows.push(row);
    }
    set.preview_from(0, start, batch);
    Ok(())
}

fn row_size(row: &[Cell]) -> usize {
    row.iter()
        .map(|cell| 32 + cell.display().len().saturating_mul(6))
        .sum()
}

fn cell(value: Value) -> Cell {
    match value {
        Value::Null => Cell::Null,
        Value::String(value) => Cell::Text(value),
        Value::Number(number) => {
            let text = number.to_string();
            if text.contains(['.', 'e', 'E']) {
                Cell::Decimal(text)
            } else {
                Cell::Integer(text)
            }
        }
        other => Cell::Text(other.to_string()),
    }
}

fn sql_string(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}
fn clickhouse_string(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'"))
}
fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
