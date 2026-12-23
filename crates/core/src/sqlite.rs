use std::{
    ffi::CString,
    ops::Range,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use fallible_iterator::FallibleIterator;
use rusqlite::{Batch, Connection, OpenFlags, types::ValueRef};
use serde::{Deserialize, Serialize};

use crate::{Error, Profile, Result};

pub(crate) const ROW_LIMIT: usize = 5_000;
pub(crate) const RESULT_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const RESULT_SETS: usize = 64;

#[derive(Serialize)]
pub struct SchemaObject {
    pub name: String,
    pub kind: String,
    pub schema: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectColumn {
    pub name: String,
    pub declared_type: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteColumnInfo {
    pub name: String,
    pub declared_type: String,
    pub primary_key: bool,
    pub writable: bool,
}

pub fn sqlite_write_columns(profile: &Profile, table: &str) -> Result<Vec<WriteColumnInfo>> {
    if profile.file_driver != crate::FileDriver::Sqlite
        || profile.read_only
        || table.is_empty()
        || table.len() > 1024
    {
        return Err(Error::Invalid("Agent 写入仅支持可写 SQLite 连接".into()));
    }
    let db = open_database(Path::new(&profile.path), true, true)?;
    let ordinary: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=? AND type='table' AND name NOT GLOB 'sqlite_*')",
        [table], |row| row.get(0),
    )?;
    if !ordinary {
        return Err(Error::Invalid("Agent 写入仅支持 SQLite 普通表".into()));
    }
    let mut statement =
        db.prepare("SELECT name,type,pk,hidden FROM pragma_table_xinfo(?, 'main') ORDER BY cid")?;
    let columns = statement
        .query_map([table], |row| {
            Ok(WriteColumnInfo {
                name: row.get(0)?,
                declared_type: row.get(1)?,
                primary_key: row.get::<_, i32>(2)? > 0,
                writable: row.get::<_, i32>(3)? == 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(columns)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SqlCatalog {
    pub default_schema: Option<String>,
    pub fields: Vec<SqlCatalogField>,
}

#[derive(Serialize)]
pub struct SqlCatalogField {
    pub schema: String,
    pub table: String,
    pub name: String,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Cell {
    Null,
    Integer(String),
    Real(String),
    Decimal(String),
    Text(String),
    Blob(String),
}

impl Cell {
    pub fn display(&self) -> &str {
        match self {
            Self::Null => "",
            Self::Text(value)
            | Self::Integer(value)
            | Self::Real(value)
            | Self::Decimal(value)
            | Self::Blob(value) => value,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultSet {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub affected: Option<u64>,
    pub truncated: bool,
}

/// Reports row previews while the query is running. Final results come from QueryOutput.
pub type RowBatch<'a> = dyn FnMut(usize, &ResultSet, Range<usize>) + Send + 'a;

pub(crate) const BATCH_ROWS: usize = 128;

impl ResultSet {
    pub(crate) fn preview_from(&self, index: usize, start: usize, batch: &mut RowBatch<'_>) {
        for offset in (start..self.rows.len()).step_by(BATCH_ROWS) {
            batch(
                index,
                self,
                offset..(offset + BATCH_ROWS).min(self.rows.len()),
            );
        }
    }
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QueryOutput {
    pub results: Vec<ResultSet>,
    pub results_truncated: bool,
    /// 逐条执行或可核对单条回执时提供。计数可超过结果显示上限。
    pub completed_statements: Option<usize>,
    /// 语句准备或执行中断时的位置（从 1 开始），会话级错误没有该位置。
    pub stopped_at_statement: Option<usize>,
    pub elapsed_ms: u64,
    pub cancelled: bool,
    pub error: Option<String>,
    pub rolled_back: bool,
    pub outcome_unknown: bool,
}

pub struct SqliteSession(Connection);

impl SqliteSession {
    pub fn open(profile: &Profile) -> Result<Self> {
        Ok(Self(open(
            Path::new(&profile.path).canonicalize()?.as_path(),
            profile.read_only,
        )?))
    }

    pub fn in_transaction(&self) -> bool {
        !self.0.is_autocommit()
    }

    pub fn rollback(&self) -> Result<()> {
        if self.in_transaction() {
            self.0.execute_batch("ROLLBACK")?;
        }
        Ok(())
    }

    pub fn execute(&mut self, sql: &str, stop: Arc<AtomicBool>) -> Result<QueryOutput> {
        self.execute_with_batches(sql, stop, &mut |_, _, _| {})
    }

    pub fn execute_with_batches(
        &mut self,
        sql: &str,
        stop: Arc<AtomicBool>,
        batch: &mut RowBatch<'_>,
    ) -> Result<QueryOutput> {
        execute_on(&mut self.0, sql, stop, batch)
    }
}

pub(crate) fn open(path: &Path, read_only: bool) -> Result<Connection> {
    open_database(path, read_only, false)
}

pub(crate) fn open_database(path: &Path, read_only: bool, catalog: bool) -> Result<Connection> {
    let flags = if read_only {
        OpenFlags::SQLITE_OPEN_READ_ONLY
    } else {
        OpenFlags::SQLITE_OPEN_READ_WRITE
    };
    let mut db = Connection::open_with_flags(
        path,
        flags | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_secs(3))?;
    db.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA foreign_keys = ON;")?;
    if read_only {
        db.authorizer(Some(move |context: rusqlite::hooks::AuthContext<'_>| {
            use rusqlite::hooks::{AuthAction, Authorization};
            match context.action {
                AuthAction::Select
                | AuthAction::Read { .. }
                | AuthAction::Function { .. }
                | AuthAction::Recursive => Authorization::Allow,
                AuthAction::Pragma {
                    pragma_name: "table_list" | "table_xinfo" | "index_list" | "foreign_key_list",
                    ..
                } if catalog => Authorization::Allow,
                AuthAction::Transaction { .. } if catalog => Authorization::Allow,
                _ => Authorization::Deny,
            }
        }))?;
    } else {
        db.authorizer(Some(|context: rusqlite::hooks::AuthContext<'_>| {
            use rusqlite::hooks::{AuthAction, Authorization};
            match context.action {
                AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
                _ => Authorization::Allow,
            }
        }))?;
    }
    Ok(db)
}

pub fn objects(profile: &Profile) -> Result<Vec<SchemaObject>> {
    let db = open(Path::new(&profile.path).canonicalize()?.as_path(), true)?;
    let mut stmt = db.prepare(
        "SELECT name, type FROM main.sqlite_schema
         WHERE type IN ('table', 'view') AND name NOT GLOB 'sqlite_*'
         ORDER BY type, name COLLATE NOCASE",
    )?;
    Ok(stmt
        .query_map([], |row| {
            Ok(SchemaObject {
                name: row.get(0)?,
                kind: row.get(1)?,
                schema: None,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

pub fn sql_catalog(profile: &Profile) -> Result<SqlCatalog> {
    let mut fields = Vec::new();
    visit_sqlite_catalog(profile, |table, name| {
        fields.push(SqlCatalogField {
            schema: "main".into(),
            table: table.into(),
            name,
        });
    })?;
    Ok(SqlCatalog {
        default_schema: Some("main".into()),
        fields,
    })
}

/// 按表名和字段序号读取 main 目录。表名借用当前行，调用方可按表收集。
pub fn visit_sqlite_catalog(profile: &Profile, mut visit: impl FnMut(&str, String)) -> Result<()> {
    let db = open_database(&Path::new(&profile.path).canonicalize()?, true, true)?;
    let mut stmt = db.prepare(
        "SELECT m.name, c.name
         FROM main.sqlite_schema AS m, pragma_table_xinfo(m.name, 'main') AS c
         WHERE m.type IN ('table', 'view') AND m.name NOT GLOB 'sqlite_*' AND c.hidden != 1
         ORDER BY m.name, c.cid",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let table = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        visit(table, row.get(1)?);
    }
    Ok(())
}

pub fn execute(profile: &Profile, sql: &str, stop: Arc<AtomicBool>) -> Result<QueryOutput> {
    let mut session = SqliteSession::open(profile)?;
    let mut output = session.execute(sql, stop)?;
    output.rolled_back = session.in_transaction();
    session.rollback()?;
    Ok(output)
}

/// 根据编辑器的 UTF-16 光标位置选择一条完整的 SQLite 语句。
pub fn sqlite_current_statement(sql: &str, cursor: usize) -> Result<String> {
    let mut bytes = CString::new(sql)
        .map_err(|_| Error::Invalid("SQL 包含空字符".into()))?
        .into_bytes_with_nul();
    let mut start = 0;
    let mut last = "";
    let mut offset = 0;
    for (position, character) in sql.char_indices() {
        offset += character.len_utf16();
        if character != ';' {
            continue;
        }
        let end = position + 1;
        let following = bytes[end];
        bytes[end] = 0;
        // SAFETY: 缓冲区在调用期间有效，start 未越界，bytes[end] 提供终止符。
        let complete = unsafe { rusqlite::ffi::sqlite3_complete(bytes.as_ptr().add(start).cast()) };
        bytes[end] = following;
        if complete == 0 {
            continue;
        }
        let statement = &sql[start..end];
        if !sqlite_sql_content(statement).is_empty() {
            last = statement.trim_ascii();
            if cursor < offset {
                return Ok(last.to_owned());
            }
        }
        start = end;
    }
    let tail = &sql[start..];
    Ok(if sqlite_sql_content(tail).is_empty() {
        last
    } else {
        tail.trim_ascii()
    }
    .to_owned())
}

fn sqlite_sql_content(mut sql: &str) -> &str {
    loop {
        sql = sql.trim_start_matches(|character: char| {
            character.is_ascii_whitespace() || matches!(character, '\u{000b}' | '\u{feff}' | ';')
        });
        if let Some(comment) = sql.strip_prefix("--") {
            sql = comment.split_once('\n').map_or("", |(_, rest)| rest);
        } else if let Some(comment) = sql.strip_prefix("/*") {
            sql = comment.split_once("*/").map_or("", |(_, rest)| rest);
        } else {
            return sql;
        }
    }
}

fn execute_on(
    db: &mut Connection,
    sql: &str,
    stop: Arc<AtomicBool>,
    batch_ready: &mut RowBatch<'_>,
) -> Result<QueryOutput> {
    let start = Instant::now();
    let interrupt = Arc::clone(&stop);
    db.progress_handler(1_000, Some(move || interrupt.load(Ordering::Relaxed)))?;
    let mut results = Vec::new();
    let mut results_truncated = false;
    let mut completed = 0;
    let mut remaining = RESULT_BYTES;
    let execution = (|| -> Result<bool> {
        let mut batch = Batch::new(db, sql);
        loop {
            let Some(mut stmt) = batch.next()? else {
                return Ok(false);
            };
            if stop.load(Ordering::Relaxed) {
                return Ok(true);
            }
            if results.len() >= RESULT_SETS {
                results_truncated = true;
                if stmt.column_count() == 0 {
                    stmt.execute([])?;
                } else {
                    let mut rows = stmt.query([])?;
                    while rows.next()?.is_some() {}
                }
                completed += 1;
                continue;
            }
            let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
            let width = columns.len();
            let readonly = stmt.readonly();
            let mut result = ResultSet {
                columns,
                rows: Vec::new(),
                affected: None,
                truncated: false,
            };
            if width == 0 {
                let before = db.total_changes();
                stmt.execute([])?;
                result.affected = Some(db.total_changes() - before);
            } else {
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    if result.truncated {
                        continue;
                    }
                    if result.rows.len() == ROW_LIMIT {
                        result.truncated = true;
                    } else if let Some(cells) = collect_row(row, width, &mut remaining)? {
                        result.rows.push(cells);
                        let end = result.rows.len();
                        if readonly && end.is_multiple_of(BATCH_ROWS) {
                            batch_ready(results.len(), &result, end - BATCH_ROWS..end);
                        }
                    } else {
                        result.truncated = true;
                    }
                    if result.truncated && readonly {
                        break;
                    }
                }
                let end = result.rows.len();
                let sent = if readonly {
                    end / BATCH_ROWS * BATCH_ROWS
                } else {
                    end
                };
                if sent < end {
                    batch_ready(results.len(), &result, sent..end);
                }
            }
            results.push(result);
            completed += 1;
        }
    })();
    let cancelled = match &execution {
        Ok(stopped) => *stopped,
        Err(Error::Sqlite(rusqlite::Error::SqliteFailure(error, _))) => {
            error.code == rusqlite::ErrorCode::OperationInterrupted && stop.load(Ordering::Relaxed)
        }
        Err(_) => false,
    };
    db.progress_handler(0, None::<fn() -> bool>)?;
    Ok(QueryOutput {
        elapsed_ms: start.elapsed().as_millis() as u64,
        cancelled,
        results,
        results_truncated,
        completed_statements: Some(completed),
        stopped_at_statement: (cancelled || execution.is_err()).then_some(completed + 1),
        error: if cancelled {
            None
        } else {
            execution.err().map(|error| error.to_string())
        },
        rolled_back: false,
        outcome_unknown: false,
    })
}

/// 只在用户选定的新文件中创建示例，已有文件绝不覆盖。
pub fn create_sample_file(path: &Path) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| Error::Invalid("示例目录无效".into()))?;
    let temp = tempfile::NamedTempFile::new_in(parent)?;
    {
        let db = Connection::open(temp.path())?;
        db.execute_batch(
            "BEGIN;
             CREATE TABLE customers (id INTEGER PRIMARY KEY, name TEXT NOT NULL, city TEXT);
             CREATE TABLE products (id INTEGER PRIMARY KEY, name TEXT NOT NULL, price NUMERIC);
             CREATE TABLE orders (id INTEGER PRIMARY KEY, customer_id INTEGER REFERENCES customers(id),
                 product_id INTEGER REFERENCES products(id), quantity INTEGER, status TEXT, note TEXT);
             INSERT INTO customers VALUES (1,'小林','杭州'),(2,'小陈','上海'),(3,'小周','广州');
             INSERT INTO products VALUES (1,'笔记本',19.90),(2,'咖啡杯',39.00),(3,'台灯',128.00);
             WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<120)
             INSERT INTO orders SELECT n, n%3+1, (n/3)%3+1, n%5+1,
                 CASE n%3 WHEN 0 THEN '待支付' WHEN 1 THEN '已支付' ELSE '已发货' END,
                 CASE n%4 WHEN 0 THEN '加急' WHEN 1 THEN '' END FROM seq;
             CREATE VIEW order_details AS SELECT o.id,c.name AS customer,p.name AS product,
                 o.quantity,round(p.price*o.quantity,2) AS amount,o.status,o.note
                 FROM orders o JOIN customers c ON c.id=o.customer_id JOIN products p ON p.id=o.product_id;
             COMMIT;",
        )?;
    }
    temp.persist_noclobber(path).map_err(|e| e.error)?;
    Ok(())
}

#[test]
fn sample_is_queryable_and_never_overwrites_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("example.db");
    create_sample_file(&file).unwrap();
    let db = Connection::open(&file).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM order_details", [], |row| row
            .get::<_, i32>(0))
            .unwrap(),
        120
    );
    db.execute("DELETE FROM orders WHERE id=1", []).unwrap();
    drop(db);
    assert!(create_sample_file(&file).is_err());
    assert_eq!(
        Connection::open(file)
            .unwrap()
            .query_row("SELECT count(*) FROM orders", [], |row| row
                .get::<_, i32>(0))
            .unwrap(),
        119
    );
}

impl AsRef<str> for Cell {
    fn as_ref(&self) -> &str {
        self.display()
    }
}

pub fn write_csv<T: AsRef<str>>(
    writer: impl std::io::Write,
    columns: &[String],
    rows: &[Vec<T>],
) -> Result<()> {
    let mut csv = csv::Writer::from_writer(writer);
    csv.write_record(columns)?;
    for row in rows {
        csv.write_record(row.iter().map(AsRef::as_ref))?;
    }
    csv.flush()?;
    Ok(())
}

pub(crate) fn collect_row(
    row: &rusqlite::Row<'_>,
    width: usize,
    remaining: &mut usize,
) -> Result<Option<Vec<Cell>>> {
    let mut cells = Vec::with_capacity(width);
    let mut size = 8usize;
    for index in 0..width {
        let value = row.get_ref(index)?;
        size = size.saturating_add(match value {
            ValueRef::Text(data) => data.len().saturating_mul(6).saturating_add(32),
            ValueRef::Blob(data) => data.len().saturating_mul(2).saturating_add(32),
            _ => 64,
        });
        if size > *remaining {
            return Ok(None);
        }
        cells.push(match value {
            ValueRef::Null => Cell::Null,
            ValueRef::Integer(value) => Cell::Integer(value.to_string()),
            ValueRef::Real(value) => Cell::Real(value.to_string()),
            ValueRef::Text(value) => Cell::Text(String::from_utf8_lossy(value).into_owned()),
            ValueRef::Blob(value) => blob(value),
        });
    }
    *remaining -= size;
    Ok(Some(cells))
}

pub(crate) fn blob(value: &[u8]) -> Cell {
    use std::fmt::Write;
    let mut hex = String::with_capacity(value.len() * 2 + 2);
    hex.push_str("0x");
    for byte in value {
        let _ = write!(hex, "{byte:02x}");
    }
    Cell::Blob(hex)
}
