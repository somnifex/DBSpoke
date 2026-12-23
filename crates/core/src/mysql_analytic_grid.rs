use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use sqlx::{AssertSqlSafe, MySqlConnection, Row};

use crate::{
    Cell, Change, Driver, Error, GridCommit, GridRowOutcome, GridWriteMode, Result, TableData,
    grid::{self, GridAccess, RowValues, TableColumn},
    mysql_analytics::{AnalyticKey, definition, parse_key},
    mysql_grid::identifier,
    network::{
        BrowseOrder, browse_rows, browse_sql, database_error, mysql_columns, mysql_string_literal,
        mysql_value, preview_columns,
    },
};

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

struct Snapshot {
    revision: String,
    versions: Vec<u64>,
}

// 建表时间只有秒精度。以 DDL 和分区 ID 识别同名重建，版本只用于观察一次写入。
async fn snapshot(db: &mut MySqlConnection, relation: &str, ddl: &str) -> Result<Snapshot> {
    let rows = sqlx::raw_sql(AssertSqlSafe(format!("SHOW PARTITIONS FROM {relation}")))
        .fetch_all(db)
        .await
        .map_err(database_error)?;
    let mut partitions = Vec::new();
    for row in rows {
        let number = |position: usize| -> Result<u64> {
            row.try_get::<String, _>(position)
                .map_err(database_error)?
                .parse()
                .map_err(|_| invalid("无法识别分区版本"))
        };
        let state: String = row.try_get("State").map_err(database_error)?;
        if state != "NORMAL" {
            return Err(invalid("分区状态已变化，请刷新后编辑"));
        }
        partitions.push((number(0)?, number(2)?));
    }
    if partitions.is_empty() {
        return Err(invalid("没有可复核的分区"));
    }
    partitions.sort_unstable();
    let mut hash = Sha256::new();
    hash.update(ddl.as_bytes());
    let mut versions = Vec::new();
    for (id, version) in partitions {
        hash.update(id.to_be_bytes());
        versions.push(version);
    }
    Ok(Snapshot {
        revision: URL_SAFE_NO_PAD.encode(hash.finalize()),
        versions,
    })
}

async fn current(db: &mut MySqlConnection, relation: &str) -> Result<Snapshot> {
    let ddl = definition(db, relation).await?;
    snapshot(db, relation, &ddl).await
}

struct Model {
    access: GridAccess,
    columns: Vec<TableColumn>,
    revision: String,
    star_unique: bool,
}

async fn can_explain(db: &mut MySqlConnection, sql: String) -> Result<bool> {
    match sqlx::raw_sql(AssertSqlSafe(format!("EXPLAIN {sql}")))
        .execute(db)
        .await
    {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(error))
            if error
                .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
                .is_some_and(|error| error.number() == 5203) =>
        {
            Ok(false)
        }
        Err(error) => Err(database_error(error)),
    }
}

async fn access(
    db: &mut MySqlConnection,
    driver: Driver,
    relation: &str,
    table: &str,
    key: AnalyticKey,
    columns: &[TableColumn],
) -> Result<GridAccess> {
    let fixed_key = key.columns;
    if driver == Driver::Diros {
        // Doris 将 LOAD_PRIV 映射为 INSERT。EXPLAIN 在只有 SELECT 时也能成功。
        let table = mysql_string_literal(table);
        let grants = sqlx::raw_sql(AssertSqlSafe(format!(
            "SELECT privilege_type FROM information_schema.user_privileges WHERE grantee = CURRENT_USER()
             UNION ALL SELECT privilege_type FROM information_schema.schema_privileges
                WHERE grantee = CURRENT_USER() AND table_schema = DATABASE()
             UNION ALL SELECT privilege_type FROM information_schema.table_privileges
                WHERE grantee = CURRENT_USER() AND table_schema = DATABASE() AND table_name = {table}"
        ))).fetch_all(db).await.map_err(database_error)?;
        let load = grants
            .iter()
            .any(|row| row.try_get::<String, _>(0).is_ok_and(|p| p == "INSERT"));
        return Ok(GridAccess {
            fixed_key,
            insert: load,
            update: load,
            delete: load,
            update_fields: None,
        });
    }
    // StarRocks 3.5 的 information_schema 未列出表授权，EXPLAIN 用当前角色检查具体动作。
    let insert = can_explain(
        db,
        format!("INSERT INTO {relation} SELECT * FROM {relation} WHERE 1=0"),
    )
    .await?;
    let update = if !key.primary {
        insert
    } else if let Some(field) = columns.iter().find(|column| !column.primary_key) {
        let name = identifier(&field.name);
        can_explain(db, format!("UPDATE {relation} SET {name}={name} WHERE 1=0")).await?
    } else {
        false
    };
    let first = identifier(&fixed_key[0]);
    let delete = can_explain(db, format!("DELETE FROM {relation} WHERE {first} IS NULL")).await?;
    Ok(GridAccess {
        fixed_key,
        insert,
        update,
        delete,
        update_fields: None,
    })
}

