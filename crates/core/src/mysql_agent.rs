use std::{fmt::Write, time::Duration};

use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, MySqlConnection, Row};

use crate::{
    Cell, Driver, Profile, Result,
    agent::{
        FilterValue, ObjectGrant, PAGE_BYTES, RecordsPage, RecordsRequest, collect_json_page,
        denied, invalid,
    },
    mysql_grid::identifier,
    network::{
        DatabaseConnection, database_error, mysql_string_literal, tidb_metadata_lock_enabled,
    },
};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct TargetIdentity {
    schema: String,
    name: String,
    server_id: String,
    table_ids: Vec<(String, String)>,
    fields: Vec<Column>,
    keys: Vec<Column>,
}

impl TargetIdentity {
    pub(crate) fn matches(&self, scope: &ObjectGrant) -> bool {
        scope.schema.as_deref() == Some(&self.schema) && scope.name == self.name
    }

    fn field(&self, name: &str) -> Result<&Column> {
        self.fields
            .iter()
            .find(|field| field.name == name)
            .ok_or_else(denied)
    }

    fn relation(&self) -> String {
        format!("{}.{}", identifier(&self.schema), identifier(&self.name))
    }

    fn validates_name_binding(&self, current: &Self) -> bool {
        self.schema == current.schema
            && self.name == current.name
            && self.fields.iter().all(|field| {
                current
                    .fields
                    .iter()
                    .any(|current| current.name == field.name)
            })
            && self.keys == current.keys
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Column {
    name: String,
    ordinal: u64,
    kind: String,
    declared_type: String,
    collation: Option<String>,
}

impl Column {
    fn is_integer(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "tinyint" | "smallint" | "mediumint" | "int" | "bigint" | "year"
        )
    }

    fn is_binary(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "binary" | "varbinary" | "tinyblob" | "blob" | "mediumblob" | "longblob" | "bit"
        )
    }

    fn is_text(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
        )
    }

    fn projection(&self, analytic: bool) -> String {
        let name = identifier(&self.name);
        if self.kind == "bit" {
            return format!("LOWER(HEX(CAST({name} AS BINARY)))");
        }
        if self.is_binary() {
            return format!("LOWER(HEX({name}))");
        }
        if analytic {
            return format!("CAST({name} AS CHAR)");
        }
        format!("CAST({name} AS CHAR CHARACTER SET utf8mb4)")
    }

    fn order(&self) -> Result<String> {
        if self.is_integer()
            || self.is_binary()
            || self.is_text()
            || matches!(
                self.kind.as_str(),
                "float" | "double" | "decimal" | "date" | "time" | "datetime" | "timestamp"
            )
        {
            return Ok(identifier(&self.name));
        }
        Err(invalid("该字段类型尚不支持排序"))
    }

    fn projectable(&self) -> bool {
        self.order().is_ok() || self.kind == "json"
    }

    fn cell(&self, value: Option<String>) -> Cell {
        let Some(value) = value else {
            return Cell::Null;
        };
        if self.is_integer() {
            return Cell::Integer(value);
        }
        if self.is_binary() {
            return Cell::Blob(format!("0x{value}"));
        }
        match self.kind.as_str() {
            "decimal" => Cell::Decimal(value),
            "float" | "double" => Cell::Real(value),
            _ => Cell::Text(value),
        }
    }
}

async fn bounded<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(3), future)
        .await
        .map_err(|_| invalid("数据库读取超时"))?
}

pub(crate) async fn authorize(profile: &Profile, scope: &ObjectGrant) -> Result<TargetIdentity> {
    bounded(async {
        let (mut db, driver) = connect(profile).await?;
        lock_target(&mut db, driver, scope, None).await
    })
    .await
}

pub(crate) async fn read(
    profile: &Profile,
    scope: &ObjectGrant,
    identity: &TargetIdentity,
    request: &RecordsRequest,
    offset: u32,
    limit: u32,
) -> Result<RecordsPage> {
    bounded(async {
        let (mut db, driver) = connect(profile).await?;
        let target = lock_target(&mut db, driver, scope, Some(identity)).await?;
        let page = page(
            &mut db,
            &target,
            matches!(driver, Driver::Diros | Driver::Starrocks),
            request,
            offset,
            limit,
        )
        .await?;
        if matches!(driver, Driver::Diros | Driver::Starrocks) {
            let current = metadata(
                &mut db,
                driver,
                scope.schema.as_deref().ok_or_else(denied)?,
                scope,
            )
            .await?;
            if !identity.validates_name_binding(&current) {
                return Err(invalid("查询期间对象范围发生变化，请重新配对"));
            }
        }
        Ok(page)
    })
    .await
}

