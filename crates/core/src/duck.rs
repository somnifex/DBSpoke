use std::{
    collections::HashMap,
    ops::{Deref, DerefMut},
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock, Mutex, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

use duckdb::{AccessMode, Config, Connection, params, types::ValueRef};
use sqlparser::{
    dialect::DuckDbDialect,
    keywords::Keyword,
    tokenizer::{Token, Tokenizer},
};

use crate::sqlite::{BATCH_ROWS, RESULT_BYTES, RESULT_SETS, ROW_LIMIT};
use crate::{
    Cell, Error, ObjectColumn, ObjectIndex, Profile, QueryOutput, Result, ResultSet, RowBatch,
    SchemaObject, SqlCatalog, SqlCatalogField,
    agent::ObjectGrant,
    duck_file::{self, CheckedFile, Identity},
};

fn open(path: &Path, read_only: bool) -> Result<Connection> {
    let config = Config::default()
        .access_mode(if read_only {
            AccessMode::ReadOnly
        } else {
            AccessMode::ReadWrite
        })?
        .enable_external_access(false)?
        .with("lock_configuration", "true")?;
    Ok(Connection::open_with_flags(path, config)?)
}

pub(crate) fn test(path: &Path, read_only: bool) -> Result<()> {
    connect(path, read_only)?.query_row("SELECT count(*) FROM duckdb_tables()", [], |_| Ok(()))?;
    Ok(())
}

pub fn initialize_file(path: &Path) -> Result<()> {
    open(path, false)?.close().map_err(|(_, error)| error)?;
    Ok(())
}

type Database = Mutex<Connection>;
type OpenDatabases = HashMap<(PathBuf, bool), Weak<Database>>;
static DATABASES: LazyLock<Mutex<OpenDatabases>> = LazyLock::new(Mutex::default);

struct DatabaseConnection {
    connection: Connection,
    _database: Arc<Database>,
}

impl Deref for DatabaseConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl DerefMut for DatabaseConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
}

fn connect(path: &Path, read_only: bool) -> Result<DatabaseConnection> {
    let key = (path.canonicalize()?, read_only);
    let mut databases = DATABASES
        .lock()
        .map_err(|_| Error::Invalid("DuckDB 连接状态不可用".into()))?;
    databases.retain(|_, database| database.strong_count() > 0);
    let database = match databases.get(&key).and_then(Weak::upgrade) {
        Some(database) => database,
        None => {
            let database = Arc::new(Mutex::new(open(&key.0, read_only)?));
            databases.insert(key, Arc::downgrade(&database));
            database
        }
    };
    let connection = database
        .lock()
        .map_err(|_| Error::Invalid("DuckDB 连接状态不可用".into()))?
        .try_clone()?;
    Ok(DatabaseConnection {
        connection,
        _database: database,
    })
}

fn profile_db(profile: &Profile) -> Result<DatabaseConnection> {
    connect(Path::new(&profile.path), profile.read_only)
}

pub fn schemas(profile: &Profile) -> Result<Vec<String>> {
    let db = profile_db(profile)?;
    let mut stmt = db.prepare(
        "SELECT schema_name FROM duckdb_schemas()
        WHERE database_name = current_database() ORDER BY schema_name",
    )?;
    Ok(stmt
        .query_map([], |row| row.get(0))?
        .collect::<duckdb::Result<_>>()?)
}

pub fn objects(profile: &Profile, schema: Option<&str>) -> Result<Vec<SchemaObject>> {
    let db = profile_db(profile)?;
    database_objects(&db, schema)
}

fn database_objects(db: &Connection, schema: Option<&str>) -> Result<Vec<SchemaObject>> {
    let mut stmt = db.prepare(
        "SELECT table_name, table_schema,
        CASE WHEN table_type = 'VIEW' THEN 'view' ELSE 'table' END
        FROM information_schema.tables WHERE table_catalog = current_database()
        AND (? IS NULL OR table_schema = ?) ORDER BY table_schema, table_type, table_name",
    )?;
    Ok(stmt
        .query_map(params![schema, schema], |row| {
            Ok(SchemaObject {
                name: row.get(0)?,
                schema: Some(row.get(1)?),
                kind: row.get(2)?,
            })
        })?
        .collect::<duckdb::Result<_>>()?)
}

pub fn describe(profile: &Profile, schema: &str, name: &str) -> Result<Vec<ObjectColumn>> {
    let db = profile_db(profile)?;
    database_columns(&db, schema, name)
}

