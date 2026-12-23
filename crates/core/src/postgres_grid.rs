use sqlx::{AssertSqlSafe, Connection, PgConnection};

use crate::{
    Cell, Change, Driver, Error, Profile, Result,
    grid::{PAGE_SIZE, TableColumn, grid_blob_hex, identifier},
    network::database_error,
};

pub(crate) async fn metadata(
    db: &mut PgConnection,
    schema: &str,
    table: &str,
    read_only: bool,
    driver: Driver,
) -> Result<(Vec<TableColumn>, Option<&'static str>)> {
    let query = match driver {
        // KWDB 自动创建隐藏的 rowid。只有全部键列可见，才能用主键定位行。
        Driver::Kwdb =>
            "SELECT a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod),
                    COALESCE(a.attnum = ANY(i.indkey) AND i.indnatts =
                        count(*) FILTER (WHERE a.attnum = ANY(i.indkey)) OVER (), false),
                    ic.is_generated = 'NO', c.relkind = 'r'
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
             JOIN information_schema.columns ic ON ic.table_schema = $1 AND ic.table_name = $2
                                                AND ic.column_name = a.attname
             LEFT JOIN pg_catalog.pg_index i ON i.indrelid = c.oid AND i.indisprimary AND i.indisvalid
             WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r', 'v', 'm')
               AND a.attnum > 0 AND NOT a.attisdropped AND ic.is_hidden = 'NO' ORDER BY a.attnum",
        Driver::Cockroachdb =>
            "SELECT a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod),
                    EXISTS (SELECT 1 FROM information_schema.table_constraints tc
                            JOIN information_schema.key_column_usage k
                              ON (k.constraint_catalog, k.constraint_schema, k.constraint_name,
                                  k.table_catalog, k.table_schema, k.table_name)
                               = (tc.constraint_catalog, tc.constraint_schema, tc.constraint_name,
                                  tc.table_catalog, tc.table_schema, tc.table_name)
                            WHERE tc.constraint_type = 'PRIMARY KEY' AND k.table_schema = $1
                              AND k.table_name = $2 AND k.column_name = a.attname),
                    a.attgenerated = '' AND a.attidentity <> 'a', c.relkind = 'r'
             FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
             JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
             JOIN information_schema.columns ic ON ic.table_schema = $1 AND ic.table_name = $2
                                                AND ic.column_name = a.attname
             WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r', 'v', 'm')
               AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
        // conkey 只列出主键字段，排除 INCLUDE。标准列目录也适用于尚无
        // attgenerated、attidentity 的旧版 PostgreSQL。缺失列元数据时禁止编辑。
        _ =>
            "SELECT a.attname::text, pg_catalog.format_type(a.atttypid, a.atttypmod),
                EXISTS (SELECT 1 FROM pg_catalog.pg_index i
                        JOIN pg_catalog.pg_constraint pk ON pk.conindid = i.indexrelid
                        WHERE i.indrelid = c.oid AND i.indisprimary AND i.indisvalid
                          AND pk.contype = 'p' AND a.attnum = ANY(pk.conkey)),
                COALESCE(ic.is_generated = 'NEVER' AND
                         (ic.is_identity = 'NO' OR ic.identity_generation = 'BY DEFAULT'), false),
                c.relkind = 'p' OR (c.relkind = 'r' AND NOT c.relhassubclass)
         FROM pg_catalog.pg_class c JOIN pg_catalog.pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_catalog.pg_attribute a ON a.attrelid = c.oid
         LEFT JOIN information_schema.columns ic ON ic.table_schema = n.nspname
              AND ic.table_name = c.relname AND ic.column_name = a.attname
         WHERE n.nspname = $1 AND c.relname = $2 AND c.relkind IN ('r', 'p', 'v', 'm', 'f')
           AND a.attnum > 0 AND NOT a.attisdropped ORDER BY a.attnum",
    };
    let fields = sqlx::query_as::<_, (String, String, bool, bool, bool)>(AssertSqlSafe(query))
        .bind(schema)
        .bind(table)
        .fetch_all(&mut *db)
        .await
        .map_err(database_error)?;
    let Some((_, _, _, _, writable_relation)) = fields.first() else {
        return Err(invalid("对象不存在或没有可见字段"));
    };
    let is_hypertable = if !read_only && !writable_relation && driver == Driver::Timescaledb {
        sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM timescaledb_information.hypertables
                             WHERE hypertable_schema = $1 AND hypertable_name = $2)",
        )
        .bind(schema)
        .bind(table)
        .fetch_one(&mut *db)
        .await
        .map_err(database_error)?
    } else {
        false
    };
    let reason = if read_only {
        Some("连接已设为只读")
    } else if !writable_relation && !is_hypertable {
        Some("此对象类型仅支持预览")
    } else if !fields.iter().any(|(_, _, primary_key, _, _)| *primary_key) {
        Some("表没有可用于定位行的主键")
    } else if driver == Driver::Kwdb
        && !sqlx::query_scalar::<_, bool>(
            "SELECT pg_catalog.has_table_privilege($1::text, 'INSERT,UPDATE,DELETE')",
        )
        .bind(format!("{}.{}", identifier(schema), identifier(table)))
        .fetch_one(db)
        .await
        .map_err(database_error)?
    {
        Some("当前账号没有此表的写入权限")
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
    Ok((columns, reason))
}