async fn model(
    db: &mut MySqlConnection,
    driver: Driver,
    relation: &str,
    table: &str,
) -> Result<Model> {
    let ddl = definition(db, relation).await?;
    let key = parse_key(&ddl).ok_or_else(|| invalid("表缺少主键或唯一键"))?;
    let rows = sqlx::raw_sql(AssertSqlSafe(format!("DESC {relation}")))
        .fetch_all(&mut *db)
        .await
        .map_err(database_error)?;
    let mut columns = Vec::new();
    for row in rows {
        let name: String = row.try_get(0).map_err(database_error)?;
        let declared_type: String = row.try_get(1).map_err(database_error)?;
        let extra: Option<String> = row.try_get(5).map_err(database_error)?;
        if !matches!(
            kind(&declared_type),
            "tinyint"
                | "smallint"
                | "int"
                | "bigint"
                | "largeint"
                | "decimal"
                | "decimalv3"
                | "boolean"
                | "varchar"
                | "string"
                | "text"
                | "char"
                | "date"
                | "datetime"
                | "float"
                | "double"
        ) || extra
            .as_deref()
            .is_some_and(|value| value.to_ascii_uppercase().contains("GENERATED"))
        {
            return Err(invalid("含有无法逐列核对的字段"));
        }
        columns.push(TableColumn {
            primary_key: key.primary && key.columns.contains(&name),
            name,
            declared_type,
            writable: true,
        });
    }
    if !key
        .columns
        .iter()
        .all(|name| columns.iter().any(|c| &c.name == name))
    {
        return Err(invalid("缺少完整行键"));
    }
    let revision = snapshot(db, relation, &ddl).await?.revision;
    Ok(Model {
        star_unique: driver == Driver::Starrocks && !key.primary,
        access: access(db, driver, relation, table, key, &columns).await?,
        columns,
        revision,
    })
}

