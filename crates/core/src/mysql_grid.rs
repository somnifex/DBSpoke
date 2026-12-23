use sqlx::{AssertSqlSafe, Connection, MySqlConnection, Row, mysql::MySqlDatabaseError};

use crate::{
    Cell, Change, Driver, Error, GridCommit, GridRowOutcome, GridWriteMode, Profile, Result,
    grid::{PAGE_SIZE, TableColumn, decode_grid_blob, grid_blob_hex},
    network::{database_error, tidb_metadata_lock_enabled},
};

pub(crate) fn identifier(name: &str) -> String {
    let mark = char::from(96);
    format!(
        "{mark}{}{mark}",
        name.replace(mark, &format!("{mark}{mark}"))
    )
}

pub(crate) async fn metadata(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
    table: &str,
    read_only: bool,
) -> Result<(
    Vec<TableColumn>,
    Option<&'static str>,
    Option<GridWriteMode>,
)> {
    let fields = if matches!(driver, Driver::Yashandb | Driver::Oceanbase) {
        show_fields(db, driver, schema, table).await?
    } else {
        sqlx::query_as::<_, (String, String, bool, bool, Option<String>)>(
        "SELECT c.column_name, c.column_type, EXISTS (
           SELECT 1 FROM information_schema.key_column_usage k
           WHERE k.constraint_name = 'PRIMARY' AND BINARY k.table_schema = BINARY c.table_schema
             AND BINARY k.table_name = BINARY c.table_name AND k.column_name = c.column_name
         ), COALESCE(c.generation_expression, '') = '' AND c.data_type NOT IN ('bit', 'geometry', 'point',
           'linestring', 'polygon', 'multipoint', 'multilinestring', 'multipolygon', 'geometrycollection', 'vector'),
           t.engine
         FROM information_schema.columns c JOIN information_schema.tables t
           ON BINARY t.table_schema = BINARY c.table_schema AND BINARY t.table_name = BINARY c.table_name
         WHERE BINARY c.table_schema = BINARY DATABASE() AND BINARY c.table_schema = BINARY ?
           AND BINARY c.table_name = BINARY ? ORDER BY c.ordinal_position",
    )
    .bind(schema)
    .bind(table)
    .fetch_all(&mut *db)
    .await
    .map_err(database_error)?
    };
    let Some((_, _, _, _, engine)) = fields.first() else {
        return Err(invalid("对象不存在或没有可见字段"));
    };
    let mode = match engine.as_deref() {
        Some("YashanDB") if driver == Driver::Yashandb => Some(GridWriteMode::Atomic),
        Some("OceanBase") if driver == Driver::Oceanbase => Some(GridWriteMode::Atomic),
        Some("InnoDB") => Some(GridWriteMode::Atomic),
        Some("MyISAM" | "Aria") if driver != Driver::Goldendb => Some(GridWriteMode::PerRow),
        _ => None,
    };
    let reason = if read_only {
        Some("连接已设为只读")
    } else if mode.is_none() {
        Some("此对象的存储引擎仅支持预览")
    } else if !fields.iter().any(|(_, _, key, _, _)| *key) {
        Some("表没有可用于定位行的主键")
    } else if driver == Driver::Oceanbase && !fields.iter().any(|field| field.3) {
        Some("当前账号没有可新增或修改的字段")
    } else if driver == Driver::Tidb {
        match tidb_metadata_lock_enabled(db).await {
            Ok(true) => None,
            Ok(false) => Some("TiDB 未启用元数据锁，仅支持预览"),
            Err(_) => Some("无法确认 TiDB 元数据锁状态，仅支持预览"),
        }
    } else {
        None
    };
    let columns = fields
        .into_iter()
        .map(
            |(name, declared_type, primary_key, writable, _)| TableColumn {
                name,
                declared_type,
                primary_key,
                writable: writable && reason.is_none(),
            },
        )
        .collect();
    Ok((columns, reason, mode.filter(|_| reason.is_none())))
}

