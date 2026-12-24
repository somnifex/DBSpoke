use std::{collections::HashSet, time::Duration};

use serde::{Deserialize, Serialize};

use crate::{
    Cell, Error, Profile, Result,
    agent::{FilterValue, ObjectGrant, PAGE_BYTES, RecordsPage, RecordsRequest, denied, invalid},
    grid::identifier,
    oracle::{Connection, metadata, object_params},
};

#[derive(Clone, Deserialize, PartialEq, Serialize)]
pub(crate) struct TargetIdentity {
    owner: String,
    table: String,
    object_id: String,
    data_object_id: String,
    fields: Vec<[String; 3]>,
    keys: Vec<String>,
}

impl TargetIdentity {
    pub(crate) fn matches(&self, scope: &ObjectGrant) -> bool {
        scope.schema.as_deref() == Some(&self.owner) && scope.name == self.table
    }

    fn field(&self, name: &str) -> Result<&str> {
        self.fields
            .iter()
            .find(|field| field[0] == name)
            .map(|field| field[1].as_str())
            .ok_or_else(denied)
    }
}

pub(crate) async fn authorize(profile: &Profile, scope: &ObjectGrant) -> Result<TargetIdentity> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let mut db = connect(profile).await?;
        lock_target(&mut db, scope, None).await
    })
    .await
    .map_err(|_| invalid("Oracle 授权验证超时"))?
}

pub(crate) async fn read(
    profile: &Profile,
    scope: &ObjectGrant,
    identity: &TargetIdentity,
    request: &RecordsRequest,
    offset: u32,
    limit: u32,
) -> Result<RecordsPage> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let attempt = || read_page(profile, scope, identity, request, offset, limit);
        match attempt().await {
            Err(Error::OracleSnapshotChanged) => {
                // 重试在新会话的只读事务中复核原授权，两次尝试共享三秒总时限。
                tokio::time::sleep(Duration::from_secs(1)).await;
                attempt().await
            }
            result => result,
        }
    })
    .await
    .map_err(|_| invalid("Oracle 读取超时"))?
}

async fn read_page(
    profile: &Profile,
    scope: &ObjectGrant,
    identity: &TargetIdentity,
    request: &RecordsRequest,
    offset: u32,
    limit: u32,
) -> Result<RecordsPage> {
    let mut db = connect(profile).await?;
    let current = lock_target(&mut db, scope, Some(identity)).await?;
    let mut args = Vec::new();
    let mut fields = Vec::new();
    let mut distinct = HashSet::new();
    for name in &request.fields {
        current.field(name)?;
        if !distinct.insert(name) {
            return Err(invalid("返回字段重复"));
        }
        fields.push(identifier(name));
    }
    let mut predicates = Vec::new();
    for filter in &request.equals {
        let kind = current.field(&filter.field)?;
        let field = identifier(&filter.field);
        let value = match (&filter.value, kind) {
            (FilterValue::Null, _) => {
                predicates.push(format!("{field} IS NULL"));
                continue;
            }
            (FilterValue::Integer(value), "NUMBER" | "FLOAT") if value.parse::<i128>().is_ok() => {
                Cell::Decimal(value.clone())
            }
            (FilterValue::Real(value), "NUMBER" | "FLOAT") if value.is_finite() => {
                Cell::Decimal(value.to_string())
            }
            (FilterValue::Text(value), "CHAR" | "VARCHAR2" | "NCHAR" | "NVARCHAR2")
                if !value.is_empty() && value.len() <= 4096 =>
            {
                Cell::Text(value.clone())
            }
            _ => return Err(invalid("筛选值的类型或大小不适用于该 Oracle 字段")),
        };
        args.push(value);
        predicates.push(format!("{field} = :{}", args.len()));
    }
    let mut order = Vec::new();
    for sort in &request.sort {
        current.field(&sort.field)?;
        let direction = if sort.descending { "DESC" } else { "ASC" };
        order.push(format!("{} {direction}", identifier(&sort.field)));
    }
    order.extend(current.keys.iter().map(|key| identifier(key)));
    let predicate = if predicates.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", predicates.join(" AND "))
    };
    let relation = format!(
        "{}.{}",
        identifier(&current.owner),
        identifier(&current.table)
    );
    let sql = format!(
        "SELECT {} FROM {relation}{predicate} ORDER BY {} OFFSET :{} ROWS FETCH NEXT :{} ROWS ONLY",
        fields.join(", "),
        order.join(", "),
        args.len() + 1,
        args.len() + 2
    );
    args.extend([
        Cell::Integer(offset.to_string()),
        Cell::Integer((limit + 1).to_string()),
    ]);
    let page = db.query(&sql, &args, limit as usize, PAGE_BYTES).await?;
    if page.truncated && page.rows.is_empty() {
        return Err(invalid("单行数据超过响应上限，请减少返回字段"));
    }
    Ok(RecordsPage {
        fields: request.fields.clone(),
        rows: page.rows,
        has_more: page.truncated,
        source_revision: None,
    })
}

