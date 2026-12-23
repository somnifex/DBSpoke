use std::collections::HashSet;

use crate::{
    Cell, Change, Error, GridWriteMode, NetworkCredentials, NetworkTarget, Profile, Result,
    TableData,
    grid::{PAGE_BYTES, PAGE_SIZE, TableColumn, grid_blob_hex, identifier},
    oracle::{Connection, metadata, object_params},
};

async fn columns(
    db: &mut Connection,
    owner: &str,
    table: &str,
    read_only: bool,
) -> Result<(Vec<TableColumn>, Option<&'static str>)> {
    let sql = "SELECT a.COLUMN_NAME, a.DATA_TYPE,
                CASE WHEN EXISTS (
                    SELECT 1 FROM ALL_CONSTRAINTS p JOIN ALL_CONS_COLUMNS k
                      ON k.OWNER = p.OWNER AND k.CONSTRAINT_NAME = p.CONSTRAINT_NAME
                    WHERE p.OWNER = a.OWNER AND p.TABLE_NAME = a.TABLE_NAME
                      AND p.CONSTRAINT_TYPE = 'P' AND p.STATUS = 'ENABLED' AND p.VALIDATED = 'VALIDATED'
                      AND p.DEFERRABLE = 'NOT DEFERRABLE' AND k.COLUMN_NAME = a.COLUMN_NAME
                ) THEN '1' ELSE '0' END,
                CASE WHEN a.VIRTUAL_COLUMN = 'NO' AND NOT EXISTS (
                    SELECT 1 FROM ALL_TAB_IDENTITY_COLS i WHERE i.OWNER = a.OWNER
                      AND i.TABLE_NAME = a.TABLE_NAME AND i.COLUMN_NAME = a.COLUMN_NAME
                      AND i.GENERATION_TYPE = 'ALWAYS'
                ) THEN '1' ELSE '0' END,
                CASE WHEN EXISTS (
                    SELECT 1 FROM ALL_TABLES t WHERE t.OWNER = a.OWNER AND t.TABLE_NAME = a.TABLE_NAME
                      AND t.TEMPORARY = 'N' AND NOT EXISTS (
                        SELECT 1 FROM ALL_EXTERNAL_TABLES e WHERE e.OWNER = t.OWNER AND e.TABLE_NAME = t.TABLE_NAME
                      )
                ) THEN '1' ELSE '0' END
               FROM ALL_TAB_COLS a WHERE a.OWNER = :1 AND a.TABLE_NAME = :2
                AND a.HIDDEN_COLUMN = 'NO' ORDER BY a.COLUMN_ID";
    let fields = metadata::<5>(db, sql, &object_params(owner, table)).await?;
    let Some([_, _, _, _, writable]) = fields.first() else {
        return Err(invalid("对象不存在或没有可见字段"));
    };
    let reason = if read_only {
        Some("连接已设为只读")
    } else if writable != "1" {
        Some("此对象类型仅支持预览")
    } else if fields.iter().all(|field| field[2] != "1") {
        Some("表没有可用于定位行的主键")
    } else if fields.iter().any(|field| !supported(&field[1])) {
        Some("此表包含尚未支持网格写入的 Oracle 数据类型")
    } else {
        None
    };
    let columns = fields
        .into_iter()
        .map(|[name, declared_type, key, writable, _]| TableColumn {
            name,
            declared_type,
            primary_key: key == "1",
            writable: writable == "1" && reason.is_none(),
        })
        .collect();
    Ok((columns, reason))
}

fn supported(kind: &str) -> bool {
    matches!(
        kind,
        "NUMBER"
            | "FLOAT"
            | "CHAR"
            | "NCHAR"
            | "VARCHAR2"
            | "NVARCHAR2"
            | "RAW"
            | "DATE"
            | "CLOB"
            | "NCLOB"
            | "BLOB"
    )
}