async fn show_fields(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
    table: &str,
) -> Result<Vec<(String, String, bool, bool, Option<String>)>> {
    let relation = format!("{}.{}", identifier(schema), identifier(table));
    let engine = if driver == Driver::Oceanbase {
        // 只有通过 SHOW TABLE STATUS 版本检查的本地基表可以提交。
        Some("OceanBase".to_string())
    } else {
        let objects = crate::network::mysql_show_tables(db, driver, schema).await?;
        let object = objects
            .iter()
            .find(|object| object.name == table)
            .ok_or_else(|| invalid("对象不存在或没有可见字段"))?;
        (object.kind == "table").then(|| "YashanDB".to_string())
    };
    let rows = match sqlx::raw_sql(AssertSqlSafe(format!("SHOW FULL COLUMNS FROM {relation}")))
        .fetch_all(&mut *db)
        .await
    {
        Ok(rows) => rows,
        // OceanBase 4.3 的含生成列视图可正常查询，但 SHOW FULL COLUMNS 可能返回 1356。
        Err(sqlx::Error::Database(error))
            if driver == Driver::Oceanbase
                && error
                    .try_downcast_ref::<MySqlDatabaseError>()
                    .is_some_and(|error| error.number() == 1356) =>
        {
            let columns = crate::network::mysql_columns(db, driver, schema, table).await?;
            return Ok(columns
                .into_iter()
                .map(|(name, kind)| (name, kind, false, false, None))
                .collect());
        }
        Err(error) => return Err(database_error(error)),
    };
    let mut fields = Vec::with_capacity(rows.len());
    for row in rows {
        let name: String = row.try_get("Field").map_err(database_error)?;
        let declared_type: String = row.try_get("Type").map_err(database_error)?;
        let key: String = row.try_get("Key").map_err(database_error)?;
        let extra: String = row.try_get("Extra").map_err(database_error)?;
        let mut writable = !extra.to_ascii_lowercase().contains("generated");
        if driver == Driver::Oceanbase {
            let privileges: String = row.try_get("Privileges").map_err(database_error)?;
            let has = |action| {
                privileges
                    .split(',')
                    .any(|p| p.eq_ignore_ascii_case(action))
            };
            if !has("select") {
                continue;
            }
            writable &= has("insert") || has("update");
        }
        fields.push((name, declared_type, key == "PRI", writable, engine.clone()));
    }
    if driver == Driver::Oceanbase && fields.iter().any(|field| field.2) {
        let indexes = sqlx::raw_sql(AssertSqlSafe(format!("SHOW INDEX FROM {relation}")))
            .fetch_all(db)
            .await
            .map_err(database_error)?;
        let mut keys = Vec::new();
        for row in indexes {
            let index: String = row.try_get("Key_name").map_err(database_error)?;
            if index == "PRIMARY" {
                keys.push(
                    row.try_get::<String, _>("Column_name")
                        .map_err(database_error)?,
                );
            }
        }
        // 列级权限可能只显示复合主键的一部分。
        if keys.is_empty()
            || keys
                .iter()
                .any(|key| !fields.iter().any(|f| f.2 && f.0 == *key))
        {
            for field in &mut fields {
                field.2 = false;
            }
        }
    }
    Ok(fields)
}

pub(crate) async fn oceanbase_revision(
    db: &mut MySqlConnection,
    schema: &str,
    table: &str,
) -> Result<Option<String>> {
    // SHOW 不接受占位符。以十六进制匹配原始表名，避免 LIKE 和转义模式差异。
    let name = crate::sqlite::blob(table.as_bytes());
    let sql = format!(
        "SHOW TABLE STATUS FROM {} WHERE BINARY Name = {} AND Engine = 'oceanbase'",
        identifier(schema),
        name.display()
    );
    let Some(row) = sqlx::raw_sql(AssertSqlSafe(sql))
        .fetch_optional(db)
        .await
        .map_err(database_error)?
    else {
        return Ok(None);
    };
    // 文本协议保留微秒，同一秒内连续加列和删列也会改变版本。
    let timestamp = |field: &str| {
        row.try_get_unchecked::<Option<String>, _>(field)
            .map(|value| value.filter(|v| v.len() == 26 && v.as_bytes()[19] == b'.'))
            .map_err(database_error)
    };
    Ok(timestamp("Create_time")?
        .zip(timestamp("Update_time")?)
        .map(|(created, updated)| format!("{created}/{updated}")))
}

pub(crate) async fn check_oceanbase_revision(
    db: &mut MySqlConnection,
    schema: &str,
    table: &str,
    expected: &str,
) -> Result<()> {
    if oceanbase_revision(db, schema, table).await?.as_deref() != Some(expected) {
        return Err(invalid("表结构或写入方式已变更，请刷新后编辑"));
    }
    Ok(())
}