pub(crate) async fn browse(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
    table: &str,
    offset: u32,
    read_only: bool,
) -> Result<TableData> {
    let relation = format!("{}.{}", identifier(schema), identifier(table));
    let mut columns = preview_columns(mysql_columns(db, driver, schema, table).await?);
    let mut revision = None;
    let mut grid_access = None;
    let mut reason = Some("未确认完整主键或唯一键，翻页时行序可能变化");
    let mut order = BrowseOrder::Primary;
    let editable = if read_only {
        None
    } else {
        model(db, driver, &relation, table).await.ok()
    };
    if let Some(model) = editable.filter(|model| {
        model
            .columns
            .iter()
            .map(|c| &c.name)
            .eq(columns.iter().map(|c| &c.name))
    }) {
        order = BrowseOrder::Analytic(model.access.fixed_key.clone());
        columns = model.columns;
        if model.access.insert || model.access.update || model.access.delete {
            revision = Some(model.revision);
            reason = None;
        } else {
            reason = Some("当前账号没有可用的网格写入权限");
        }
        for column in &mut columns {
            column.writable = model.access.insert
                || (model.access.update && !model.access.fixed_key.contains(&column.name));
        }
        grid_access = Some(model.access);
    } else if let Ok(Some(key)) = crate::mysql_analytics::table_key(db, schema, table).await
        && key
            .columns
            .iter()
            .all(|name| columns.iter().any(|column| &column.name == name))
    {
        for column in &mut columns {
            column.primary_key = key.primary && key.columns.contains(&column.name);
        }
        reason = Some(match (read_only, key.primary) {
            (true, true) => "连接已设为只读，按主键排序",
            (true, false) => "连接已设为只读，按唯一键排序",
            (false, true) => "按主键排序，无法复核字段或分区，仅供预览",
            (false, false) => "按唯一键排序，无法复核字段或分区，仅供预览",
        });
        order = BrowseOrder::Analytic(key.columns.clone());
        grid_access = Some(GridAccess {
            fixed_key: key.columns,
            insert: false,
            update: false,
            delete: false,
            update_fields: None,
        });
    }
    let query = browse_sql(driver, schema, table, offset, &columns, order, "")?;
    let (rows, has_more) = browse_rows(
        sqlx::raw_sql(AssertSqlSafe(query)).fetch_many(&mut *db),
        mysql_value,
    )
    .await?;
    if let Some(expected) = &revision
        && &current(db, &relation).await?.revision != expected
    {
        return Err(invalid("表结构已变化，请重新读取"));
    }
    Ok(TableData {
        columns,
        rows,
        has_more,
        editable: reason.is_none(),
        read_only_reason: reason,
        write_mode: reason.is_none().then_some(GridWriteMode::PerRow),
        table_revision: revision,
        grid_access,
        supports_time_range: false,
    })
}

fn kind(declared: &str) -> &str {
    declared.split('(').next().unwrap_or(declared)
}

fn text_type(column: &TableColumn) -> bool {
    matches!(
        kind(&column.declared_type),
        "varchar" | "string" | "text" | "char"
    )
}

// 两个 FE 的预编译协议对 DML 支持不同。数值只允许受限的十进制语法，文本按 UTF-8 字节传递。
fn literal(column: &TableColumn, value: &Cell) -> Result<String> {
    if matches!(value, Cell::Null) {
        return Ok("NULL".into());
    }
    let raw = value.display();
    let ty = kind(&column.declared_type);
    let invalid_value = || {
        Error::Invalid(format!(
            "{} 的值不符合 {}",
            column.name, column.declared_type
        ))
    };
    let parameters = column
        .declared_type
        .split_once('(')
        .map(|(_, size)| size.trim_end_matches(')'));
    if text_type(column) {
        if let Some(maximum) = parameters.and_then(|size| size.parse::<usize>().ok())
            && raw.len() > maximum
        {
            return Err(invalid_value());
        }
        let hex = crate::sqlite::blob(raw.as_bytes());
        return Ok(format!("UNHEX('{}')", &hex.display()[2..]));
    }
    match ty {
        "boolean" => match raw.to_ascii_lowercase().as_str() {
            "true" | "1" => Ok("1".into()),
            "false" | "0" => Ok("0".into()),
            _ => Err(invalid_value()),
        },
        "date" | "datetime" => {
            let valid = if ty == "date" {
                chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok()
            } else {
                chrono::NaiveDateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f").is_ok()
            };
            if !valid {
                return Err(invalid_value());
            }
            Ok(mysql_string_literal(raw))
        }
        "float" | "double" => {
            let number = raw.parse::<f64>().map_err(|_| invalid_value())?;
            if !number.is_finite() || (ty == "float" && !(number as f32).is_finite()) {
                return Err(invalid_value());
            }
            Ok(number.to_string())
        }
        "decimal" | "decimalv3" => {
            let (precision, scale) = parameters
                .and_then(|p| p.split_once(','))
                .ok_or_else(invalid_value)?;
            let precision: usize = precision.trim().parse().map_err(|_| invalid_value())?;
            let scale: usize = scale.trim().parse().map_err(|_| invalid_value())?;
            if !grid::fits_decimal(raw, precision, scale) {
                return Err(invalid_value());
            }
            Ok(format!("CAST('{raw}' AS DECIMAL({precision},{scale}))"))
        }
        _ => {
            let number = raw.parse::<i128>().map_err(|_| invalid_value())?;
            let valid = match ty {
                "tinyint" => i8::try_from(number).is_ok(),
                "smallint" => i16::try_from(number).is_ok(),
                "int" => i32::try_from(number).is_ok(),
                "bigint" => i64::try_from(number).is_ok(),
                "largeint" => true,
                _ => false,
            };
            if !valid {
                return Err(invalid_value());
            }
            Ok(number.to_string())
        }
    }
}