pub(crate) async fn browse(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
    owner: &str,
    table: &str,
    offset: u32,
    read_only: bool,
) -> Result<TableData> {
    let mut db = Connection::open(target, credentials).await?;
    db.query("SET TRANSACTION READ ONLY", &[], 0, 0).await?;
    let (columns, reason) = columns(&mut db, owner, table, read_only).await?;
    let keys: Vec<_> = columns
        .iter()
        .filter(|column| column.primary_key)
        .map(|column| identifier(&column.name))
        .collect();
    let order = if keys.is_empty() {
        String::new()
    } else {
        format!(" ORDER BY {}", keys.join(", "))
    };
    let sql = format!(
        "SELECT {} FROM {}{order} OFFSET :1 ROWS FETCH NEXT :2 ROWS ONLY",
        projection(&columns),
        relation(owner, table)
    );
    let result = db
        .query(
            &sql,
            &[
                Cell::Integer(offset.to_string()),
                Cell::Integer((PAGE_SIZE + 1).to_string()),
            ],
            PAGE_SIZE,
            PAGE_BYTES,
        )
        .await?;
    Ok(TableData {
        table_revision: None,
        grid_access: None,
        columns,
        rows: result.rows,
        editable: reason.is_none(),
        read_only_reason: reason,
        has_more: result.truncated,
        write_mode: reason.is_none().then_some(GridWriteMode::Atomic),
        supports_time_range: false,
    })
}

pub(crate) async fn apply(
    profile: &Profile,
    owner: &str,
    table: &str,
    expected: &[String],
    changes: Vec<Change>,
) -> Result<usize> {
    if profile.read_only {
        return Err(invalid("此连接为只读"));
    }
    if changes.len() > PAGE_SIZE * 2 {
        return Err(invalid("单次提交的行数超过上限"));
    }
    let target = profile
        .network
        .as_ref()
        .filter(|target| target.driver.uses_oracle())
        .ok_or_else(|| invalid("请选择 Oracle 连接"))?;
    let mut db = Connection::open(target, &profile.network_credentials()?).await?;
    let relation = relation(owner, table);
    db.query(
        &format!("LOCK TABLE {relation} IN ROW EXCLUSIVE MODE NOWAIT"),
        &[],
        0,
        0,
    )
    .await?;
    let result = apply_locked(&mut db, owner, table, &relation, expected, &changes).await;
    if let Err(error) = result {
        let _ = db.query("ROLLBACK", &[], 0, 0).await;
        return Err(error);
    }
    db.query("COMMIT", &[], 0, 0)
        .await
        .map_err(|error| match error {
            Error::ConnectionLost => Error::GridCommitUnknown,
            error => error,
        })?;
    Ok(changes.len())
}

async fn apply_locked(
    db: &mut Connection,
    owner: &str,
    table: &str,
    relation: &str,
    expected: &[String],
    changes: &[Change],
) -> Result<()> {
    let (columns, reason) = columns(db, owner, table, false).await?;
    if let Some(reason) = reason {
        return Err(invalid(reason));
    }
    if columns.iter().map(|column| &column.name).ne(expected) {
        return Err(invalid("表结构已变更，请刷新后编辑"));
    }
    for (index, change) in changes.iter().enumerate() {
        apply_one(db, relation, &columns, change)
            .await
            .map_err(|error| error.at_grid_change(index))?;
    }
    Ok(())
}