async fn connect(profile: &Profile) -> Result<(DatabaseConnection<MySqlConnection>, Driver)> {
    let target = profile.network.as_ref().ok_or_else(denied)?;
    let mut db = target.mysql(&profile.network_credentials()?).await?;
    let settings = match target.driver {
        Driver::Mysql => {
            "SET SESSION lock_wait_timeout = 1, max_execution_time = 2000, information_schema_stats_expiry = 0"
        }
        Driver::Mariadb => "SET SESSION lock_wait_timeout = 1, max_statement_time = 2",
        Driver::Tidb => "SET SESSION lock_wait_timeout = 1",
        Driver::Diros | Driver::Starrocks => "",
        _ => {
            return Err(denied());
        }
    };
    if !settings.is_empty() {
        sqlx::raw_sql(settings)
            .execute(&mut *db)
            .await
            .map_err(database_error)?;
    }
    let begin = if target.driver == Driver::Tidb {
        if !tidb_metadata_lock_enabled(&mut db).await? {
            return Err(invalid("TiDB MCP 查询要求启用元数据锁"));
        }
        // TiDB's historical transactions cannot read the catalog. With the
        // normal transaction used for metadata locking, privileges enforce read-only access.
        let grants = sqlx::query_scalar::<_, String>("SHOW GRANTS")
            .fetch_all(&mut *db)
            .await
            .map_err(database_error)?;
        if !grants
            .iter()
            .any(|grant| grant.starts_with("GRANT SELECT ON "))
            || !grants.iter().all(|grant| {
                (grant.starts_with("GRANT USAGE ON ") || grant.starts_with("GRANT SELECT ON "))
                    && !grant.ends_with(" WITH GRANT OPTION")
            })
        {
            return Err(invalid(
                "TiDB MCP 查询要求使用仅授予 SELECT 且没有角色的数据库账号",
            ));
        }
        Some("START TRANSACTION")
    } else if matches!(target.driver, Driver::Diros | Driver::Starrocks) {
        None
    } else {
        Some("START TRANSACTION READ ONLY")
    };
    if let Some(begin) = begin {
        sqlx::raw_sql(begin)
            .execute(&mut *db)
            .await
            .map_err(database_error)?;
    }
    Ok((db, target.driver))
}

async fn lock_target(
    db: &mut MySqlConnection,
    driver: Driver,
    scope: &ObjectGrant,
    expected: Option<&TargetIdentity>,
) -> Result<TargetIdentity> {
    let schema = scope.schema.as_deref().ok_or_else(denied)?;
    let before = metadata(db, driver, schema, scope).await?;
    if expected.is_some_and(|expected| {
        if matches!(driver, Driver::Diros | Driver::Starrocks) {
            return !expected.validates_name_binding(&before);
        }
        if driver == Driver::Tidb {
            expected.schema != before.schema
                || expected.name != before.name
                || expected.fields.iter().any(|field| {
                    !before
                        .fields
                        .iter()
                        .any(|current| current.name == field.name)
                })
        } else {
            *expected != before
        }
    }) {
        return Err(invalid("对象或字段结构已变更，请重新配对"));
    }
    // Recheck the catalog after a table read. Transactional engines hold metadata locks.
    let field = identifier(&before.fields[0].name);
    let relation = before.relation();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SELECT {field} FROM {relation} LIMIT 0"
    )))
    .execute(&mut *db)
    .await
    .map_err(database_error)?;
    let after = metadata(db, driver, schema, scope).await?;
    if before != after {
        return Err(denied());
    }
    Ok(after)
}