pub async fn apply_postgres_grid(
    profile: &Profile,
    schema: &str,
    table: &str,
    expected_columns: &[String],
    changes: Vec<Change>,
) -> Result<usize> {
    // 兼容直接调用此入口的旧客户端。Vastbase 的强制 TLS 要求 Gauss 启动协议。
    if profile
        .network
        .as_ref()
        .is_some_and(|target| target.driver == Driver::Vastbase)
    {
        return crate::native_sql::apply(profile, schema, table, expected_columns, changes).await;
    }
    if profile.read_only {
        return Err(invalid("此连接为只读"));
    }
    if changes.len() > PAGE_SIZE * 2 {
        return Err(invalid("单次提交的行数超过上限"));
    }
    let target = profile
        .network
        .as_ref()
        .filter(|target| target.driver.uses_postgres() && target.driver.supports_grid())
        .ok_or_else(|| invalid("此连接尚未支持 PostgreSQL 网格写入"))?;
    let mut db = target.postgres(&profile.network_credentials()?).await?;
    let kwdb = target.driver == Driver::Kwdb;
    if kwdb {
        // KWDB 3.1 不支持 SET LOCAL。此次提交独占连接。
        sqlx::raw_sql(
            "SET search_path = pg_catalog; SET bytea_output = 'hex'; SET statement_timeout = '5s'",
        )
        .execute(&mut *db)
        .await
        .map_err(database_error)?;
    }
    let mut transaction = db.begin().await.map_err(database_error)?;
    let use_snapshot = matches!(target.driver, Driver::Cockroachdb | Driver::Kwdb);
    if use_snapshot {
        sqlx::raw_sql("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
            .execute(&mut *transaction)
            .await
            .map_err(database_error)?;
    }
    if kwdb {
        let relational = sqlx::query_scalar::<_, bool>(
            "SELECT engine_type = 'RELATIONAL' AND current_setting('transaction_isolation') = 'serializable'
             FROM [SHOW DATABASES] WHERE database_name = current_database()",
        )
        .fetch_optional(&mut *transaction)
        .await
        .map_err(database_error)?;
        if relational != Some(true) {
            return Err(invalid("KWDB 网格提交要求关系库的可串行化事务"));
        }
    } else {
        sqlx::raw_sql("SET LOCAL search_path = pg_catalog; SET LOCAL bytea_output = 'hex'; SET LOCAL lock_timeout = '5s'")
            .execute(&mut *transaction).await.map_err(database_error)?;
    }
    let relation = format!("{}.{}", identifier(schema), identifier(table));
    let open_target = if use_snapshot {
        format!("SELECT * FROM {relation} LIMIT 0")
    } else {
        format!("LOCK TABLE {relation} IN ROW EXCLUSIVE MODE")
    };
    sqlx::raw_sql(AssertSqlSafe(open_target))
        .execute(&mut *transaction)
        .await
        .map_err(database_error)?;
    let (columns, reason) = metadata(&mut transaction, schema, table, false, target.driver).await?;
    if let Some(reason) = reason {
        return Err(invalid(reason));
    }
    if columns
        .iter()
        .map(|column| &column.name)
        .ne(expected_columns)
    {
        return Err(invalid("表结构已变更，请刷新后编辑"));
    }
    for (index, change) in changes.iter().enumerate() {
        let (statement, arguments) = statement(&relation, &columns, change, target.driver)
            .map_err(|error| error.at_grid_change(index))?;
        let mut query = sqlx::query(AssertSqlSafe(statement));
        for argument in arguments {
            query = query.bind(argument);
        }
        let affected = query
            .execute(&mut *transaction)
            .await
            .map_err(|error| database_error(error).at_grid_change(index))?
            .rows_affected();
        if affected != 1 {
            return Err(invalid("行已变化、已删除或不可写，本批变更已回滚").at_grid_change(index));
        }
    }
    transaction
        .commit()
        .await
        .map_err(|error| match database_error(error) {
            Error::ConnectionLost | Error::StatementCompletionUnknown => Error::GridCommitUnknown,
            error => error,
        })?;
    Ok(changes.len())
}

fn statement(
    relation: &str,
    columns: &[TableColumn],
    change: &Change,
    driver: Driver,
) -> Result<(String, Vec<Option<String>>)> {
    let mut arguments = Vec::new();
    let mut bind = |value: &Cell| -> Result<String> {
        arguments.push(match value {
            Cell::Null => None,
            Cell::Blob(value) => Some(format!(r"\x{}", grid_blob_hex(value)?)),
            _ => Some(value.display().to_owned()),
        });
        Ok(format!("{}{}::text", '$', arguments.len()))
    };
    let (values, original) = match change {
        Change::Insert { values } => (values.as_slice(), None),
        Change::Update { original, values } => (values.as_slice(), Some(original)),
        Change::Delete { original } => (&[][..], Some(original)),
    };
    let mut seen = std::collections::HashSet::new();
    let mut fields = Vec::with_capacity(values.len());
    for field in values {
        let column = columns
            .get(field.column)
            .filter(|column| column.writable)
            .ok_or_else(|| invalid("字段不可编辑"))?;
        if !seen.insert(field.column) {
            return Err(invalid("字段重复"));
        }
        let value = assignment_value(driver, column, &bind(&field.value)?);
        fields.push((identifier(&column.name), value));
    }
    let mut conditions = Vec::new();
    if let Some(original) = original {
        if original.len() != columns.len() {
            return Err(invalid("原始行结构已变更"));
        }
        for (column, value) in columns.iter().zip(original) {
            let name = identifier(&column.name);
            let parameter = bind(value)?;
            if column.primary_key {
                if matches!(value, Cell::Null) {
                    return Err(invalid("当前行的主键包含 NULL"));
                }
                // 主键按原类型匹配，CHAR(n) 与 text 的尾部空格比较规则不同。
                let data_type =
                    if driver == Driver::Kwdb && column.declared_type.starts_with("text(") {
                        "text"
                    } else {
                        &column.declared_type
                    };
                conditions.push(format!("{name} = ({parameter})::{data_type}"));
            }
            conditions.push(original_matches(driver, column, &name, &parameter));
        }
    }
    let predicate = conditions.join(" AND ");
    let statement = match change {
        Change::Insert { .. } if fields.is_empty() => {
            format!("INSERT INTO {relation} DEFAULT VALUES")
        }
        Change::Insert { .. } => {
            let (names, values): (Vec<_>, Vec<_>) = fields.into_iter().unzip();
            format!(
                "INSERT INTO {relation} ({}) VALUES ({})",
                names.join(", "),
                values.join(", ")
            )
        }
        Change::Update { .. } if fields.is_empty() => return Err(invalid("请选择要修改的字段")),
        Change::Update { .. } => {
            let assignments = fields
                .into_iter()
                .map(|(name, value)| format!("{name} = {value}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("UPDATE {relation} SET {assignments} WHERE {predicate}")
        }
        Change::Delete { .. } => format!("DELETE FROM {relation} WHERE {predicate}"),
    };
    Ok((statement, arguments))
}

fn original_matches(driver: Driver, column: &TableColumn, name: &str, parameter: &str) -> String {
    // 简单查询用 t/f 传输布尔值，转换成文本却返回 true/false。
    if column.declared_type == "boolean" {
        return format!("{name} IS NOT DISTINCT FROM ({parameter})::boolean");
    }
    if driver == Driver::Kwdb {
        // KWDB 的 ::bytes 会解释文本中的十六进制转义。
        return format!(
            "convert_to({name}::text, 'UTF8') IS NOT DISTINCT FROM convert_to({parameter}, 'UTF8')"
        );
    }
    // PostgreSQL 和 CockroachDB 返回补空格的 CHAR(n)，转换为 text 时去掉尾部空格。
    let original = if column.declared_type.starts_with("character(") {
        format!("rtrim({parameter}, ' ')")
    } else {
        parameter.to_owned()
    };
    format!("{name}::text COLLATE \"C\" IS NOT DISTINCT FROM {original}")
}

fn assignment_value(driver: Driver, column: &TableColumn, parameter: &str) -> String {
    // 限长字符类型的显式转换会静默截断。KWDB 的 STRING(n) 还会报告无效的 text(n)。
    let data_type = &column.declared_type;
    if data_type.starts_with("character varying(")
        || data_type.starts_with("character(")
        || data_type.starts_with("varchar(")
        || data_type.starts_with("varchar2(")
        || data_type.starts_with("nvarchar2(")
        || (driver == Driver::Kwdb && data_type.starts_with("text("))
    {
        return parameter.to_owned();
    }
    format!("({parameter})::{data_type}")
}

fn invalid(reason: &str) -> Error {
    Error::Invalid(reason.into())
}