async fn apply_one(
    db: &mut Connection,
    relation: &str,
    columns: &[TableColumn],
    change: &Change,
) -> Result<()> {
    let (fields, original) = match change {
        Change::Insert { values } => (values.as_slice(), None),
        Change::Update { values, original } => (values.as_slice(), Some(original)),
        Change::Delete { original } => (&[][..], Some(original)),
    };
    let mut args = Vec::new();
    let mut seen = HashSet::new();
    let mut assignments = Vec::new();
    for field in fields {
        let column = columns
            .get(field.column)
            .filter(|column| column.writable)
            .ok_or_else(|| invalid("字段不可编辑"))?;
        if !seen.insert(field.column) {
            return Err(invalid("字段重复"));
        }
        assignments.push((
            identifier(&column.name),
            bind(&mut args, column, &field.value)?,
        ));
    }
    let sql = if let Some(original) = original {
        if original.len() != columns.len() {
            return Err(invalid("原始行结构已变更"));
        }
        let (where_row, keys) = key_predicate(columns, original)?;
        let locking = format!(
            "SELECT {} FROM {relation} WHERE {where_row} FOR UPDATE NOWAIT",
            projection(columns)
        );
        let actual = db.query(&locking, &keys, 2, PAGE_BYTES).await?;
        if actual.truncated || actual.rows.as_slice() != std::slice::from_ref(original) {
            return Err(invalid("行已变化、已删除或不可写，本批变更已回滚"));
        }
        let mut predicates = Vec::new();
        for (column, value) in columns
            .iter()
            .zip(original)
            .filter(|(column, _)| column.primary_key)
        {
            predicates.push(format!(
                "{} = {}",
                identifier(&column.name),
                bind(&mut args, column, value)?
            ));
        }
        let predicate = predicates.join(" AND ");
        if matches!(change, Change::Delete { .. }) {
            format!("DELETE FROM {relation} WHERE {predicate}")
        } else {
            if assignments.is_empty() {
                return Err(invalid("请选择要修改的字段"));
            }
            let set = assignments
                .into_iter()
                .map(|(name, value)| format!("{name} = {value}"))
                .collect::<Vec<_>>();
            format!("UPDATE {relation} SET {} WHERE {predicate}", set.join(", "))
        }
    } else if assignments.is_empty() {
        let column = columns
            .iter()
            .find(|column| column.writable)
            .ok_or_else(|| invalid("此表没有可编辑字段"))?;
        format!(
            "INSERT INTO {relation} ({}) VALUES (DEFAULT)",
            identifier(&column.name)
        )
    } else {
        let (names, values): (Vec<_>, Vec<_>) = assignments.into_iter().unzip();
        format!(
            "INSERT INTO {relation} ({}) VALUES ({})",
            names.join(", "),
            values.join(", ")
        )
    };
    if db.query(&sql, &args, 0, 0).await?.affected != Some(1) {
        return Err(invalid("行已变化、已删除或不可写，本批变更已回滚"));
    }
    Ok(())
}

fn key_predicate(columns: &[TableColumn], original: &[Cell]) -> Result<(String, Vec<Cell>)> {
    let mut args = Vec::new();
    let mut predicates = Vec::new();
    for (column, value) in columns
        .iter()
        .zip(original)
        .filter(|(column, _)| column.primary_key)
    {
        if matches!(value, Cell::Null) {
            return Err(invalid("当前行的主键包含 NULL"));
        }
        predicates.push(format!(
            "{} = {}",
            identifier(&column.name),
            bind(&mut args, column, value)?
        ));
    }
    Ok((predicates.join(" AND "), args))
}

fn bind(args: &mut Vec<Cell>, column: &TableColumn, value: &Cell) -> Result<String> {
    let position = format!(":{}", args.len() + 1);
    if matches!(value, Cell::Null) {
        args.push(Cell::Null);
        return Ok(position);
    }
    let text = value.display();
    let value = match column.declared_type.as_str() {
        "NUMBER" | "FLOAT" => Cell::Decimal(text.into()),
        "RAW" | "BLOB" => Cell::Blob(format!("0x{}", grid_blob_hex(text)?)),
        _ => Cell::Text(text.into()),
    };
    args.push(value);
    Ok(match column.declared_type.as_str() {
        "DATE" => format!("TO_DATE({position}, 'YYYY-MM-DD HH24:MI:SS')"),
        "BLOB" => format!("TO_BLOB({position})"),
        "CLOB" => format!("TO_CLOB({position})"),
        "NCLOB" => format!("TO_NCLOB({position})"),
        _ => position,
    })
}

fn projection(columns: &[TableColumn]) -> String {
    columns
        .iter()
        .map(|column| identifier(&column.name))
        .collect::<Vec<_>>()
        .join(", ")
}

fn relation(owner: &str, table: &str) -> String {
    format!("{}.{}", identifier(owner), identifier(table))
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