async fn connect(profile: &Profile) -> Result<Connection> {
    let target = profile.network.as_ref().ok_or_else(denied)?;
    let mut db = Connection::open(target, &profile.network_credentials()?).await?;
    db.query("SET TRANSACTION READ ONLY", &[], 0, 0).await?;
    Ok(db)
}

async fn lock_target(
    db: &mut Connection,
    scope: &ObjectGrant,
    expected: Option<&TargetIdentity>,
) -> Result<TargetIdentity> {
    let owner = scope.schema.as_deref().ok_or_else(denied)?;
    let before = identity(db, scope, owner).await?;
    if expected.is_some_and(|identity| identity != &before) {
        return Err(invalid("Oracle 表或字段结构已变更，请重新配对"));
    }
    let relation = format!("{}.{}", identifier(owner), identifier(&scope.name));
    db.query(
        &format!("LOCK TABLE {relation} IN ROW SHARE MODE NOWAIT"),
        &[],
        0,
        0,
    )
    .await?;
    let after = identity(db, scope, owner).await?;
    if before != after {
        return Err(invalid("Oracle 表或字段结构已变更，请重新配对"));
    }
    Ok(after)
}

async fn identity(db: &mut Connection, scope: &ObjectGrant, owner: &str) -> Result<TargetIdentity> {
    let args = object_params(owner, &scope.name);
    let sql = "SELECT TO_CHAR(o.OBJECT_ID), TO_CHAR(o.DATA_OBJECT_ID) FROM ALL_TABLES t
               JOIN ALL_OBJECTS o ON o.OWNER = t.OWNER AND o.OBJECT_NAME = t.TABLE_NAME AND o.OBJECT_TYPE = 'TABLE'
               WHERE t.OWNER = :1 AND t.TABLE_NAME = :2 AND t.TEMPORARY = 'N' AND t.PARTITIONED = 'NO'
                 AND t.IOT_TYPE IS NULL AND t.CLUSTER_NAME IS NULL AND t.NESTED = 'NO'
                 AND o.DATA_OBJECT_ID IS NOT NULL AND o.SECONDARY = 'N' AND o.GENERATED = 'N'
                 AND NOT EXISTS (SELECT 1 FROM ALL_EXTERNAL_TABLES x WHERE x.OWNER = t.OWNER AND x.TABLE_NAME = t.TABLE_NAME)
                 AND NOT EXISTS (SELECT 1 FROM ALL_POLICIES p WHERE p.OBJECT_OWNER = t.OWNER AND p.OBJECT_NAME = t.TABLE_NAME AND p.SEL = 'YES')";
    let [object_id, data_object_id] = metadata(db, sql, &args)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| invalid("此 Oracle 对象暂不支持结构化查询"))?;
    let sql = "SELECT COLUMN_NAME, DATA_TYPE,
                      TO_CHAR(INTERNAL_COLUMN_ID) || ':' || DATA_LENGTH || ':' || DATA_PRECISION || ':' || DATA_SCALE || ':' || CHAR_USED
               FROM ALL_TAB_COLS WHERE OWNER = :1 AND TABLE_NAME = :2
                 AND HIDDEN_COLUMN = 'NO' AND VIRTUAL_COLUMN = 'NO' ORDER BY INTERNAL_COLUMN_ID";
    let columns: Vec<[String; 3]> = metadata(db, sql, &args).await?;
    let mut fields = Vec::new();
    for name in &scope.fields {
        let field = columns
            .iter()
            .find(|column| &column[0] == name)
            .filter(|column| scalar(&column[1]))
            .ok_or_else(|| invalid("Oracle 查询授权要求可直接读取的标量字段"))?;
        fields.push(field.clone());
    }
    let sql = "SELECT k.COLUMN_NAME FROM ALL_CONSTRAINTS p JOIN ALL_CONS_COLUMNS k
                 ON k.OWNER = p.OWNER AND k.CONSTRAINT_NAME = p.CONSTRAINT_NAME
               WHERE p.OWNER = :1 AND p.TABLE_NAME = :2 AND p.CONSTRAINT_TYPE = 'P' AND p.STATUS = 'ENABLED'
                 AND p.VALIDATED = 'VALIDATED' AND p.DEFERRABLE = 'NOT DEFERRABLE' ORDER BY k.POSITION";
    let keys: Vec<String> = metadata(db, sql, &args)
        .await?
        .into_iter()
        .map(|[name]| name)
        .collect();
    if keys.is_empty()
        || keys.iter().any(|key| {
            !scope.fields.contains(key)
                || !columns
                    .iter()
                    .any(|field| &field[0] == key && scalar(&field[1]))
        })
    {
        return Err(invalid("Oracle 查询要求可读取的稳定主键"));
    }
    Ok(TargetIdentity {
        owner: owner.into(),
        table: scope.name.clone(),
        object_id,
        data_object_id,
        fields,
        keys,
    })
}

fn scalar(kind: &str) -> bool {
    matches!(
        kind,
        "NUMBER" | "FLOAT" | "CHAR" | "NCHAR" | "VARCHAR2" | "NVARCHAR2" | "RAW" | "DATE"
    )
}
