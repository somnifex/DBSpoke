use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgConnection};

use crate::{
    Cell, Driver, Error, Profile, Result,
    agent::{
        FilterValue, ObjectGrant, PAGE_BYTES, RecordsPage, RecordsRequest, collect_json_page,
        denied, invalid,
    },
    grid::identifier,
    network::{DatabaseConnection, database_error},
};

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct TargetIdentity {
    schema: String,
    name: String,
    relation_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hypertable_id: Option<i32>,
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
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Column {
    name: String,
    number: i16,
    kind: String,
    modifier: i32,
}

impl Column {
    fn ordered(&self, driver: Driver) -> Result<String> {
        let name = identifier(&self.name);
        match self.kind.as_str() {
            "text" | "varchar" | "bpchar" | "name" => {
                if matches!(driver, Driver::Cockroachdb | Driver::Kwdb) {
                    Ok(name)
                } else {
                    Ok(format!("{name} COLLATE pg_catalog.\"C\""))
                }
            }
            "bool" | "int2" | "int4" | "int8" | "oid" | "float4" | "float8" | "numeric"
            | "uuid" | "date" | "time" | "timestamp" | "timestamptz" | "bytea" => Ok(name),
            _ => Err(invalid("该字段类型尚不支持排序")),
        }
    }

    fn filter(&self, value: &FilterValue) -> Result<(&str, String)> {
        let kind = self.kind.as_str();
        match (kind, value) {
            (
                "int2" | "int4" | "int8" | "oid" | "numeric" | "float4" | "float8",
                FilterValue::Integer(value),
            ) => {
                let integer = value
                    .parse::<i64>()
                    .map_err(|_| invalid("整数筛选值无效"))?;
                Ok((kind, integer.to_string()))
            }
            ("float4" | "float8" | "numeric", FilterValue::Real(value)) if value.is_finite() => {
                Ok((kind, value.to_string()))
            }
            ("text" | "varchar" | "bpchar" | "uuid", FilterValue::Text(value))
                if value.len() <= 4096 =>
            {
                Ok((kind, value.clone()))
            }
            _ => Err(invalid("筛选值的类型或大小不适用于该字段")),
        }
    }

    fn cell(&self, value: Option<String>) -> Cell {
        let Some(value) = value else {
            return Cell::Null;
        };
        match self.kind.as_str() {
            "int2" | "int4" | "int8" | "oid" => Cell::Integer(value),
            "float4" | "float8" => Cell::Real(value),
            "numeric" => Cell::Decimal(value),
            "bytea" => Cell::Blob(match value.strip_prefix(r"\x") {
                Some(hex) => format!("0x{hex}"),
                None => value,
            }),
            _ => Cell::Text(value),
        }
    }
}

pub(crate) async fn authorize(profile: &Profile, scope: &ObjectGrant) -> Result<TargetIdentity> {
    bounded(async {
        let mut db = connect(profile).await?;
        lock_target(&mut db, scope, None, driver(profile)?).await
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
        let mut db = connect(profile).await?;
        let driver = driver(profile)?;
        let current = lock_target(&mut db, scope, Some(identity), driver).await?;
        let page = page(&mut db, &current, request, offset, limit, driver).await?;
        if driver == Driver::Kwdb {
            sqlx::query("COMMIT")
                .execute(&mut *db)
                .await
                .map_err(database_error)?;
        }
        Ok(page)
    })
    .await
}

fn driver(profile: &Profile) -> Result<Driver> {
    profile
        .network
        .as_ref()
        .map(|target| target.driver)
        .ok_or_else(denied)
}

async fn bounded<T>(future: impl std::future::Future<Output = Result<T>>) -> Result<T> {
    tokio::time::timeout(Duration::from_secs(3), future)
        .await
        .map_err(|_| invalid("PostgreSQL 读取超时"))?
        .map_err(|error| match error {
            Error::QueryInterrupted => invalid("PostgreSQL 查询被数据库中止或达到语句时限"),
            error => error,
        })
}

async fn connect(profile: &Profile) -> Result<DatabaseConnection<PgConnection>> {
    let target = profile.network.as_ref().ok_or_else(denied)?;
    let mut db = target.postgres(&profile.network_credentials()?).await?;
    if target.driver == Driver::Kwdb {
        // KWDB 的时序库不受关系库只读事务约束。
        sqlx::raw_sql(
            "SET search_path = pg_catalog;
             SET bytea_output = 'hex';
             SET statement_timeout = '2s';
             BEGIN ISOLATION LEVEL SERIALIZABLE READ ONLY",
        )
        .execute(&mut *db)
        .await
        .map_err(database_error)?;
        let relational = sqlx::query_scalar::<_, bool>(
            "SELECT engine_type = 'RELATIONAL'
                     AND current_setting('transaction_read_only') = 'on'
             FROM [SHOW DATABASES] WHERE database_name = current_database()",
        )
        .fetch_optional(&mut *db)
        .await
        .map_err(database_error)?;
        if relational != Some(true) {
            return Err(invalid("KWDB 结构化读取要求已启用只读事务的关系库"));
        }
        return Ok(db);
    }
    sqlx::raw_sql(sqlx::AssertSqlSafe(
        "BEGIN READ ONLY;
         SET LOCAL search_path = pg_catalog;
         SET LOCAL bytea_output = 'hex';
         SET LOCAL row_security = on;
         SET LOCAL statement_timeout = '2s';
         SET LOCAL lock_timeout = '1s'"
            .to_owned(),
    ))
    .execute(&mut *db)
    .await
    .map_err(database_error)?;
    Ok(db)
}

async fn lock_target(
    db: &mut PgConnection,
    scope: &ObjectGrant,
    expected: Option<&TargetIdentity>,
    driver: Driver,
) -> Result<TargetIdentity> {
    let schema = scope.schema.as_deref().ok_or_else(denied)?;
    let before = metadata(db, scope, schema, driver).await?;
    if expected.is_some_and(|identity| identity.relation_oid != before.relation_oid) {
        return Err(invalid("对象或字段结构已变更，请重新配对"));
    }
    // PostgreSQL holds a relation lock. KWDB resolves the descriptor in the same transaction.
    let field = identifier(&before.fields[0].name);
    let relation = before.relation();
    sqlx::raw_sql(AssertSqlSafe(format!(
        "SELECT {field} FROM ONLY {relation} LIMIT 0"
    )))
    .execute(&mut *db)
    .await
    .map_err(database_error)?;
    let mut after = metadata(db, scope, schema, driver).await?;
    if before != after {
        return Err(denied());
    }
    if driver == Driver::Timescaledb {
        after.hypertable_id = timescale_hypertable(db, schema, &scope.name).await?;
    }
    if expected.is_some_and(|identity| *identity != after) {
        return Err(invalid("对象或字段结构已变更，请重新配对"));
    }
    Ok(after)
}

async fn timescale_hypertable(
    db: &mut PgConnection,
    schema: &str,
    name: &str,
) -> Result<Option<i32>> {
    let id = sqlx::query_scalar::<_, i32>(
        "SELECT id FROM _timescaledb_catalog.hypertable
         WHERE schema_name::text = $1 AND table_name::text = $2",
    )
    .bind(schema)
    .bind(name)
    .fetch_optional(&mut *db)
    .await
    .map_err(database_error)?;
    if let Some(hypertable_id) = id {
        let supported = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT 1 FROM pg_extension
                            WHERE extname = 'timescaledb' AND extversion = '2.23.1')
                    AND current_setting('timescaledb.restoring', true) IS NOT DISTINCT FROM 'off'
                    AND current_setting('timescaledb.disable_load', true) IS NOT DISTINCT FROM 'off'
                    AND current_setting('timescaledb.enable_optimizations', true) IS NOT NULL
                    AND NOT EXISTS (SELECT 1 FROM _timescaledb_catalog.dimension
                                    WHERE hypertable_id = $1 AND partitioning_func IS NOT NULL)
                    AND NOT EXISTS (SELECT 1 FROM _timescaledb_catalog.chunk
                                    WHERE hypertable_id = $1 AND osm_chunk AND NOT dropped)",
        )
        .bind(hypertable_id)
        .fetch_one(&mut *db)
        .await
        .map_err(database_error)?;
        if !supported {
            return Err(invalid(
                "超表查询要求已验证的 TimescaleDB 2.23.1 查询规划器、内置时间分块和本地存储",
            ));
        }
        // TimescaleDB expands registered chunks itself with both planner options enabled.
        sqlx::raw_sql(
            "SET LOCAL timescaledb.enable_optimizations = on;
             SET LOCAL timescaledb.enable_constraint_exclusion = on;
             SET LOCAL timescaledb.enable_tiered_reads = off",
        )
        .execute(&mut *db)
        .await
        .map_err(database_error)?;
    }
    Ok(id)
}