pub async fn apply_mysql_grid(
    profile: &Profile,
    schema: &str,
    table: &str,
    expected_columns: &[String],
    changes: Vec<Change>,
) -> Result<usize> {
    let result = commit_mysql_grid(
        profile,
        schema,
        table,
        expected_columns,
        changes,
        GridWriteMode::Atomic,
        None,
    )
    .await?;
    match result {
        GridCommit::Atomic { applied } => Ok(applied),
        GridCommit::Unknown { .. } => Err(Error::GridCommitUnknown),
        GridCommit::PerRow { .. } => unreachable!("atomic grid write"),
    }
}

pub(crate) async fn commit_mysql_grid(
    profile: &Profile,
    schema: &str,
    table: &str,
    expected_columns: &[String],
    changes: Vec<Change>,
    expected_mode: GridWriteMode,
    table_revision: Option<&str>,
) -> Result<GridCommit> {
    if profile.read_only {
        return Err(invalid("此连接为只读"));
    }
    if changes.len() > PAGE_SIZE * 2 {
        return Err(invalid("单次提交的行数超过上限"));
    }
    let target = profile
        .network
        .as_ref()
        .filter(|target| target.driver.uses_mysql() && target.driver.supports_grid())
        .ok_or_else(|| invalid("请选择支持 MySQL 协议的连接"))?;
    if schema.is_empty() || (!target.mysql_server() && schema != target.database) {
        return Err(invalid("请选择此连接的数据库对象"));
    }
    let mut db = target
        .mysql_in_database(&profile.network_credentials()?, Some(schema))
        .await?;
    let driver = target.driver;
    let relation = format!("{}.{}", identifier(schema), identifier(table));
    if matches!(driver, Driver::Diros | Driver::Starrocks) {
        if expected_mode != GridWriteMode::PerRow {
            return Err(invalid("分析型表仅支持逐行提交"));
        }
        let revision = table_revision.ok_or_else(|| invalid("请刷新表结构后编辑"))?;
        return crate::mysql_analytic_grid::commit(
            &mut db,
            driver,
            &relation,
            table,
            expected_columns,
            changes,
            revision,
        )
        .await;
    }
    if driver == Driver::Yashandb {
        if expected_mode != GridWriteMode::Atomic {
            return Err(invalid("崖山网格提交要求原子事务"));
        }
        // 崖山的表锁跨事务保留，独立连接关闭时释放。
        sqlx::raw_sql("SET SESSION autocommit = 0")
            .execute(&mut *db)
            .await
            .map_err(database_error)?;
        sqlx::raw_sql(AssertSqlSafe(format!("LOCK TABLES {relation} WRITE")))
            .execute(&mut *db)
            .await
            .map_err(database_error)?;
        let batch = async {
            let columns = checked_columns(
                &mut db,
                driver,
                schema,
                table,
                expected_columns,
                expected_mode,
            )
            .await?;
            execute_atomic_batch(&mut db, driver, &relation, &columns, &changes).await
        }
        .await;
        match batch {
            Ok(()) => {
                sqlx::raw_sql("COMMIT")
                    .execute(&mut *db)
                    .await
                    .map_err(commit_error)?;
            }
            Err(error) => {
                if sqlx::raw_sql("ROLLBACK").execute(&mut *db).await.is_ok() {
                    let _ = sqlx::raw_sql("UNLOCK TABLES").execute(&mut *db).await;
                }
                return Err(error);
            }
        }
        let _ = sqlx::raw_sql("UNLOCK TABLES").execute(&mut *db).await;
        return Ok(GridCommit::Atomic {
            applied: changes.len(),
        });
    }
    let lock_timeout = if driver == Driver::Oceanbase {
        if expected_mode != GridWriteMode::Atomic || table_revision.is_none() {
            return Err(invalid(
                "OceanBase 网格提交要求原子事务和原表结构版本，请刷新后编辑",
            ));
        }
        "SET SESSION ob_read_consistency = 'STRONG', SESSION ob_trx_lock_timeout = 5000000, SESSION tx_isolation = 'READ-COMMITTED'"
    } else if target.driver == Driver::Tidb {
        if expected_mode != GridWriteMode::Atomic || !tidb_metadata_lock_enabled(&mut db).await? {
            return Err(invalid("TiDB 网格提交需要启用元数据锁并使用原子事务"));
        }
        "SET SESSION innodb_lock_wait_timeout = 5"
    } else {
        "SET SESSION innodb_lock_wait_timeout = 5, SESSION lock_wait_timeout = 5"
    };
    sqlx::raw_sql(lock_timeout)
        .execute(&mut *db)
        .await
        .map_err(database_error)?;
    if expected_mode == GridWriteMode::PerRow {
        // 在独立连接上锁定目标，校验引擎和列后逐条自动提交。连接关闭会释放锁。
        sqlx::raw_sql("SET SESSION autocommit = 1")
            .execute(&mut *db)
            .await
            .map_err(database_error)?;
        sqlx::raw_sql(AssertSqlSafe(format!("LOCK TABLES {relation} WRITE")))
            .execute(&mut *db)
            .await
            .map_err(database_error)?;
        let columns = checked_columns(
            &mut db,
            driver,
            schema,
            table,
            expected_columns,
            expected_mode,
        )
        .await?;
        let mut rows = Vec::with_capacity(changes.len());
        for change in &changes {
            let outcome = match execute_change(&mut db, driver, &relation, &columns, change).await {
                Ok(1) => GridRowOutcome::Applied,
                Ok(0) => GridRowOutcome::Failed {
                    message: "行已变化、已删除或不可写".into(),
                },
                Ok(_) => GridRowOutcome::Unknown {
                    message: "受影响行数与预期不同，请核对数据库".into(),
                },
                Err(ChangeError::Input(error)) => GridRowOutcome::Failed {
                    message: error.to_string(),
                },
                Err(ChangeError::Server(sqlx::Error::Database(error)))
                    if error
                        .try_downcast_ref::<MySqlDatabaseError>()
                        .is_some_and(|error| error.number() == 1062) =>
                {
                    GridRowOutcome::Failed {
                        message: "主键或唯一索引冲突（错误码 1062）".into(),
                    }
                }
                Err(error) => GridRowOutcome::Unknown {
                    message: Error::from(error).to_string(),
                },
            };
            let unknown = matches!(outcome, GridRowOutcome::Unknown { .. });
            rows.push(outcome);
            if unknown {
                break;
            }
        }
        rows.resize_with(changes.len(), || GridRowOutcome::Skipped);
        return Ok(GridCommit::PerRow { rows });
    }
    let mut transaction = db.begin().await.map_err(database_error)?;
    // OceanBase 允许持锁期间改表，在事务内用预览版本包围字段复查和整批写入。
    let revision = table_revision.filter(|_| driver == Driver::Oceanbase);
    if let Some(expected) = revision {
        check_oceanbase_revision(&mut transaction, schema, table, expected).await?;
    } else {
        sqlx::raw_sql(AssertSqlSafe(format!("SELECT * FROM {relation} LIMIT 0")))
            .execute(&mut *transaction)
            .await
            .map_err(database_error)?;
    }
    let columns = checked_columns(
        &mut transaction,
        driver,
        schema,
        table,
        expected_columns,
        expected_mode,
    )
    .await?;
    execute_atomic_batch(&mut transaction, driver, &relation, &columns, &changes).await?;
    if let Some(expected) = revision {
        check_oceanbase_revision(&mut transaction, schema, table, expected).await?;
    }
    transaction.commit().await.map_err(commit_error)?;
    Ok(GridCommit::Atomic {
        applied: changes.len(),
    })
}