fn database_columns(db: &Connection, schema: &str, name: &str) -> Result<Vec<ObjectColumn>> {
    let mut stmt = db.prepare(
        "SELECT column_name, data_type FROM information_schema.columns
        WHERE table_catalog = current_database() AND table_schema = ? AND table_name = ?
        ORDER BY ordinal_position",
    )?;
    Ok(stmt
        .query_map(params![schema, name], |row| {
            Ok(ObjectColumn {
                name: row.get(0)?,
                declared_type: row.get(1)?,
            })
        })?
        .collect::<duckdb::Result<_>>()?)
}

pub fn indexes(profile: &Profile, schema: &str, name: &str) -> Result<Vec<ObjectIndex>> {
    let db = profile_db(profile)?;
    let mut stmt = db.prepare("SELECT index_name, is_unique, false FROM duckdb_indexes()
        WHERE database_name = current_database() AND schema_name = ? AND table_name = ?
        UNION ALL SELECT constraint_name, true, constraint_type = 'PRIMARY KEY' FROM duckdb_constraints()
        WHERE database_name = current_database() AND schema_name = ? AND table_name = ?
        AND constraint_type IN ('PRIMARY KEY', 'UNIQUE') ORDER BY 1")?;
    Ok(stmt
        .query_map(params![schema, name, schema, name], |row| {
            Ok(ObjectIndex {
                name: row.get(0)?,
                unique: row.get(1)?,
                primary_key: row.get(2)?,
            })
        })?
        .collect::<duckdb::Result<_>>()?)
}

pub fn catalog(profile: &Profile) -> Result<SqlCatalog> {
    let db = profile_db(profile)?;
    let mut stmt = db.prepare("SELECT table_schema, table_name, column_name FROM information_schema.columns
        WHERE table_catalog = current_database() ORDER BY table_schema, table_name, ordinal_position")?;
    let fields = stmt
        .query_map([], |row| {
            Ok(SqlCatalogField {
                schema: row.get(0)?,
                table: row.get(1)?,
                name: row.get(2)?,
            })
        })?
        .collect::<duckdb::Result<_>>()?;
    Ok(SqlCatalog {
        default_schema: Some("main".into()),
        fields,
    })
}

pub struct Session {
    connection: DatabaseConnection,
    in_transaction: bool,
    transaction_aborted: bool,
}

impl Session {
    pub fn open(profile: &Profile) -> Result<Self> {
        Self::open_in_schema(profile, None)
    }

    pub fn open_in_schema(profile: &Profile, schema: Option<&str>) -> Result<Self> {
        let connection = profile_db(profile)?;
        if let Some(schema) = schema {
            let catalog = connection.query_row(
                "SELECT database_name FROM duckdb_schemas()
                 WHERE database_name = current_database() AND schema_name = ?",
                [schema],
                |row| row.get::<_, String>(0),
            );
            let catalog = match catalog {
                Ok(catalog) => catalog,
                Err(duckdb::Error::QueryReturnedNoRows) => {
                    return Err(Error::Invalid("所选 DuckDB Schema 已不存在".into()));
                }
                Err(error) => return Err(error.into()),
            };
            let qualified = format!(
                "{}.{}",
                crate::grid::identifier(&catalog),
                crate::grid::identifier(schema)
            );
            connection.execute("SET schema = ?", [qualified])?;
        }
        Ok(Self {
            connection,
            in_transaction: false,
            transaction_aborted: false,
        })
    }

    pub fn in_transaction(&self) -> bool {
        self.in_transaction
    }

    pub fn transaction_aborted(&self) -> bool {
        self.transaction_aborted
    }

    pub fn rollback(&mut self) -> Result<()> {
        if self.in_transaction() {
            self.connection.execute_batch("ROLLBACK")?;
            self.in_transaction = false;
            self.transaction_aborted = false;
        }
        Ok(())
    }

    pub fn execute(
        &mut self,
        sql: &str,
        stop: Arc<AtomicBool>,
        batch: &mut RowBatch<'_>,
    ) -> Result<QueryOutput> {
        let started = Instant::now();
        let mut output = QueryOutput::default();
        let mut budget = RESULT_BYTES;
        let statements = split_statements(sql)?;
        output.completed_statements = Some(0);
        let interrupt = self.connection.interrupt_handle();
        std::thread::scope(|scope| {
            let (done, waiter) = mpsc::channel();
            let stop = &stop;
            scope.spawn(move || {
                while let Err(mpsc::RecvTimeoutError::Timeout) =
                    waiter.recv_timeout(Duration::from_millis(20))
                {
                    if stop.load(Ordering::Relaxed) {
                        interrupt.interrupt();
                    }
                }
            });
            for (position, (statement, keyword)) in statements.into_iter().enumerate() {
                output.stopped_at_statement = Some(position + 1);
                if stop.load(Ordering::Relaxed) {
                    output.cancelled = true;
                    break;
                }
                if self.transaction_aborted && matches!(keyword, Keyword::COMMIT | Keyword::END) {
                    output.error = Some("DuckDB 事务已中止，请先回滚事务。".into());
                    break;
                }
                let index = output.results.len();
                let display = index < RESULT_SETS;
                output.results_truncated |= !display;
                let execution = if display {
                    run_statement(&self.connection, statement, index, &mut budget, batch).map(Some)
                } else {
                    drain_statement(&self.connection, statement).map(|()| None)
                };
                match execution {
                    Ok(result) => {
                        // 此版本的 duckdb-rs 固定返回自动提交状态，按实际成功的事务命令更新。
                        match keyword {
                            Keyword::BEGIN | Keyword::START => self.in_transaction = true,
                            Keyword::COMMIT | Keyword::END | Keyword::ROLLBACK | Keyword::ABORT => {
                                self.in_transaction = false;
                                self.transaction_aborted = false;
                            }
                            _ => {}
                        }
                        if let Some(result) = result {
                            output.results.push(result);
                        }
                        output.completed_statements = Some(position + 1);
                        output.stopped_at_statement = None;
                    }
                    Err(Error::DuckDb(duckdb::Error::DuckDBFailure(error, detail)))
                        if stop.load(Ordering::Relaxed)
                            && (error.extended_code
                                == duckdb::ffi::duckdb_error_type_DUCKDB_ERROR_INTERRUPT
                                || detail.as_deref().is_some_and(|detail| {
                                    detail.starts_with("INTERRUPT Error:")
                                })) =>
                    {
                        output.cancelled = true;
                        break;
                    }
                    Err(error) => {
                        output.error = Some(error.to_string());
                        break;
                    }
                }
            }
            // 唤醒取消线程，避免每次查询都等待到轮询周期结束。
            let _ = done.send(());
        });
        if self.in_transaction
            && !self.transaction_aborted
            && (output.error.is_some() || output.cancelled)
        {
            // DuckDB 会把中止事务的 COMMIT 当作 ROLLBACK。先核对事务是否仍可执行普通查询。
            self.transaction_aborted = self
                .connection
                .query_row("SELECT 1", [], |_| Ok(()))
                .is_err();
        }
        output.elapsed_ms = started.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
        Ok(output)
    }
}

fn split_statements(sql: &str) -> Result<Vec<(&str, Keyword)>> {
    let tokens = Tokenizer::new(&DuckDbDialect, sql)
        .tokenize_with_location()
        .map_err(|error| Error::Invalid(error.to_string()))?;
    let mut positions = vec![vec![0]];
    for (offset, character) in sql.char_indices() {
        if character == '\n' {
            positions.push(vec![offset + 1]);
        } else {
            positions
                .last_mut()
                .expect("at least one line")
                .push(offset + character.len_utf8());
        }
    }
    let mut start = 0;
    let mut first_keyword = None;
    let mut statements = Vec::new();
    for token in tokens {
        match token.token {
            Token::SemiColon => {
                let location = token.span.start;
                let end = positions[location.line as usize - 1][location.column as usize - 1];
                if let Some(keyword) = first_keyword.take() {
                    statements.push((&sql[start..end], keyword));
                }
                start = end + 1;
            }
            Token::Whitespace(_) | Token::EOF => {}
            Token::Word(word) => {
                first_keyword.get_or_insert(word.keyword);
            }
            _ => {
                first_keyword.get_or_insert(Keyword::NoKeyword);
            }
        }
    }
    if let Some(keyword) = first_keyword {
        statements.push((&sql[start..], keyword));
    }
    Ok(statements)
}

fn drain_statement(db: &Connection, sql: &str) -> Result<()> {
    let mut statement = db.prepare(sql)?;
    for chunk in statement.stream_arrow([])? {
        chunk?;
    }
    Ok(())
}

fn run_statement(
    db: &Connection,
    sql: &str,
    index: usize,
    budget: &mut usize,
    batch: &mut RowBatch<'_>,
) -> Result<ResultSet> {
    use duckdb::{
        arrow::{
            array::{BinaryArray, Decimal128Array, LargeBinaryArray},
            datatypes::DataType,
            util::display::{ArrayFormatter, FormatOptions},
        },
        core::LogicalTypeId,
    };
    let mut stmt = db.prepare(sql)?;
    let types: Vec<_> = (0..stmt.column_count())
        .map(|column| stmt.column_logical_type(column).id())
        .collect();
    let mut stream = stmt.stream_arrow([])?;
    let schema = stream.get_schema();
    let mut result = ResultSet {
        columns: schema
            .fields()
            .iter()
            .map(|field| field.name().clone())
            .collect(),
        rows: Vec::new(),
        affected: None,
        truncated: false,
    };
    let options = FormatOptions::default();
    for chunk in &mut stream {
        let chunk = chunk?;
        if result.truncated {
            // 弃置尚未耗尽的写入结果可能回滚语句，继续读取到终态。
            continue;
        }
        let formatters = chunk
            .columns()
            .iter()
            .map(|column| ArrayFormatter::try_new(column.as_ref(), &options))
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|error| Error::Invalid(error.to_string()))?;
        for row in 0..chunk.num_rows() {
            if result.rows.len() == ROW_LIMIT {
                result.truncated = true;
                break;
            }
            let mut cost = 0usize;
            let mut cells = Vec::with_capacity(chunk.num_columns());
            for (index, (column, formatter)) in chunk.columns().iter().zip(&formatters).enumerate()
            {
                let logical = types.get(index);
                let cell = if column.is_null(row) || logical == Some(&LogicalTypeId::SqlNull) {
                    Cell::Null
                } else {
                    match column.data_type() {
                        DataType::Int8
                        | DataType::Int16
                        | DataType::Int32
                        | DataType::Int64
                        | DataType::UInt8
                        | DataType::UInt16
                        | DataType::UInt32
                        | DataType::UInt64 => Cell::Integer(formatter.value(row).to_string()),
                        DataType::Float32 | DataType::Float64 => {
                            Cell::Real(formatter.value(row).to_string())
                        }
                        DataType::Decimal128(..) if logical == Some(&LogicalTypeId::UHugeint) => {
                            let array = column
                                .as_any()
                                .downcast_ref::<Decimal128Array>()
                                .expect("decimal Arrow column");
                            Cell::Integer((array.value(row) as u128).to_string())
                        }
                        DataType::Decimal128(..) if logical == Some(&LogicalTypeId::Hugeint) => {
                            Cell::Integer(formatter.value(row).to_string())
                        }
                        DataType::Decimal128(..) | DataType::Decimal256(..) => {
                            Cell::Decimal(formatter.value(row).to_string())
                        }
                        DataType::Binary => crate::sqlite::blob(
                            column
                                .as_any()
                                .downcast_ref::<BinaryArray>()
                                .expect("binary Arrow column")
                                .value(row),
                        ),
                        DataType::LargeBinary => crate::sqlite::blob(
                            column
                                .as_any()
                                .downcast_ref::<LargeBinaryArray>()
                                .expect("large binary Arrow column")
                                .value(row),
                        ),
                        _ => Cell::Text(formatter.value(row).to_string()),
                    }
                };
                cost = cost.saturating_add(cell.display().len().saturating_add(32));
                if cost > *budget {
                    result.truncated = true;
                    break;
                }
                cells.push(cell);
            }
            if result.truncated {
                break;
            }
            *budget -= cost;
            result.rows.push(cells);
            let end = result.rows.len();
            if end.is_multiple_of(BATCH_ROWS) {
                batch(index, &result, end - BATCH_ROWS..end);
            }
        }
    }
    let end = result.rows.len();
    if !end.is_multiple_of(BATCH_ROWS) {
        batch(index, &result, end - end % BATCH_ROWS..end);
    }
    Ok(result)
}

fn table_columns(
    db: &Connection,
    schema: &str,
    name: &str,
) -> Result<(Vec<crate::grid::TableColumn>, bool)> {
    let is_table: bool = db.query_row(
        "SELECT table_type = 'BASE TABLE' FROM information_schema.tables
        WHERE table_catalog = current_database() AND table_schema = ? AND table_name = ?",
        params![schema, name],
        |row| row.get(0),
    )?;
    let mut stmt = db.prepare("SELECT c.column_name, c.data_type, NOT c.is_generated, EXISTS (
            SELECT 1 FROM duckdb_constraints() AS k WHERE k.database_name = c.database_name
            AND k.schema_name = c.schema_name AND k.table_name = c.table_name
            AND k.constraint_type = 'PRIMARY KEY' AND list_contains(k.constraint_column_names, c.column_name))
        FROM duckdb_columns() AS c WHERE c.database_name = current_database() AND c.schema_name = ?
        AND c.table_name = ? ORDER BY c.column_index")?;
    let columns = stmt
        .query_map(params![schema, name], |row| {
            Ok(crate::grid::TableColumn {
                name: row.get(0)?,
                declared_type: row.get(1)?,
                writable: is_table && row.get(2)?,
                primary_key: row.get(3)?,
            })
        })?
        .collect::<duckdb::Result<Vec<_>>>()?;
    Ok((columns, is_table))
}

pub(crate) fn authorize_agent(profile: &Profile, scopes: &[ObjectGrant]) -> Result<Identity> {
    with_agent_file(profile, None, |db| {
        for scope in scopes {
            if scope.query {
                agent_columns(db, scope)?;
            } else {
                let schema = scope.schema.as_deref().ok_or_else(crate::agent::denied)?;
                let columns = database_columns(db, schema, &scope.name)?;
                if !scope
                    .fields
                    .iter()
                    .all(|field| columns.iter().any(|column| &column.name == field))
                {
                    return Err(crate::agent::denied());
                }
            }
        }
        Ok(())
    })
    .map(|(identity, ())| identity)
}

pub(crate) fn dynamic_tables(
    profile: &Profile,
    identity: Identity,
) -> Result<Vec<(SchemaObject, Vec<crate::grid::TableColumn>)>> {
    with_agent_file(profile, Some(identity), |db| {
        let tx = db.transaction()?;
        let mut tables = Vec::new();
        for object in database_objects(&tx, None)? {
            if object.kind != "table" {
                continue;
            }
            let schema = object.schema.as_deref().ok_or_else(crate::agent::denied)?;
            let (columns, ordinary) = table_columns(&tx, schema, &object.name)?;
            if ordinary {
                tables.push((object, columns));
            }
        }
        Ok(tables)
    })
    .map(|(_, tables)| tables)
}

pub(crate) fn agent_objects(profile: &Profile, identity: Identity) -> Result<Vec<SchemaObject>> {
    with_agent_file(profile, Some(identity), |db| database_objects(db, None))
        .map(|(_, objects)| objects)
}

pub(crate) fn agent_describe(
    profile: &Profile,
    identity: Identity,
    scope: &ObjectGrant,
) -> Result<Vec<ObjectColumn>> {
    let schema = scope.schema.as_deref().ok_or_else(crate::agent::denied)?;
    with_agent_file(profile, Some(identity), |db| {
        database_columns(db, schema, &scope.name)
    })
    .map(|(_, columns)| columns)
}

fn with_agent_file<T>(
    profile: &Profile,
    expected: Option<Identity>,
    action: impl FnOnce(&mut Connection) -> Result<T>,
) -> Result<(Identity, T)> {
    let path = Path::new(&profile.path);
    let file = CheckedFile::open(path)?;
    if expected.is_some_and(|identity| identity != file.identity) {
        return Err(duck_file::changed());
    }
    // 每次通过原生只读模式打开，避免从缓存取到同一路径下另一文件的连接。
    let canonical = path.canonicalize().map_err(|_| duck_file::changed())?;
    file.verify(&canonical)?;
    let mut db = open(&canonical, true).map_err(|_| {
        crate::agent::invalid("无法以只读模式打开 DuckDB，请检查文件和正在使用该文件的会话")
    })?;
    file.verify(path)?;
    let result = action(&mut db)?;
    file.verify(path)?;
    Ok((file.identity, result))
}

fn agent_columns(
    db: &Connection,
    scope: &crate::agent::ObjectGrant,
) -> Result<Vec<crate::grid::TableColumn>> {
    use crate::agent::{denied, invalid};

    let schema = scope.schema.as_deref().ok_or_else(denied)?;
    let (columns, is_table) = table_columns(db, schema, &scope.name).map_err(|_| denied())?;
    if !is_table || !columns.iter().any(|column| column.primary_key) {
        return Err(invalid("DuckDB 查询权限要求普通表具有主键"));
    }
    if scope.fields.iter().any(|field| {
        !columns
            .iter()
            .any(|column| column.writable && column.name == *field)
    }) {
        return Err(denied());
    }
    Ok(columns)
}

pub(crate) async fn read_agent(
    profile: &Profile,
    identity: Identity,
    scope: &crate::agent::ObjectGrant,
    request: &crate::agent::RecordsRequest,
    offset: u32,
    limit: u32,
) -> Result<crate::agent::RecordsPage> {
    use crate::agent::invalid;

    let profile = profile.clone();
    let scope = scope.clone();
    let request = request.clone();
    let deadline = Instant::now() + Duration::from_secs(3);
    tokio::time::timeout_at(
        deadline.into(),
        tokio::task::spawn_blocking(move || {
            with_agent_file(&profile, Some(identity), |db| {
                let interrupt = db.interrupt_handle();
                std::thread::scope(|threads| {
                    let (done, waiter) = mpsc::channel::<()>();
                    threads.spawn(move || {
                        if waiter.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                            == Err(mpsc::RecvTimeoutError::Timeout)
                        {
                            interrupt.interrupt();
                        }
                    });
                    let result = read_agent_page(db, &scope, &request, offset, limit, deadline);
                    drop(done);
                    result
                })
            })
            .map(|(_, page)| page)
        }),
    )
    .await
    .map_err(|_| invalid("DuckDB 结构化查询超时"))?
    .map_err(|_| invalid("无法完成 DuckDB 结构化查询"))?
}

fn read_agent_page(
    db: &mut Connection,
    scope: &crate::agent::ObjectGrant,
    request: &crate::agent::RecordsRequest,
    offset: u32,
    limit: u32,
    deadline: Instant,
) -> Result<crate::agent::RecordsPage> {
    use crate::agent::{FilterValue, PAGE_BYTES, RecordsPage, denied, invalid};
    use crate::grid::identifier;
    use duckdb::{params_from_iter, types::Value};

    let snapshot = db.transaction()?;
    let columns = agent_columns(&snapshot, scope)?;
    if columns
        .iter()
        .any(|c| c.primary_key && !scope.fields.contains(&c.name))
    {
        return Err(denied());
    }
    let column = |name: &str| {
        if !scope.fields.iter().any(|field| field == name) {
            return Err(denied());
        }
        columns
            .iter()
            .find(|field| field.name == name)
            .ok_or_else(denied)
    };
    let fields = request
        .fields
        .iter()
        .map(|name| column(name))
        .collect::<Result<Vec<_>>>()?;
    let projection = fields
        .iter()
        .map(|field| {
            let name = identifier(&field.name);
            if field.declared_type == "BLOB" {
                name
            } else {
                format!("CAST({name} AS VARCHAR)")
            }
        })
        .collect::<Vec<_>>();
    let mut parameters = Vec::new();
    let mut filters = Vec::new();
    for filter in &request.equals {
        let name = identifier(&column(&filter.field)?.name);
        filters.push(format!("{name} IS NOT DISTINCT FROM ?"));
        parameters.push(match &filter.value {
            FilterValue::Null => Value::Null,
            FilterValue::Integer(text) => {
                Value::HugeInt(text.parse().map_err(|_| invalid("整数筛选值无效"))?)
            }
            FilterValue::Real(value) if value.is_finite() => Value::Double(*value),
            FilterValue::Text(text) if text.len() <= 4096 => Value::Text(text.clone()),
            _ => return Err(invalid("DuckDB 筛选值无效或超过大小限制")),
        });
    }
    let mut order = request
        .sort
        .iter()
        .map(|sort| {
            let name = identifier(&column(&sort.field)?.name);
            let direction = if sort.descending { "DESC" } else { "ASC" };
            Ok(format!("{name} {direction}"))
        })
        .collect::<Result<Vec<_>>>()?;
    order.extend(
        columns
            .iter()
            .filter(|field| field.primary_key)
            .map(|field| identifier(&field.name)),
    );
    let conditions = if filters.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", filters.join(" AND "))
    };
    let catalog: String = snapshot.query_row("SELECT current_database()", [], |row| row.get(0))?;
    let schema = scope.schema.as_deref().ok_or_else(denied)?;
    let target = [catalog.as_str(), schema, &scope.name]
        .map(identifier)
        .join(".");
    parameters.extend([
        Value::BigInt(i64::from(limit) + 1),
        Value::BigInt(i64::from(offset)),
    ]);
    if Instant::now() >= deadline {
        return Err(invalid("DuckDB 结构化查询超时"));
    }
    let mut statement = snapshot.prepare(&format!(
        "SELECT {} FROM {target}{conditions} ORDER BY {} LIMIT ? OFFSET ?",
        projection.join(", "),
        order.join(", ")
    ))?;
    let mut cursor = statement.query(params_from_iter(parameters))?;
    let mut rows = Vec::new();
    let mut budget = PAGE_BYTES;
    let mut has_more = false;
    while let Some(row) = cursor.next()? {
        if rows.len() == limit as usize {
            has_more = true;
            break;
        }
        let cells = fields
            .iter()
            .enumerate()
            .map(|(index, field)| grid_value(row, index, field))
            .collect::<Result<Vec<_>>>()?;
        let size = serde_json::to_vec(&cells)?.len() + 1;
        if size > budget {
            if rows.is_empty() {
                return Err(invalid("单行超过返回大小限制，请减少投影字段"));
            }
            has_more = true;
            break;
        }
        budget -= size;
        rows.push(cells);
    }
    Ok(RecordsPage {
        fields: request.fields.clone(),
        rows,
        has_more,
        source_revision: None,
    })
}