struct Write {
    sql: String,
    key: String,
    before: Option<String>,
    after: Option<String>,
    key_delete: bool,
}

fn condition(column: &TableColumn, value: &str) -> String {
    let name = identifier(&column.name);
    match value {
        "NULL" => format!("{name} IS NULL"),
        _ if text_type(column) => format!("HEX({name}) = HEX({value})"),
        _ => format!("{name} = {value}"),
    }
}

impl Model {
    fn write(&self, relation: &str, change: &Change) -> Result<Write> {
        let RowValues { original, changes } = self.access.validate(&self.columns, change)?;
        let deleting = matches!(change, Change::Delete { .. });
        let mut keys = Vec::new();
        let mut delete_keys = Vec::new();
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut names = Vec::new();
        let mut values = Vec::new();
        let mut assignments = Vec::new();
        let key_delete = self.star_unique && deleting;
        for (index, column) in self.columns.iter().enumerate() {
            let name = identifier(&column.name);
            let old = original.map(|row| &row[index]);
            let new = changes[index];
            if let Some(cell) = old {
                before.push(condition(column, &literal(column, cell)?));
            }
            if self.access.fixed_key.contains(&column.name) {
                let cell = old
                    .or(new)
                    .filter(|cell| !matches!(cell, Cell::Null))
                    .ok_or_else(|| invalid("请完整填写主键或唯一键，键值不能为 NULL"))?;
                let value = literal(column, cell)?;
                keys.push(condition(column, &value));
                if key_delete {
                    // StarRocks UNIQUE 的 DELETE 只接受键列与字面量的比较。
                    let value = if text_type(column) {
                        if cell.display().contains([char::from(92), char::from(0)]) {
                            return Err(invalid("该键值无法用于唯一键删除"));
                        }
                        mysql_string_literal(cell.display())
                    } else if kind(&column.declared_type).starts_with("decimal") {
                        cell.display().to_owned()
                    } else {
                        value
                    };
                    delete_keys.push(format!("{name} = {value}"));
                }
            }
            if let Some(cell) = new.or(old) {
                let value = literal(column, cell)?;
                after.push(condition(column, &value));
                if new.is_some() {
                    assignments.push(format!("{name} = {value}"));
                }
                names.push(name.clone());
                values.push(if new.is_some() { value } else { name });
            }
        }
        let key = keys.join(" AND ");
        let before = before.join(" AND ");
        let insert = format!(
            "INSERT INTO {relation} ({}) SELECT {}",
            names.join(", "),
            values.join(", ")
        );
        let sql = match change {
            Change::Insert { .. } => {
                format!("{insert} WHERE NOT EXISTS (SELECT 1 FROM {relation} WHERE {key})")
            }
            Change::Update { .. } if self.star_unique => {
                format!("{insert} FROM {relation} WHERE {before}")
            }
            Change::Update { .. } => format!(
                "UPDATE {relation} SET {} WHERE {before}",
                assignments.join(", ")
            ),
            Change::Delete { .. } if key_delete => {
                format!("DELETE FROM {relation} WHERE {}", delete_keys.join(" AND "))
            }
            Change::Delete { .. } => format!("DELETE FROM {relation} WHERE {before}"),
        };
        Ok(Write {
            sql,
            key,
            before: original.map(|_| before),
            after: (!deleting).then(|| after.join(" AND ")),
            key_delete,
        })
    }
}