async fn execute_atomic_batch(
    db: &mut MySqlConnection,
    driver: Driver,
    relation: &str,
    columns: &[TableColumn],
    changes: &[Change],
) -> Result<()> {
    for (index, change) in changes.iter().enumerate() {
        if execute_change(db, driver, relation, columns, change)
            .await
            .map_err(|error| Error::from(error).at_grid_change(index))?
            != 1
        {
            return Err(invalid("行已变化、已删除或不可写，本批变更已回滚").at_grid_change(index));
        }
    }
    Ok(())
}

fn commit_error(error: sqlx::Error) -> Error {
    match database_error(error) {
        Error::ConnectionLost => Error::GridCommitUnknown,
        error => error,
    }
}

async fn checked_columns(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
    table: &str,
    expected_columns: &[String],
    expected_mode: GridWriteMode,
) -> Result<Vec<TableColumn>> {
    let (columns, reason, mode) = metadata(db, driver, schema, table, false).await?;
    if let Some(reason) = reason {
        return Err(invalid(reason));
    }
    if mode != Some(expected_mode)
        || columns
            .iter()
            .map(|column| &column.name)
            .ne(expected_columns)
    {
        return Err(invalid("表结构或写入方式已变更，请刷新后编辑"));
    }
    Ok(columns)
}

enum ChangeError {
    Input(Error),
    Server(sqlx::Error),
}

impl From<ChangeError> for Error {
    fn from(error: ChangeError) -> Self {
        match error {
            ChangeError::Input(error) => error,
            ChangeError::Server(error) => database_error(error),
        }
    }
}