pub fn browse(
    profile: &Profile,
    schema: &str,
    name: &str,
    offset: u32,
) -> Result<crate::TableData> {
    use crate::grid::{PAGE_BYTES, PAGE_SIZE, identifier};
    let db = profile_db(profile)?;
    let (columns, is_table) = table_columns(&db, schema, name)?;
    let keys: Vec<_> = columns
        .iter()
        .filter(|column| column.primary_key)
        .map(|column| identifier(&column.name))
        .collect();
    let read_only_reason = if profile.read_only {
        Some("连接已设为只读")
    } else if !is_table {
        Some("此对象类型仅支持预览")
    } else if keys.is_empty() {
        Some("表没有可用于定位行的主键")
    } else {
        None
    };
    let order = if keys.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", keys.join(", "))
    };
    let fields = columns
        .iter()
        .map(|column| {
            let name = identifier(&column.name);
            // DuckDB 的原生文本表示可用于精确比较和再次转换。二进制保留原始字节。
            if column.declared_type == "BLOB" {
                name
            } else {
                format!("CAST({name} AS VARCHAR) AS {name}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    let target = format!("{}.{}", identifier(schema), identifier(name));
    let mut stmt = db.prepare(&format!(
        "SELECT {fields} FROM {target}{order} LIMIT ? OFFSET ?"
    ))?;
    let mut cursor = stmt.query(params![(PAGE_SIZE + 1) as i64, i64::from(offset)])?;
    let mut rows = Vec::new();
    let mut budget = PAGE_BYTES;
    let mut has_more = false;
    while let Some(row) = cursor.next()? {
        if rows.len() == PAGE_SIZE {
            has_more = true;
            break;
        }
        let mut cells = Vec::with_capacity(columns.len());
        let mut size = 0usize;
        for (index, column) in columns.iter().enumerate() {
            let cell = grid_value(row, index, column)?;
            size = size.saturating_add(cell.display().len().saturating_add(32));
            if size > budget {
                break;
            }
            cells.push(cell);
        }
        if size > budget {
            if rows.is_empty() {
                return Err(Error::Invalid("单行超过预览大小上限".into()));
            }
            has_more = true;
            break;
        }
        budget -= size;
        rows.push(cells);
    }
    Ok(crate::TableData {
        table_revision: None,
        grid_access: None,
        supports_time_range: false,
        columns,
        rows,
        editable: read_only_reason.is_none(),
        read_only_reason,
        has_more,
        write_mode: read_only_reason
            .is_none()
            .then_some(crate::GridWriteMode::Atomic),
    })
}

fn grid_value(
    row: &duckdb::Row<'_>,
    index: usize,
    column: &crate::grid::TableColumn,
) -> Result<Cell> {
    Ok(match row.get_ref(index)? {
        ValueRef::Null => Cell::Null,
        ValueRef::Blob(bytes) => crate::sqlite::blob(bytes),
        ValueRef::Text(bytes) => grid_cell(
            column,
            std::str::from_utf8(bytes)
                .map_err(|error| Error::Invalid(error.to_string()))?
                .to_owned(),
        ),
        _ => return Err(Error::Invalid("无法读取 DuckDB 网格字段".into())),
    })
}

fn grid_cell(column: &crate::grid::TableColumn, text: String) -> Cell {
    match column.declared_type.as_str() {
        "TINYINT" | "SMALLINT" | "INTEGER" | "BIGINT" | "HUGEINT" | "UTINYINT" | "USMALLINT"
        | "UINTEGER" | "UBIGINT" | "UHUGEINT" | "BIGNUM" => Cell::Integer(text),
        "FLOAT" | "DOUBLE" => Cell::Real(text),
        kind if kind.starts_with("DECIMAL(") => Cell::Decimal(text),
        _ => Cell::Text(text),
    }
}

pub fn apply_changes(
    profile: &Profile,
    schema: &str,
    name: &str,
    expected_columns: &[String],
    changes: Vec<crate::Change>,
) -> Result<usize> {
    use crate::grid::{PAGE_SIZE, identifier};
    if profile.read_only {
        return Err(Error::Invalid("此连接为只读".into()));
    }
    if changes.len() > PAGE_SIZE * 2 {
        return Err(Error::Invalid("单次提交的行数超过上限".into()));
    }
    let mut db = profile_db(profile)?;
    let transaction = db.transaction()?;
    let (columns, is_table) = table_columns(&transaction, schema, name)?;
    if !is_table || !columns.iter().any(|column| column.primary_key) {
        return Err(Error::Invalid("此对象没有可编辑的主键".into()));
    }
    if columns
        .iter()
        .map(|column| &column.name)
        .ne(expected_columns.iter())
    {
        return Err(Error::Invalid("表结构已变更，请刷新后编辑".into()));
    }
    let target = format!("{}.{}", identifier(schema), identifier(name));
    for (index, change) in changes.iter().enumerate() {
        apply_one(&transaction, &target, &columns, change)
            .map_err(|error| error.at_grid_change(index))?;
    }
    transaction.commit()?;
    Ok(changes.len())
}

fn apply_one(
    transaction: &Connection,
    target: &str,
    columns: &[crate::grid::TableColumn],
    change: &crate::Change,
) -> Result<()> {
    use crate::Change::{Delete, Insert, Update};
    let mut arguments = Vec::new();
    let sql = match change {
        Insert { values } => {
            let fields = edit_fields(columns, values, &mut arguments)?;
            if fields.is_empty() {
                format!("INSERT INTO {target} DEFAULT VALUES")
            } else {
                let placeholders = vec!["?"; fields.len()].join(", ");
                format!(
                    "INSERT INTO {target} ({}) VALUES ({placeholders})",
                    fields.join(", ")
                )
            }
        }
        Update { original, values } => {
            let fields = edit_fields(columns, values, &mut arguments)?;
            if fields.is_empty() {
                return Err(Error::Invalid("请选择要修改的字段".into()));
            }
            let assignments = fields
                .iter()
                .map(|name| format!("{name} = ?"))
                .collect::<Vec<_>>()
                .join(", ");
            let predicate = compare_original(columns, original, &mut arguments)?;
            format!("UPDATE {target} SET {assignments} WHERE {predicate}")
        }
        Delete { original } => {
            let predicate = compare_original(columns, original, &mut arguments)?;
            format!("DELETE FROM {target} WHERE {predicate}")
        }
    };
    if transaction.execute(&sql, duckdb::params_from_iter(arguments))? != 1 {
        return Err(Error::Invalid("行已变化或已删除，本批变更已回滚".into()));
    }
    Ok(())
}

fn edit_fields(
    columns: &[crate::grid::TableColumn],
    values: &[crate::grid::FieldValue],
    arguments: &mut Vec<duckdb::types::Value>,
) -> Result<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    values
        .iter()
        .map(|field| {
            let column = columns
                .get(field.column)
                .filter(|column| column.writable)
                .ok_or_else(|| Error::Invalid("字段不可编辑".into()))?;
            if !seen.insert(field.column) {
                return Err(Error::Invalid("字段重复".into()));
            }
            arguments.push(bind_cell(column, &field.value)?);
            Ok(crate::grid::identifier(&column.name))
        })
        .collect()
}

fn compare_original(
    columns: &[crate::grid::TableColumn],
    original: &[Cell],
    arguments: &mut Vec<duckdb::types::Value>,
) -> Result<String> {
    if columns.len() != original.len() {
        return Err(Error::Invalid("原始行结构已变更".into()));
    }
    let predicates = columns
        .iter()
        .zip(original)
        .map(|(column, cell)| {
            if column.primary_key && matches!(cell, Cell::Null) {
                return Err(Error::Invalid("当前行的主键包含 NULL".into()));
            }
            let name = crate::grid::identifier(&column.name);
            arguments.push(bind_cell(column, cell)?);
            if column.declared_type == "BLOB" {
                Ok(format!("{name} IS NOT DISTINCT FROM ?"))
            } else {
                Ok(format!(
                    "encode(CAST({name} AS VARCHAR)) IS NOT DISTINCT FROM encode(?)"
                ))
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(predicates.join(" AND "))
}

fn bind_cell(column: &crate::grid::TableColumn, cell: &Cell) -> Result<duckdb::types::Value> {
    use duckdb::types::Value;
    Ok(match cell {
        Cell::Null => Value::Null,
        _ if column.declared_type == "BLOB" => {
            Value::Blob(crate::grid::decode_grid_blob(cell.display())?)
        }
        _ => Value::Text(cell.display().to_owned()),
    })
}