async fn metadata(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
    scope: &ObjectGrant,
) -> Result<TargetIdentity> {
    if matches!(driver, Driver::Diros | Driver::Starrocks) {
        return analytic_metadata(db, driver, schema, scope).await;
    }
    let fields = sqlx::query_as::<_, (String, u64, String, String, Option<String>, String, String)>(
            "SELECT c.column_name, CAST(c.ordinal_position AS UNSIGNED),
                c.data_type, c.column_type, c.collation_name,
                COALESCE(c.generation_expression, ''), c.privileges
         FROM information_schema.columns c JOIN information_schema.tables t
           ON BINARY c.table_schema = BINARY t.table_schema AND BINARY c.table_name = BINARY t.table_name
         WHERE BINARY c.table_schema = BINARY DATABASE() AND BINARY c.table_schema = BINARY ?
           AND BINARY c.table_name = BINARY ? AND t.table_type = 'BASE TABLE'
           AND (? = 'TiDB' OR t.engine = 'InnoDB')
         ORDER BY c.ordinal_position",
    )
    .bind(schema)
    .bind(&scope.name)
    .bind(if driver == Driver::Tidb { "TiDB" } else { "InnoDB" })
    .fetch_all(&mut *db)
    .await
    .map_err(database_error)?;
    let key_columns = sqlx::query_as::<_, (Option<String>, bool)>(
        "SELECT column_name, sub_part IS NULL AND index_type = 'BTREE' FROM information_schema.statistics
         WHERE BINARY table_schema = BINARY ? AND BINARY table_name = BINARY ?
           AND index_name = 'PRIMARY'
         ORDER BY seq_in_index",
    )
    .bind(schema)
    .bind(&scope.name)
    .fetch_all(&mut *db)
    .await
    .map_err(database_error)?;

    let readable: Vec<Column> = fields
        .into_iter()
        .filter(|(_, _, _, _, _, generated, privileges)| {
            generated.is_empty() && privileges.split(',').any(|privilege| privilege == "select")
        })
        .map(
            |(name, ordinal, kind, declared_type, collation, _, _)| Column {
                name,
                ordinal,
                kind,
                declared_type,
                collation,
            },
        )
        .collect();
    let key_error = || invalid("查询授权要求表具有账号可读取、可排序的完整主键");
    let keys = key_columns
        .into_iter()
        .map(|(name, full)| {
            readable
                .iter()
                .find(|column| {
                    full && scope.fields.contains(&column.name)
                        && Some(column.name.as_str()) == name.as_deref()
                        && column.order().is_ok()
                })
                .cloned()
                .ok_or_else(key_error)
        })
        .collect::<Result<Vec<_>>>()?;
    if keys.is_empty() {
        return Err(key_error());
    }
    let fields = readable
        .into_iter()
        .filter(|column| column.projectable() && scope.fields.contains(&column.name))
        .collect::<Vec<_>>();
    if fields.is_empty()
        || scope
            .fields
            .iter()
            .any(|name| !fields.iter().any(|field| field.name == *name))
    {
        return Err(denied());
    }
    let (server_id, table_ids) = table_ids(db, driver, schema, &scope.name).await?;
    Ok(TargetIdentity {
        schema: schema.into(),
        name: scope.name.clone(),
        server_id,
        table_ids,
        fields,
        keys,
    })
}