async fn metadata(
    db: &mut PgConnection,
    scope: &ObjectGrant,
    schema: &str,
    driver: Driver,
) -> Result<TargetIdentity> {
    // PostgreSQL 12 引入了表访问方法和生成列。只在匹配的旧版目录上
    // 接受 relam = 0，避免兼容引擎仅凭握手版本跳过验证。
    let legacy_heap =
        driver == Driver::Postgres && matches!(db.server_version_num(), Some(90600..120000));
    let key_expression = match driver {
        Driver::Kwdb => "a.attnum = ANY(i.indkey)",
        Driver::Cockroachdb => {
            "a.attnum = ANY(i.indkey) AND array_position(i.indkey, a.attnum) <= i.indnkeyatts"
        }
        Driver::Postgres => {
            "EXISTS (SELECT 1 FROM pg_constraint pk WHERE pk.conindid = i.indexrelid
                     AND pk.contype = 'p' AND a.attnum = ANY(pk.conkey))"
        }
        _ => "a.attnum = ANY(i.indkey[0:i.indnkeyatts - 1])",
    };
    let kwdb_columns = if driver == Driver::Kwdb {
        sqlx::query_scalar::<_, String>(
            "SELECT column_name::text FROM information_schema.columns
             WHERE table_schema = $1 AND table_name = $2
               AND is_generated = 'NO' AND is_hidden = 'NO'",
        )
        .bind(schema)
        .bind(&scope.name)
        .fetch_all(&mut *db)
        .await
        .map_err(database_error)?
    } else {
        Vec::new()
    };
    let readable_column = if driver == Driver::Kwdb || legacy_heap {
        "TRUE"
    } else {
        "a.attgenerated <> 'v'"
    };
    let heap_check = if legacy_heap {
        "c.relam = 0 AND NOT EXISTS (SELECT 1 FROM pg_am WHERE amname = 'heap')
         AND NOT EXISTS (SELECT 1 FROM pg_attribute
                         WHERE attrelid = 'pg_catalog.pg_attribute'::regclass AND attname = 'attgenerated')"
    } else if matches!(driver, Driver::Cockroachdb | Driver::Kwdb) {
        "c.relam = (SELECT oid FROM pg_am WHERE amname = 'prefix')"
    } else {
        "c.relam = (SELECT oid FROM pg_am WHERE amname = 'heap')"
    };
    let schema_privilege = if driver == Driver::Kwdb {
        // KWDB uses relation grants. SELECT privilege is checked for each column below.
        ""
    } else {
        "AND has_schema_privilege(n.oid, 'USAGE')"
    };
    let columns = sqlx::query_as::<_, (String, String, i16, String, i32, bool, bool)>(
        AssertSqlSafe(format!(
            "SELECT c.oid::text, a.attname::text, a.attnum,
                CASE WHEN t.typnamespace = 'pg_catalog'::regnamespace AND {readable_column}
                     THEN t.typname::text ELSE '' END, a.atttypmod,
                EXISTS (SELECT 1 FROM pg_index i
                        WHERE i.indrelid = c.oid AND i.indisprimary AND i.indisvalid
                          AND {key_expression}),
                has_column_privilege(c.oid, a.attnum, 'SELECT')
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
         JOIN pg_attribute a ON a.attrelid = c.oid
         JOIN pg_type t ON t.oid = a.atttypid
         WHERE n.nspname::text = $1 AND c.relname::text = $2 AND c.relkind = 'r'
           AND c.relpersistence <> 't'
           AND {heap_check}
           {schema_privilege} AND a.attnum > 0 AND NOT a.attisdropped
         ORDER BY a.attnum"
        )),
    )
    .bind(schema)
    .bind(&scope.name)
    .fetch_all(db)
    .await
    .map_err(database_error)?;
    let relation_oid = columns.first().ok_or_else(denied)?.0.clone();
    let mut fields = Vec::new();
    let mut keys = Vec::new();
    for (_, name, number, mut kind, modifier, key, selectable) in columns {
        if driver == Driver::Kwdb && !kwdb_columns.contains(&name) {
            kind.clear();
        }
        let column = Column {
            name,
            number,
            kind,
            modifier,
        };
        if key {
            if !scope.fields.contains(&column.name)
                || !selectable
                || column.ordered(driver).is_err()
            {
                return Err(invalid(
                    "查询授权要求 PostgreSQL 普通表具有账号可读取、可排序的主键",
                ));
            }
            keys.push(column.clone());
        }
        if selectable && !column.kind.is_empty() && scope.fields.contains(&column.name) {
            fields.push(column);
        }
    }
    if fields.is_empty()
        || scope
            .fields
            .iter()
            .any(|name| !fields.iter().any(|field| &field.name == name))
    {
        return Err(denied());
    }
    if keys.is_empty() {
        return Err(invalid(
            "查询授权要求 PostgreSQL 普通表具有账号可读取、可排序的主键",
        ));
    }
    Ok(TargetIdentity {
        schema: schema.into(),
        name: scope.name.clone(),
        relation_oid,
        hypertable_id: None,
        fields,
        keys,
    })
}