async fn matches_row(
    db: &mut MySqlConnection,
    relation: &str,
    key: &str,
    predicate: Option<&str>,
) -> Result<bool> {
    let filter = predicate.unwrap_or(key);
    let rows = sqlx::raw_sql(AssertSqlSafe(format!(
        "SELECT 1 FROM {relation} WHERE {filter} LIMIT 2"
    )))
    .fetch_all(db)
    .await
    .map_err(database_error)?;
    Ok(rows.len() == usize::from(predicate.is_some()))
}

fn advanced_once(before: &Snapshot, after: &Snapshot) -> bool {
    if before.revision != after.revision || before.versions.len() != after.versions.len() {
        return false;
    }
    let mut advanced = false;
    for (old, new) in before.versions.iter().zip(&after.versions) {
        if old == new {
            continue;
        }
        if advanced || old.checked_add(1) != Some(*new) {
            return false;
        }
        advanced = true;
    }
    advanced
}

async fn apply(
    db: &mut MySqlConnection,
    relation: &str,
    model: &Model,
    change: &Change,
) -> Result<GridRowOutcome> {
    let write = model.write(relation, change)?;
    let start = current(db, relation).await?;
    if start.revision != model.revision {
        return Err(invalid("表或分区已变化，请刷新后编辑"));
    }
    if !matches_row(db, relation, &write.key, write.before.as_deref()).await? {
        return Err(invalid(if write.before.is_some() {
            "原行已被修改或删除"
        } else {
            "主键或唯一键已存在"
        }));
    }
    if write.key_delete {
        let check = current(db, relation).await?;
        if start.revision != check.revision || start.versions != check.versions {
            return Err(invalid("删除前分区已变化，请刷新后核对原行"));
        }
    }
    // 从发出 DML 开始，丢失回执或无法证实可见结果时不能自动重试。
    let result = sqlx::raw_sql(AssertSqlSafe(write.sql))
        .execute(&mut *db)
        .await;
    let affected = match result {
        Ok(result) => result.rows_affected(),
        Err(error) => {
            return Ok(GridRowOutcome::Unknown {
                message: format!("{}，请核对原表", database_error(error)),
            });
        }
    };
    if affected == 0 && !write.key_delete {
        return Err(invalid("行已变化或键已存在，未写入"));
    }
    let confirmed = async {
        let matches = matches_row(db, relation, &write.key, write.after.as_deref()).await?;
        let end = current(db, relation).await?;
        Ok::<_, Error>(matches && advanced_once(&start, &end))
    }
    .await;
    Ok(if affected <= 1 && matches!(confirmed, Ok(true)) {
        GridRowOutcome::Applied
    } else {
        GridRowOutcome::Unknown {
            message: "写入后无法确认行值或分区版本，请核对原表".into(),
        }
    })
}

pub(crate) async fn commit(
    db: &mut MySqlConnection,
    driver: Driver,
    relation: &str,
    table: &str,
    columns: &[String],
    changes: Vec<Change>,
    revision: &str,
) -> Result<GridCommit> {
    let model = model(db, driver, relation, table).await?;
    if model.revision != revision || !model.columns.iter().map(|column| &column.name).eq(columns) {
        return Err(invalid("表、字段或分区已变化，请刷新后编辑"));
    }
    sqlx::raw_sql("SET enable_insert_strict = true")
        .execute(&mut *db)
        .await
        .map_err(database_error)?;
    if driver == Driver::Diros {
        sqlx::raw_sql("SET group_commit = 'off_mode'")
            .execute(&mut *db)
            .await
            .map_err(database_error)?;
    }
    let mut rows = Vec::with_capacity(changes.len());
    for change in &changes {
        let result = apply(db, relation, &model, change).await;
        if !grid::record_row(&mut rows, result, changes.len()) {
            break;
        }
    }
    Ok(GridCommit::PerRow { rows })
}