async fn analytic_metadata(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
    scope: &ObjectGrant,
) -> Result<TargetIdentity> {
    let schema_literal = mysql_string_literal(schema);
    let name_literal = mysql_string_literal(&scope.name);
    let rows = sqlx::raw_sql(AssertSqlSafe(format!(
        "SELECT column_name, CAST(ordinal_position AS CHAR), data_type, column_type, collation_name
         FROM information_schema.columns
         WHERE table_schema = {schema_literal} AND table_name = {name_literal}
         ORDER BY ordinal_position"
    )))
    .fetch_all(&mut *db)
    .await
    .map_err(database_error)?;
    let columns = rows
        .into_iter()
        .map(|row| {
            Ok(Column {
                name: row.try_get(0).map_err(database_error)?,
                ordinal: row
                    .try_get::<String, _>(1)
                    .map_err(database_error)?
                    .parse()
                    .map_err(|_| invalid("分析型目录返回了无效的字段顺序"))?,
                kind: row.try_get(2).map_err(database_error)?,
                declared_type: row.try_get(3).map_err(database_error)?,
                collation: row.try_get(4).map_err(database_error)?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    if columns.is_empty() {
        return Err(denied());
    }
    let key = crate::mysql_analytics::table_key(db, schema, &scope.name)
        .await?
        .ok_or_else(|| invalid("分析型表结构化查询需要 PRIMARY KEY 或 UNIQUE KEY"))?;
    let keys = key
        .columns
        .into_iter()
        .map(|name| {
            columns
                .iter()
                .find(|column| column.name == name && column.order().is_ok())
                .cloned()
                .ok_or_else(|| invalid("查询授权要求完整、可排序的主键或唯一键"))
        })
        .collect::<Result<Vec<_>>>()?;
    if keys
        .iter()
        .any(|key| !scope.fields.iter().any(|field| field == &key.name))
    {
        return Err(invalid("结构化查询的主键字段必须包含在明确授权字段中"));
    }
    let fields = columns
        .into_iter()
        .filter(|column| column.projectable() && scope.fields.contains(&column.name))
        .collect::<Vec<_>>();
    if fields.is_empty()
        || scope
            .fields
            .iter()
            .any(|name| !fields.iter().any(|field| field.name == *name))
    {
        return Err(denied());
    }
    Ok(TargetIdentity {
        schema: schema.into(),
        name: scope.name.clone(),
        server_id: format!(
            "{}-name-bound",
            match driver {
                Driver::Diros => "doris",
                Driver::Starrocks => "starrocks",
                _ => return Err(denied()),
            }
        ),
        table_ids: Vec::new(),
        fields,
        keys,
    })
}

type TableIds = Vec<(String, String)>;

async fn table_ids(
    db: &mut MySqlConnection,
    driver: Driver,
    schema: &str,
    name: &str,
) -> Result<(String, TableIds)> {
    if driver == Driver::Tidb {
        let table_id = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT TIDB_TABLE_ID FROM information_schema.tables
             WHERE BINARY TABLE_SCHEMA = BINARY ? AND BINARY TABLE_NAME = BINARY ?
               AND TABLE_TYPE = 'BASE TABLE'",
        )
        .bind(schema)
        .bind(name)
        .fetch_optional(&mut *db)
        .await
        .map_err(database_error)?
        .flatten()
        .ok_or_else(|| invalid("当前连接无法验证该 TiDB 表的身份"))?;
        return Ok((
            "tidb-cluster".into(),
            vec![(format!("{schema}/{name}"), table_id.to_string())],
        ));
    }
    // InnoDB stores dictionary names in its filename character set.
    let internal = |value: &str| -> Result<String> {
        let mut result = String::new();
        for character in value.chars() {
            match character {
                'a'..='z' | 'A'..='Z' | '0'..='9' | '_' => result.push(character),
                ' ' | '-' | '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' => {
                    let _ = write!(result, "@{:04x}", u32::from(character));
                }
                _ => return Err(invalid("当前查询授权只支持可识别 InnoDB 表标识的名称")),
            }
        }
        Ok(result)
    };
    let internal_name = format!("{}/{}", internal(schema)?, internal(name)?);
    let (identity, catalog) = match driver {
        Driver::Mysql => ("@@server_uuid", "INNODB_TABLES"),
        Driver::Mariadb => ("@@server_uid", "INNODB_SYS_TABLES"),
        _ => {
            return Err(denied());
        }
    };
    let query = format!(
        "SELECT {identity}, NAME, CAST(TABLE_ID AS CHAR) FROM information_schema.{catalog}
         WHERE BINARY NAME = BINARY ? OR LEFT(BINARY NAME, OCTET_LENGTH(?) + 3)
              IN (CONCAT(BINARY ?, '#P#'), CONCAT(BINARY ?, '#p#'))
         ORDER BY BINARY NAME"
    );
    let ids = sqlx::query_as::<_, (String, String, String)>(AssertSqlSafe(query))
        .bind(&internal_name)
        .bind(&internal_name)
        .bind(&internal_name)
        .bind(&internal_name)
        .fetch_all(db)
        .await
        .map_err(|error| {
            if error
                .as_database_error()
                .and_then(|db| db.try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>())
                .is_some_and(|db| db.number() == 1227)
            {
                invalid("数据库账号需要 PROCESS 权限才能验证 InnoDB 表身份")
            } else {
                database_error(error)
            }
        })?;
    let server_id = ids
        .first()
        .ok_or_else(|| invalid("当前连接无法验证该 InnoDB 表的身份"))?
        .0
        .clone();
    Ok((
        server_id,
        ids.into_iter().map(|(_, name, id)| (name, id)).collect(),
    ))
}

async fn page(
    db: &mut MySqlConnection,
    target: &TargetIdentity,
    analytic: bool,
    request: &RecordsRequest,
    offset: u32,
    limit: u32,
) -> Result<RecordsPage> {
    let fields = request
        .fields
        .iter()
        .map(|name| target.field(name))
        .collect::<Result<Vec<_>>>()?;
    let projection = fields
        .iter()
        .map(|field| field.projection(analytic))
        .collect::<Vec<_>>()
        .join(", ");
    let payload = if analytic {
        format!("CAST(JSON_ARRAY({projection}) AS CHAR)")
    } else {
        format!("CAST(JSON_ARRAY({projection}) AS CHAR CHARACTER SET utf8mb4)")
    };
    let integer_cast = if analytic {
        "CAST(? AS DECIMAL(38, 0))"
    } else {
        "CAST(? AS DECIMAL(65, 0))"
    };
    let mut parameters = Vec::new();
    let mut predicates = Vec::new();
    for filter in &request.equals {
        let field = target.field(&filter.field)?;
        let name = identifier(&field.name);
        let cast = match &filter.value {
            FilterValue::Null => {
                predicates.push(format!("{name} IS NULL"));
                continue;
            }
            FilterValue::Integer(value)
                if field.is_integer() && field.declared_type.contains("unsigned") =>
            {
                parameters.push(
                    value
                        .parse::<u64>()
                        .map_err(|_| invalid("无符号整数筛选值无效"))?
                        .to_string(),
                );
                // DECIMAL keeps the full unsigned range when MySQL types prepared parameters.
                integer_cast
            }
            FilterValue::Integer(value) if field.is_integer() => {
                parameters.push(
                    value
                        .parse::<i64>()
                        .map_err(|_| invalid("整数筛选值无效"))?
                        .to_string(),
                );
                integer_cast
            }
            FilterValue::Integer(value) if field.kind == "decimal" => {
                parameters.push(
                    value
                        .parse::<i64>()
                        .map_err(|_| invalid("整数筛选值无效"))?
                        .to_string(),
                );
                integer_cast
            }
            FilterValue::Real(value)
                if value.is_finite() && matches!(field.kind.as_str(), "float" | "double") =>
            {
                parameters.push(value.to_string());
                "CAST(? AS DOUBLE)"
            }
            FilterValue::Text(value) if field.is_text() && value.len() <= 4096 => {
                parameters.push(value.clone());
                "?"
            }
            _ => return Err(invalid("筛选值的类型或大小不适用于该字段")),
        };
        predicates.push(format!("{name} = {cast}"));
    }
    let mut order = request
        .sort
        .iter()
        .map(|sort| {
            let field = target.field(&sort.field)?.order()?;
            let direction = if sort.descending { "DESC" } else { "ASC" };
            Ok(format!("{field} {direction}"))
        })
        .collect::<Result<Vec<_>>>()?;
    order.extend(target.keys.iter().map(|key| identifier(&key.name)));
    let conditions = if predicates.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", predicates.join(" AND "))
    };
    let relation = target.relation();
    let order = order.join(", ");
    let pagination = if analytic {
        format!("LIMIT {} OFFSET {offset}", u64::from(limit) + 1)
    } else {
        "LIMIT ? OFFSET ?".into()
    };
    let length = if analytic { "LENGTH" } else { "OCTET_LENGTH" };
    let sql = format!(
        "SELECT CASE WHEN {length}({payload}) <= {PAGE_BYTES} THEN {payload} END
         FROM {relation} {conditions} ORDER BY {order} {pagination}",
    );
    let mut query = sqlx::query_scalar::<_, Option<String>>(AssertSqlSafe(sql));
    for value in parameters {
        query = query.bind(value);
    }
    if !analytic {
        query = query.bind(u64::from(limit) + 1).bind(u64::from(offset));
    }
    let stream = query.fetch(db);
    collect_json_page(stream, &request.fields, limit, |index, value| {
        fields[index].cell(value)
    })
    .await
}