async fn page(
    db: &mut PgConnection,
    target: &TargetIdentity,
    request: &RecordsRequest,
    offset: u32,
    limit: u32,
    driver: Driver,
) -> Result<RecordsPage> {
    let type_schema = if driver == Driver::Kwdb {
        ""
    } else {
        "pg_catalog."
    };
    let fields = request
        .fields
        .iter()
        .map(|name| target.field(name))
        .collect::<Result<Vec<_>>>()?;
    let projection = fields
        .iter()
        .map(|field| format!("{}::{type_schema}text", identifier(&field.name)))
        .collect::<Vec<_>>();
    let mut parameters = Vec::new();
    let mut predicates = Vec::new();
    for filter in &request.equals {
        let field = target.field(&filter.field)?;
        let name = identifier(&field.name);
        if matches!(filter.value, FilterValue::Null) {
            predicates.push(format!("{name} IS NULL"));
        } else {
            let (kind, value) = field.filter(&filter.value)?;
            parameters.push(value);
            predicates.push(format!(
                "{name} = ${}::{type_schema}text::{type_schema}{kind}",
                parameters.len()
            ));
        }
    }
    let mut order = request
        .sort
        .iter()
        .map(|sort| {
            let field = target.field(&sort.field)?.ordered(driver)?;
            let direction = if sort.descending { "DESC" } else { "ASC" };
            Ok(format!("{field} {direction}"))
        })
        .collect::<Result<Vec<_>>>()?;
    for key in &target.keys {
        order.push(key.ordered(driver)?);
    }
    let conditions = if predicates.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", predicates.join(" AND "))
    };
    let sql = format!(
        "SELECT CASE WHEN pg_catalog.octet_length(payload) <= {PAGE_BYTES} THEN payload END
         FROM (SELECT pg_catalog.json_build_array({projection})::{type_schema}text AS payload
               FROM {only}{relation} {conditions} ORDER BY {order}
               LIMIT ${limit_param} OFFSET ${offset_param}) AS page",
        projection = projection.join(", "),
        only = if target.hypertable_id.is_none() {
            "ONLY "
        } else {
            ""
        },
        relation = target.relation(),
        order = order.join(", "),
        limit_param = parameters.len() + 1,
        offset_param = parameters.len() + 2,
    );
    let mut query = sqlx::query_scalar::<_, Option<String>>(AssertSqlSafe(sql));
    for value in parameters {
        query = query.bind(value);
    }
    let stream = query
        .bind(i64::from(limit) + 1)
        .bind(i64::from(offset))
        .fetch(db);
    collect_json_page(stream, &request.fields, limit, |index, value| {
        fields[index].cell(value)
    })
    .await
}
