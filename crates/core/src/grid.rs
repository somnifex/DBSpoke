use std::{fs::File, path::Path};

use rusqlite::{Connection, TransactionBehavior, params_from_iter, types::Value};
use serde::{Deserialize, Serialize};

use crate::{Cell, Error, ObjectColumn, Profile, Result, sqlite};

pub(crate) const PAGE_SIZE: usize = 100;
pub(crate) const PAGE_BYTES: usize = 4 * 1024 * 1024;

// 按键合并的表要保护「读原值、写入、读回」全过程。不同连接以表版本共享锁。
pub(crate) fn lock_table(workspace: &Path, revision: &str) -> Result<File> {
    crate::store::lock_write(
        workspace,
        "grid-locks",
        revision,
        "此表正在另一个网格中提交，本次未写入。请等提交结束后核对变更。",
    )
}

impl Error {
    pub(crate) fn at_grid_change(self, index: usize) -> Self {
        match self {
            Self::GridCommitUnknown => self,
            _ => Self::GridChange {
                index,
                message: self.to_string(),
            },
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableData {
    pub(crate) columns: Vec<TableColumn>,
    pub(crate) rows: Vec<Vec<Cell>>,
    pub(crate) editable: bool,
    pub(crate) read_only_reason: Option<&'static str>,
    pub(crate) has_more: bool,
    pub(crate) write_mode: Option<GridWriteMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) table_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) grid_access: Option<GridAccess>,
    pub(crate) supports_time_range: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GridAccess {
    /// 新增时指定、已有行禁止更改的主键或唯一键。
    pub(crate) fixed_key: Vec<String>,
    pub(crate) insert: bool,
    pub(crate) update: bool,
    pub(crate) delete: bool,
    /// 仅允许更新这些列，未提供时沿用各列的可写性。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) update_fields: Option<Vec<String>>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum GridWriteMode {
    Atomic,
    PerRow,
}

#[derive(Serialize)]
#[serde(tag = "mode", rename_all = "camelCase")]
pub enum GridCommit {
    Atomic { applied: usize },
    PerRow { rows: Vec<GridRowOutcome> },
    Unknown { message: String },
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum GridRowOutcome {
    Applied,
    Failed { message: String },
    Unknown { message: String },
    Skipped,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TableColumn {
    pub(crate) name: String,
    pub(crate) declared_type: String,
    pub(crate) primary_key: bool,
    pub(crate) writable: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Change {
    Insert {
        values: Vec<FieldValue>,
    },
    Update {
        original: Vec<Cell>,
        values: Vec<FieldValue>,
    },
    Delete {
        original: Vec<Cell>,
    },
}

#[derive(Deserialize)]
pub struct FieldValue {
    pub(crate) column: usize,
    pub(crate) value: Cell,
}

pub(crate) struct RowValues<'a> {
    pub(crate) original: Option<&'a [Cell]>,
    pub(crate) changes: Vec<Option<&'a Cell>>,
}

impl GridAccess {
    pub(crate) fn check_permissions(&self, columns: &[TableColumn], change: &Change) -> Result<()> {
        let allowed = match change {
            Change::Insert { .. } => self.insert,
            Change::Update { .. } => self.update,
            Change::Delete { .. } => self.delete,
        };
        if !allowed {
            return Err(Error::Invalid("当前账号缺少此操作的写入权限".into()));
        }
        if let (Change::Update { values, .. }, Some(fields)) = (change, &self.update_fields) {
            for value in values {
                let column = columns
                    .get(value.column)
                    .ok_or_else(|| Error::Invalid("字段已变化".into()))?;
                if !fields.contains(&column.name) {
                    return Err(Error::Invalid("当前账号没有此字段的更新权限".into()));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn validate<'a>(
        &self,
        columns: &[TableColumn],
        change: &'a Change,
    ) -> Result<RowValues<'a>> {
        self.check_permissions(columns, change)?;
        let (original, fields) = match change {
            Change::Insert { values } => (None, values.as_slice()),
            Change::Update { original, values } => (Some(original.as_slice()), values.as_slice()),
            Change::Delete { original } => (Some(original.as_slice()), &[][..]),
        };
        if original.is_some_and(|row| row.len() != columns.len()) {
            return Err(Error::Invalid("原始行字段数量不一致".into()));
        }
        if fields.is_empty() && !matches!(change, Change::Delete { .. }) {
            return Err(Error::Invalid("请输入要写入的值".into()));
        }
        let mut changes = vec![None; columns.len()];
        for field in fields {
            let slot = changes
                .get_mut(field.column)
                .ok_or_else(|| Error::Invalid("字段已变化".into()))?;
            if slot.replace(&field.value).is_some() {
                return Err(Error::Invalid("字段重复".into()));
            }
            if original.is_some() && self.fixed_key.contains(&columns[field.column].name) {
                return Err(Error::Invalid("已有行的键不可修改".into()));
            }
        }
        Ok(RowValues { original, changes })
    }
}

pub(crate) fn record_row(
    rows: &mut Vec<GridRowOutcome>,
    result: Result<GridRowOutcome>,
    total: usize,
) -> bool {
    let outcome = result.unwrap_or_else(|error| GridRowOutcome::Failed {
        message: error.to_string(),
    });
    let unknown = matches!(outcome, GridRowOutcome::Unknown { .. });
    rows.push(outcome);
    if unknown {
        rows.resize_with(total, || GridRowOutcome::Skipped);
    }
    !unknown
}

// Hive、Trino 与 Presto 都能按这些标量列排序。排序列不作为唯一行标识。
pub(crate) fn scalar_order<'a>(
    columns: impl Iterator<Item = (&'a str, &'a str)>,
    quote: impl Fn(&str) -> String,
) -> String {
    let mut order = String::new();
    for (name, declared_type) in columns {
        let ty = declared_type.split(['(', ' ']).next().unwrap_or_default();
        if matches!(
            ty.to_ascii_lowercase().as_str(),
            "boolean"
                | "tinyint"
                | "smallint"
                | "int"
                | "integer"
                | "bigint"
                | "real"
                | "float"
                | "double"
                | "decimal"
                | "varchar"
                | "char"
                | "string"
                | "varbinary"
                | "binary"
                | "date"
                | "time"
                | "timestamp"
                | "uuid"
                | "ipaddress"
        ) {
            order.push_str(if order.is_empty() { " ORDER BY " } else { ", " });
            order.push_str(&quote(name));
        }
    }
    order
}

pub(crate) fn fits_decimal(raw: &str, precision: usize, scale: usize) -> bool {
    let digits = raw.strip_prefix('-').unwrap_or(raw);
    let (integer, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    !integer.is_empty()
        && integer
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
        && integer.trim_start_matches('0').len() <= precision.saturating_sub(scale)
        && fraction.len() <= scale
}

pub fn describe_table(profile: &Profile, table: &str) -> Result<Vec<ObjectColumn>> {
    let db = sqlite::open_database(Path::new(&profile.path), true, true)?;
    describe_columns(&db, table)
}

/// 仅供桌面授权页的一次连续字段检索。批间不持有读事务。
pub struct SqliteCatalog {
    db: Connection,
    id: String,
    path: String,
}

impl SqliteCatalog {
    pub fn open(profile: &Profile) -> Result<Self> {
        if profile.adapter().id != crate::AdapterId::Sqlite {
            return Err(invalid("请选择 SQLite 连接"));
        }
        Ok(Self {
            db: sqlite::open_database(Path::new(&profile.path), true, true)?,
            id: profile.id.clone(),
            path: profile.path.clone(),
        })
    }

    fn check_file(&self) -> Result<()> {
        // Windows 的 SQLite 句柄不共享删除权限。Unix 直接询问现有句柄，
        // 避免另开文件再关闭导致同进程的 POSIX 记录锁被释放。
        #[cfg(unix)]
        {
            let mut moved = 0;
            self.db
                .file_control(Some("main"), rusqlite::FileControl::HasMoved(&mut moved))?;
            if moved != 0 {
                return Err(invalid("数据库文件已变化，请重新打开 MCP 权限并核对目录"));
            }
        }
        Ok(())
    }

    pub fn describe(
        &mut self,
        profile: &Profile,
        tables: &[String],
    ) -> Result<Vec<Vec<ObjectColumn>>> {
        if profile.id != self.id
            || profile.path != self.path
            || profile.adapter().id != crate::AdapterId::Sqlite
        {
            return Err(invalid("连接已变化，请重新打开 MCP 权限并核对目录"));
        }
        if !(1..=20).contains(&tables.len()) {
            return Err(invalid("请选择同一 SQLite 连接中的 1 至 20 个对象"));
        }
        self.check_file()?;
        let tx = self.db.transaction()?;
        let columns = tables
            .iter()
            .map(|table| {
                describe_columns(&tx, table).map_err(|_| {
                    Error::Invalid(format!("无法读取「{table}」的字段，请重新核对目录后重试。"))
                })
            })
            .collect::<Result<_>>()?;
        tx.rollback()?;
        self.check_file()?;
        Ok(columns)
    }
}

fn describe_columns(db: &Connection, table: &str) -> Result<Vec<ObjectColumn>> {
    let (columns, _) = schema(db, table)?;
    Ok(columns
        .into_iter()
        .map(|column| ObjectColumn {
            name: column.name,
            declared_type: column.declared_type,
        })
        .collect())
}

pub fn browse_table(profile: &Profile, table: &str, offset: u32) -> Result<TableData> {
    let db = sqlite::open_database(Path::new(&profile.path), true, true)?;
    let (columns, kind) = schema(&db, table)?;
    let read_only_reason = if profile.read_only {
        Some("连接已设为只读")
    } else if kind != "table" {
        Some("此对象类型仅支持预览")
    } else if !columns.iter().any(|column| column.primary_key) {
        Some("表没有可用于定位行的主键")
    } else {
        None
    };
    let fields = columns
        .iter()
        .map(|column| identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ");
    let keys = columns
        .iter()
        .filter(|column| column.primary_key)
        .map(|column| identifier(&column.name))
        .collect::<Vec<_>>();
    let order = if keys.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", keys.join(", "))
    };
    let mut stmt = db.prepare(&format!(
        "SELECT {fields} FROM main.{}{order} LIMIT ? OFFSET ?",
        identifier(table)
    ))?;
    let mut cursor = stmt.query(((PAGE_SIZE + 1) as i64, i64::from(offset)))?;
    let mut rows = Vec::new();
    let mut budget = PAGE_BYTES;
    let mut has_more = false;
    while let Some(row) = cursor.next()? {
        if rows.len() == PAGE_SIZE {
            has_more = true;
            break;
        }
        match sqlite::collect_row(row, columns.len(), &mut budget)? {
            Some(cells) => rows.push(cells),
            None if rows.is_empty() => return Err(invalid("单行超过预览大小上限")),
            None => {
                has_more = true;
                break;
            }
        }
    }
    Ok(TableData {
        columns,
        rows,
        editable: read_only_reason.is_none(),
        read_only_reason,
        has_more,
        write_mode: read_only_reason.is_none().then_some(GridWriteMode::Atomic),
        table_revision: None,
        grid_access: None,
        supports_time_range: false,
    })
}

pub fn apply_changes(
    profile: &Profile,
    table: &str,
    expected_columns: &[String],
    changes: Vec<Change>,
) -> Result<usize> {
    if profile.read_only {
        return Err(invalid("此连接为只读"));
    }
    if changes.len() > PAGE_SIZE * 2 {
        return Err(invalid("单次提交的行数超过上限"));
    }
    let mut db = sqlite::open(Path::new(&profile.path), false)?;
    let transaction = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (columns, kind) = schema(&transaction, table)?;
    if kind != "table" || !columns.iter().any(|column| column.primary_key) {
        return Err(invalid("此对象没有可编辑的主键"));
    }
    if columns
        .iter()
        .map(|column| &column.name)
        .ne(expected_columns.iter())
    {
        return Err(invalid("表结构已变更，请刷新后编辑"));
    }
    let target = format!("main.{}", identifier(table));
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
    columns: &[TableColumn],
    change: &Change,
) -> Result<()> {
    let affected = match change {
        Change::Insert { values } => {
            let (names, params) = fields(columns, values)?;
            if names.is_empty() {
                transaction.execute(&format!("INSERT INTO {target} DEFAULT VALUES"), [])?
            } else {
                let placeholders = vec!["?"; names.len()].join(", ");
                transaction.execute(
                    &format!(
                        "INSERT INTO {target} ({}) VALUES ({placeholders})",
                        names.join(", ")
                    ),
                    params_from_iter(params),
                )?
            }
        }
        Change::Update { original, values } => {
            let (names, mut params) = fields(columns, values)?;
            if names.is_empty() {
                return Err(invalid("请选择要修改的字段"));
            }
            let assignments = names
                .iter()
                .map(|name| format!("{name} = ?"))
                .collect::<Vec<_>>()
                .join(", ");
            let predicate = compare_original(columns, original, &mut params)?;
            transaction.execute(
                &format!("UPDATE {target} SET {assignments} WHERE {predicate}"),
                params_from_iter(params),
            )?
        }
        Change::Delete { original } => {
            let mut params = Vec::new();
            let predicate = compare_original(columns, original, &mut params)?;
            transaction.execute(
                &format!("DELETE FROM {target} WHERE {predicate}"),
                params_from_iter(params),
            )?
        }
    };
    if affected != 1 {
        return Err(invalid("行已变化或已删除，本批变更已回滚"));
    }
    Ok(())
}

pub(crate) fn schema(db: &Connection, table: &str) -> Result<(Vec<TableColumn>, String)> {
    let kind = db.query_row(
        "SELECT type FROM pragma_table_list WHERE schema = 'main' AND name = ? AND name NOT GLOB 'sqlite_*' AND type IN ('table', 'view', 'virtual')",
        [table], |row| row.get(0),
    )?;
    let mut stmt = db.prepare("SELECT name, type, pk, hidden FROM pragma_table_xinfo(?, 'main') WHERE hidden != 1 ORDER BY cid")?;
    let columns = stmt
        .query_map([table], |row| {
            Ok(TableColumn {
                name: row.get(0)?,
                declared_type: row.get(1)?,
                primary_key: row.get::<_, i32>(2)? > 0,
                writable: row.get::<_, i32>(3)? == 0,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok((columns, kind))
}

fn fields(columns: &[TableColumn], values: &[FieldValue]) -> Result<(Vec<String>, Vec<Value>)> {
    let mut seen = std::collections::HashSet::new();
    let mut names = Vec::new();
    let mut params = Vec::new();
    for field in values {
        let column = columns
            .get(field.column)
            .filter(|column| column.writable)
            .ok_or_else(|| invalid("字段不可编辑"))?;
        if !seen.insert(field.column) {
            return Err(invalid("字段重复"));
        }
        names.push(identifier(&column.name));
        params.push(bound(&field.value)?);
    }
    Ok((names, params))
}

fn compare_original(
    columns: &[TableColumn],
    original: &[Cell],
    params: &mut Vec<Value>,
) -> Result<String> {
    if original.len() != columns.len() {
        return Err(invalid("原始行结构已变更"));
    }
    let mut predicates = Vec::with_capacity(columns.len());
    for (column, cell) in columns.iter().zip(original) {
        if column.primary_key && matches!(cell, Cell::Null) {
            return Err(invalid("当前行的主键包含 NULL"));
        }
        let name = identifier(&column.name);
        let value = bound(cell)?;
        predicates.push(format!(
            "{name} COLLATE BINARY IS ? AND typeof({name}) = typeof(?)"
        ));
        params.push(value.clone());
        params.push(value);
    }
    // SQLite 限制表达式树深度。分组保留整行原值和类型比较，参数仍按列顺序绑定。
    Ok(predicates
        .chunks(32)
        .map(|chunk| format!("({})", chunk.join(" AND ")))
        .collect::<Vec<_>>()
        .join(" AND "))
}

fn bound(cell: &Cell) -> Result<Value> {
    let malformed = || invalid("字段值与类型不匹配");
    match cell {
        Cell::Null => Ok(Value::Null),
        Cell::Integer(value) => value.parse().map(Value::Integer).map_err(|_| malformed()),
        Cell::Real(value) => value
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite())
            .map(Value::Real)
            .ok_or_else(malformed),
        Cell::Text(value) | Cell::Decimal(value) => Ok(Value::Text(value.clone())),
        Cell::Blob(value) => decode_grid_blob(value).map(Value::Blob),
    }
}

pub(crate) fn grid_blob_hex(value: &str) -> Result<&str> {
    let hex = value
        .strip_prefix("0x")
        .ok_or_else(|| invalid("请输入以 0x 开头的十六进制值"))?;
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid("请输入完整的十六进制字节"));
    }
    Ok(hex)
}

pub(crate) fn decode_grid_blob(value: &str) -> Result<Vec<u8>> {
    let hex = grid_blob_hex(value)?;
    (0..hex.len())
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(&hex[index..index + 2], 16)
                .map_err(|_| invalid("无法读取十六进制字节"))
        })
        .collect()
}

pub(crate) fn identifier(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_permissions_and_column_updates_are_independent() {
        let columns = [
            TableColumn {
                name: "id".into(),
                declared_type: "LONG".into(),
                primary_key: true,
                writable: true,
            },
            TableColumn {
                name: "label".into(),
                declared_type: "VARYING".into(),
                primary_key: false,
                writable: true,
            },
        ];
        let access = GridAccess {
            fixed_key: vec![],
            insert: true,
            update: true,
            delete: false,
            update_fields: Some(vec!["label".into()]),
        };
        let fields = |column| {
            vec![FieldValue {
                column,
                value: Cell::Integer("2".into()),
            }]
        };
        let update = |column| Change::Update {
            original: vec![Cell::Integer("1".into()), Cell::Null],
            values: fields(column),
        };
        assert!(access.validate(&columns, &update(1)).is_ok());
        assert!(
            access
                .check_permissions(&columns, &update(0))
                .unwrap_err()
                .to_string()
                .contains("字段的更新权限")
        );
        assert!(access.check_permissions(&columns, &update(2)).is_err());
        assert!(
            access
                .validate(&columns, &Change::Insert { values: fields(0) })
                .is_ok()
        );
        assert!(
            access
                .check_permissions(&columns, &Change::Insert { values: vec![] })
                .is_ok()
        );
        assert!(
            access
                .check_permissions(&columns, &Change::Delete { original: vec![] })
                .is_err()
        );

        let insert_only = GridAccess {
            update: false,
            update_fields: Some(vec![]),
            ..access
        };
        assert!(
            insert_only
                .validate(&columns, &Change::Insert { values: fields(0) })
                .is_ok()
        );
        assert!(insert_only.check_permissions(&columns, &update(1)).is_err());
        let delete_only = GridAccess {
            insert: false,
            delete: true,
            ..insert_only
        };
        assert!(
            delete_only
                .validate(
                    &columns,
                    &Change::Delete {
                        original: vec![Cell::Null, Cell::Null]
                    }
                )
                .is_ok()
        );
        assert!(
            delete_only
                .check_permissions(&columns, &Change::Insert { values: fields(0) })
                .is_err()
        );
    }

    #[test]
    fn grid_table_lock_coordinates_processes_and_releases_on_close() {
        const CHILD: &str = "DBSPOKE_TEST_GRID_LOCK_WORKSPACE";
        if let Some(path) = std::env::var_os(CHILD) {
            let error = lock_table(Path::new(&path), "first").unwrap_err();
            assert!(error.to_string().contains("本次未写入"));
            let _other = lock_table(Path::new(&path), "second").unwrap();
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workspace.sqlite3");
        let guard = lock_table(&path, "first").unwrap();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "grid::tests::grid_table_lock_coordinates_processes_and_releases_on_close",
            ])
            .env(CHILD, &path)
            .output()
            .unwrap();
        assert!(child.status.success(), "{child:?}");
        assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
        drop(guard);
        let _retry = lock_table(&path, "first").unwrap();
    }

    #[test]
    fn wide_rows_keep_full_conflict_checks_and_rollback() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("wide.sqlite3");
        let db = Connection::open(&path).unwrap();
        let profile = Profile::sqlite(
            "wide".into(),
            "test".into(),
            path.to_string_lossy().into_owned(),
            false,
        );
        for width in [499, 500, 501, 600, 1000, 2000] {
            let names = (0..width).map(|i| format!("c{i}")).collect::<Vec<_>>();
            let last = names.last().unwrap();
            db.execute_batch(&format!(
                "CREATE TABLE wide (c0 INTEGER PRIMARY KEY, {});
                INSERT INTO wide (c0,c1,c2,{last}) VALUES (1,'text',X'0011',5),(2,NULL,NULL,5);",
                names[1..].join(",")
            ))
            .unwrap();
            let rows = browse_table(&profile, "wide", 0).unwrap().rows;
            let update = || Change::Update {
                original: rows[0].clone(),
                values: vec![FieldValue {
                    column: 1,
                    value: Cell::Text("changed".into()),
                }],
            };
            let delete = || Change::Delete {
                original: rows[1].clone(),
            };
            db.execute_batch(&format!("UPDATE wide SET {last}=5.0 WHERE c0=2"))
                .unwrap();
            assert!(apply_changes(&profile, "wide", &names, vec![update(), delete()]).is_err());
            assert_eq!(
                db.query_row("SELECT c1 FROM wide WHERE c0=1", [], |r| r
                    .get::<_, String>(0))
                    .unwrap(),
                "text"
            );
            db.execute_batch(&format!("UPDATE wide SET {last}=5 WHERE c0=2"))
                .unwrap();
            assert_eq!(
                apply_changes(&profile, "wide", &names, vec![update(), delete()]).unwrap(),
                2
            );
            db.execute_batch("DROP TABLE wide").unwrap();
        }
    }

    #[test]
    fn browses_and_commits_changes_atomically() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("grid.sqlite3");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            r#"CREATE TABLE "order""items" (
                   id INTEGER PRIMARY KEY,
                   note TEXT DEFAULT 'new' COLLATE NOCASE,
                   length INTEGER GENERATED ALWAYS AS (length(note)) VIRTUAL
               );
               INSERT INTO "order""items" (id, note) VALUES (1, 'one'), (2, NULL);
               CREATE VIEW items AS SELECT * FROM "order""items";"#,
        )
        .unwrap();
        let profile = Profile::sqlite(
            "grid".into(),
            "Grid".into(),
            path.to_string_lossy().into_owned(),
            false,
        );
        let table = "order\"items";
        let original = browse_table(&profile, table, 0).unwrap();
        assert_eq!(describe_table(&profile, table).unwrap()[2].name, "length");
        assert!(original.editable);
        assert!(!original.has_more);
        assert_eq!(original.rows.len(), 2);
        assert!(!original.columns[2].writable);
        assert!(!browse_table(&profile, "items", 0).unwrap().editable);

        let columns = original
            .columns
            .into_iter()
            .map(|column| column.name)
            .collect::<Vec<_>>();
        let update = || Change::Update {
            original: original.rows[0].clone(),
            values: vec![
                FieldValue {
                    column: 0,
                    value: Cell::Integer("10".into()),
                },
                FieldValue {
                    column: 1,
                    value: Cell::Null,
                },
            ],
        };
        db.execute(r#"UPDATE "order""items" SET note = 'ONE' WHERE id = 1"#, [])
            .unwrap();
        let error = apply_changes(
            &profile,
            table,
            &columns,
            vec![
                Change::Delete {
                    original: original.rows[1].clone(),
                },
                update(),
            ],
        )
        .unwrap_err();
        assert!(matches!(error, Error::GridChange { index: 1, .. }));
        assert!(error.to_string().contains("已回滚"));
        assert_eq!(browse_table(&profile, table, 0).unwrap().rows.len(), 2);

        db.execute(r#"UPDATE "order""items" SET note = 'one' WHERE id = 1"#, [])
            .unwrap();
        let committed = apply_changes(
            &profile,
            table,
            &columns,
            vec![
                update(),
                Change::Delete {
                    original: original.rows[1].clone(),
                },
                Change::Insert { values: Vec::new() },
            ],
        )
        .unwrap();
        assert_eq!(committed, 3);
        let rows = browse_table(&profile, table, 0).unwrap().rows;
        assert_eq!(rows.len(), 2);
        assert!(matches!(&rows[0][0], Cell::Integer(value) if value == "10"));
        assert!(matches!(rows[0][1], Cell::Null));
        assert!(matches!(&rows[1][1], Cell::Text(value) if value == "new"));
    }
}