async fn execute_change(
    db: &mut MySqlConnection,
    driver: Driver,
    relation: &str,
    columns: &[TableColumn],
    change: &Change,
) -> std::result::Result<u64, ChangeError> {
    let (statement, arguments) =
        statement(driver, relation, columns, change).map_err(ChangeError::Input)?;
    let mut query = sqlx::query(AssertSqlSafe(statement));
    for argument in arguments {
        query = match argument {
            Cell::Null => query.bind(None::<&str>),
            // 崖山的 MySQL 预编译协议会把二进制参数按连接字符集解码。
            Cell::Blob(value) if driver == Driver::Yashandb => query.bind(
                grid_blob_hex(value)
                    .map_err(ChangeError::Input)?
                    .to_ascii_uppercase(),
            ),
            Cell::Blob(value) => query.bind(decode_grid_blob(value).map_err(ChangeError::Input)?),
            value => query.bind(value.display()),
        };
    }
    Ok(query
        .execute(db)
        .await
        .map_err(ChangeError::Server)?
        .rows_affected())
}

fn statement<'a>(
    driver: Driver,
    relation: &str,
    columns: &[TableColumn],
    change: &'a Change,
) -> Result<(String, Vec<&'a Cell>)> {
    let (values, original) = match change {
        Change::Insert { values } => (values.as_slice(), None),
        Change::Update { original, values } => (values.as_slice(), Some(original)),
        Change::Delete { original } => (&[][..], Some(original)),
    };
    let mut arguments = Vec::new();
    let mut fields = Vec::new();
    let mut placeholders = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for field in values {
        let column = columns
            .get(field.column)
            .filter(|column| column.writable)
            .ok_or_else(|| invalid("字段不可编辑"))?;
        if !seen.insert(field.column) {
            return Err(invalid("字段重复"));
        }
        fields.push(identifier(&column.name));
        placeholders.push(
            if driver == Driver::Yashandb && matches!(field.value, Cell::Blob(_)) {
                "UNHEX(?)"
            } else {
                "?"
            },
        );
        arguments.push(&field.value);
    }
    let mut conditions = Vec::new();
    if let Some(original) = original {
        if original.len() != columns.len() {
            return Err(invalid("原始行结构已变更"));
        }
        for (column, value) in columns.iter().zip(original) {
            let name = identifier(&column.name);
            if driver == Driver::Yashandb {
                let predicate = match value {
                    Cell::Null if column.primary_key => {
                        return Err(invalid("当前行的主键包含 NULL"));
                    }
                    Cell::Null => format!("{name} IS NULL"),
                    Cell::Blob(_) => {
                        arguments.push(value);
                        format!("HEX({name}) = ?")
                    }
                    _ => {
                        arguments.push(value);
                        format!("HEX(CAST({name} AS CHAR)) = HEX(?)")
                    }
                };
                conditions.push(predicate);
                continue;
            }
            if column.primary_key {
                match value {
                    Cell::Null => return Err(invalid("当前行的主键包含 NULL")),
                    Cell::Integer(_) => {
                        conditions.push(format!("{name} = CAST(? AS DECIMAL(65,0))"));
                        arguments.push(value);
                    }
                    Cell::Text(_) | Cell::Blob(_) => {
                        conditions.push(format!("{name} = ?"));
                        arguments.push(value);
                    }
                    _ => {}
                }
            }
            let expression = if matches!(value, Cell::Blob(_)) {
                format!("CAST({name} AS BINARY)")
            } else {
                format!("CAST(CAST({name} AS CHAR CHARACTER SET utf8mb4) AS BINARY)")
            };
            conditions.push(format!("{expression} <=> CAST(? AS BINARY)"));
            arguments.push(value);
        }
    }
    let predicate = conditions.join(" AND ");
    let statement = match change {
        Change::Insert { .. } => {
            let placeholders = placeholders.join(", ");
            format!(
                "INSERT INTO {relation} ({}) VALUES ({placeholders})",
                fields.join(", ")
            )
        }
        Change::Update { .. } if fields.is_empty() => return Err(invalid("请选择要修改的字段")),
        Change::Update { .. } => {
            let assignments = fields
                .iter()
                .zip(placeholders)
                .map(|(name, value)| format!("{name} = {value}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("UPDATE {relation} SET {assignments} WHERE {predicate}")
        }
        Change::Delete { .. } => format!("DELETE FROM {relation} WHERE {predicate}"),
    };
    Ok((statement, arguments))
}

fn invalid(reason: &str) -> Error {
    Error::Invalid(reason.into())
}
