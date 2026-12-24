use std::{
    collections::BTreeSet,
    future::Future,
    path::Path,
    time::{Duration, Instant},
};

use futures_util::{Stream, TryStreamExt};
use rusqlite::{params, params_from_iter, types::Value};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
pub mod policy;
pub mod write;
use policy::PairOptions;
use zeroize::Zeroizing;

use crate::{
    Cell, Driver, Error, FileDriver, ObjectColumn, Profile, Result, SchemaObject, Store, duck,
    duck_file, grid,
    meilisearch::{Index, SearchClient, SearchEngine},
    meilisearch_agent, mysql_agent, native_sql, oracle_agent, postgres_agent, redis_agent, sqlite,
};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectGrant {
    pub name: String,
    #[serde(default)]
    pub schema: Option<String>,
    pub fields: Vec<String>,
    pub query: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grant {
    pub id: String,
    pub client: String,
    pub name: String,
    pub connection: String,
    pub objects: Vec<ObjectGrant>,
    pub by_name: bool,
    pub duck_file_bound: bool,
    pub expires_at: Option<i64>,
    pub page_limit: u32,
    pub page_kib: u32,
    pub timeout_seconds: u32,
    pub write_grants: Vec<write::WriteGrant>,
    #[serde(skip)]
    postgres_targets: Vec<postgres_agent::TargetIdentity>,
    #[serde(skip)]
    mysql_targets: Vec<mysql_agent::TargetIdentity>,
    #[serde(skip)]
    oracle_targets: Vec<oracle_agent::TargetIdentity>,
    #[serde(skip)]
    search_targets: Vec<SearchIdentity>,
    #[serde(skip)]
    duck_file: Option<duck_file::Identity>,
    #[serde(skip)]
    sqlite_write_file: Option<duck_file::Identity>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SearchIdentity {
    pub(crate) index: String,
    #[serde(rename = "created_at")]
    revision: String,
}

impl SearchIdentity {
    pub(crate) fn matches(&self, index: &crate::meilisearch::Index) -> bool {
        self.index == index.uid && self.revision == index.created_at
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct StoredScope {
    objects: Vec<ObjectGrant>,
    #[serde(default)]
    write_grants: Vec<write::WriteGrant>,
    expires_at: Option<i64>,
    #[serde(default = "max_page_limit")]
    page_limit: u32,
    #[serde(default = "max_page_kib")]
    page_kib: u32,
    #[serde(default = "max_timeout_seconds")]
    timeout_seconds: u32,
    #[serde(default)]
    by_name: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    targets: Vec<postgres_agent::TargetIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mysql_targets: Vec<mysql_agent::TargetIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    oracle_targets: Vec<oracle_agent::TargetIdentity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    search_targets: Vec<SearchIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    duck_file: Option<duck_file::Identity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sqlite_write_file: Option<duck_file::Identity>,
}

fn max_page_limit() -> u32 {
    100
}

fn max_page_kib() -> u32 {
    256
}
fn max_timeout_seconds() -> u32 {
    30
}

pub(crate) fn validate_limits(rows: u32, kib: u32, seconds: u32) -> Result<()> {
    if !(1..=max_page_limit()).contains(&rows) {
        return Err(invalid("每页最多允许 1 至 100 行"));
    }
    if !(1..=max_page_kib()).contains(&kib) || !(1..=max_timeout_seconds()).contains(&seconds) {
        return Err(invalid(
            "每页数据量须为 1 至 256 KiB，读取超时须为 1 至 30 秒",
        ));
    }
    Ok(())
}

impl Grant {
    fn permits_structure(&self, adapter: crate::adapters::Adapter) -> bool {
        adapter.agent_structure
            && (!adapter.agent_structure_by_name || self.by_name)
            && (!self.by_name || adapter.agent_structure_by_name || adapter.agent_query_by_name)
    }

    fn from_storage(
        id: String,
        client: String,
        name: String,
        connection: String,
        scope: &str,
    ) -> Result<Self> {
        let fields: StoredScope = serde_json::from_str(scope)?;
        validate_limits(fields.page_limit, fields.page_kib, fields.timeout_seconds)?;
        Ok(Self {
            id,
            client,
            name,
            connection,
            objects: fields.objects,
            by_name: fields.by_name,
            duck_file_bound: fields.duck_file.is_some(),
            expires_at: fields.expires_at,
            page_limit: fields.page_limit,
            page_kib: fields.page_kib,
            timeout_seconds: fields.timeout_seconds,
            write_grants: fields.write_grants,
            postgres_targets: fields.targets,
            mysql_targets: fields.mysql_targets,
            oracle_targets: fields.oracle_targets,
            search_targets: fields.search_targets,
            duck_file: fields.duck_file,
            sqlite_write_file: fields.sqlite_write_file,
        })
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantStatus {
    #[serde(flatten)]
    grant: Grant,
    pub effective: policy::Access,
    pub source: String,
    pub configured: policy::Access,
    pub ceiling: policy::Access,
    pub write: write::WritePolicy,
    pub restriction: Option<&'static str>,
    pub revision: i64,
}

fn load_grants(db: &rusqlite::Connection, client: Option<&str>) -> Result<Vec<Grant>> {
    let mut query = db.prepare("SELECT g.id, g.client, c.name, g.connection, g.scope FROM agent_grants g
        JOIN agent_clients c ON g.client = c.id WHERE ?1 IS NULL OR g.client = ?1 ORDER BY c.name,g.rowid")?;
    let mut rows = query.query([client])?;
    let mut result = vec![];
    while let Some(row) = rows.next()? {
        result.push(Grant::from_storage(
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            &row.get::<_, String>(4)?,
        )?);
    }
    Ok(result)
}

#[derive(Serialize)]
pub struct Pairing {
    pub grant: Grant,
    pub token: String,
}

#[derive(Clone, Deserialize, JsonSchema, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RecordsRequest {
    pub connection: String,
    pub object: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    pub fields: Vec<String>,
    #[serde(default)]
    pub equals: Vec<Equality>,
    #[serde(default)]
    pub sort: Vec<Sort>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub cursor: Option<String>,
}

#[derive(Clone, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Equality {
    pub field: String,
    pub value: FilterValue,
}

#[derive(Clone, Deserialize, JsonSchema, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum FilterValue {
    Null,
    Integer(String),
    Real(f64),
    Text(String),
}

#[derive(Clone, Deserialize, JsonSchema, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Sort {
    pub field: String,
    #[serde(default)]
    pub descending: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordsPage {
    pub fields: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
    pub has_more: bool,
    #[serde(skip)]
    pub source_revision: Option<String>,
}

pub(crate) const PAGE_BYTES: usize = 256 * 1024;

impl RecordsPage {
    // 计入数组括号、分隔符和 JSON 转义。续页从实际返回的最后一行之后开始。
    fn bounded(mut self, bytes: usize) -> Result<Self> {
        let mut used = 2;
        for (index, row) in self.rows.iter().enumerate() {
            used += usize::from(index > 0) + serde_json::to_vec(row)?.len();
            if used > bytes {
                if index == 0 {
                    return Err(invalid("单行超过返回大小限制，请减少投影字段"));
                }
                self.rows.truncate(index);
                self.has_more = true;
                break;
            }
        }
        Ok(self)
    }
}

async fn timed_read<T>(duration: Duration, read: impl Future<Output = Result<T>>) -> Result<T> {
    let start = Instant::now();
    let outcome = tokio::time::timeout(duration, read).await;
    // 同步驱动在一次 poll 中也可能用尽时间。
    match outcome {
        Ok(value) if start.elapsed() < duration => value,
        _ => Err(invalid("读取已超时，未返回数据。请缩小查询范围后重试。")),
    }
}

pub(crate) async fn collect_json_page(
    stream: impl Stream<Item = sqlx::Result<Option<String>>>,
    fields: &[String],
    limit: u32,
    decode: impl Fn(usize, Option<String>) -> Cell,
) -> Result<RecordsPage> {
    futures_util::pin_mut!(stream);
    let mut rows = Vec::new();
    let mut remaining = PAGE_BYTES;
    let mut has_more = false;
    while let Some(payload) = stream
        .try_next()
        .await
        .map_err(crate::network::database_error)?
    {
        if rows.len() == limit as usize {
            has_more = true;
            break;
        }
        if let Some(payload) = payload {
            let values: Vec<Option<String>> = serde_json::from_str(&payload)?;
            if values.len() != fields.len() {
                return Err(invalid("数据库返回的字段数与投影不一致"));
            }
            let row = values
                .into_iter()
                .enumerate()
                .map(|(index, value)| decode(index, value))
                .collect::<Vec<_>>();
            let bytes = serde_json::to_vec(&row)?.len() + 1;
            if bytes <= remaining {
                remaining -= bytes;
                rows.push(row);
                continue;
            }
        }
        if rows.is_empty() {
            return Err(invalid("单行超过返回大小限制，请减少投影字段"));
        }
        has_more = true;
        break;
    }
    Ok(RecordsPage {
        fields: fields.to_vec(),
        rows,
        has_more,
        source_revision: None,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAuditEntry {
    id: i64,
    created_at: i64,
    grant_id: String,
    connection: Option<String>,
    operation: String,
    succeeded: bool,
    elapsed_ms: Option<i64>,
    returned_rows: Option<i64>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditFilter {
    pub changes: bool,
    pub search: String,
    pub succeeded: Option<bool>,
    pub client: Option<String>,
    pub connection: Option<String>,
    pub start: Option<i64>,
    pub end: Option<i64>,
}

impl Profile {
    // 配对草稿只持有摘要，文件标识保留在 Rust 内。
    fn pairing_target(&self, file: Option<duck_file::Identity>) -> Result<String> {
        let revision = self.revision().ok_or_else(denied)?;
        match file {
            Some(identity) => {
                let value = serde_json::to_vec(&(revision, identity))?;
                Ok(crate::store::revision_digest(&value))
            }
            None => Ok(revision.to_owned()),
        }
    }

    pub fn pairing_revision(&self) -> Result<String> {
        let file = if self.file_driver == FileDriver::Duckdb {
            Some(duck_file::CheckedFile::open(Path::new(&self.path))?.identity)
        } else {
            None
        };
        self.pairing_target(file)
    }

    pub fn check_pairing_revision(&self, expected: &str) -> Result<()> {
        if self.pairing_revision()? != expected {
            return Err(pairing_changed());
        }
        Ok(())
    }
}

fn pairing_changed() -> Error {
    invalid("连接配置或数据库文件已变化，请重新打开 MCP 权限并核对授权范围")
}

impl Store {
    // 只计算本地策略和驱动允许的上界。数据库账号、在线目录和对象身份在工具执行时复核。
    pub fn agent_grant_status(&self) -> Result<Vec<GrantStatus>> {
        use policy::Access;
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let snapshot = policy::policy(&tx)?;
        let now: i64 = tx.query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        let mut result = Vec::new();
        for grant in load_grants(&tx, None)? {
            let profile = crate::store::get_profile(&tx, &grant.connection)?;
            let adapter = profile.adapter();
            let (paused,expired):(bool,bool)=tx.query_row("SELECT c.paused,coalesce(k.expires_at<=unixepoch(),0) FROM agent_clients c JOIN agent_credentials k ON k.client=c.id WHERE c.id=?",[&grant.client],|row|Ok((row.get(0)?,row.get(1)?)))?;
            let (scope, source) =
                Self::scope_with_source(&tx, &grant.client, &grant.connection, &snapshot.settings)?;
            let level = scope.read_level();
            let wants_query = grant.objects.iter().any(|o| o.query);
            let (effective, restriction) = if snapshot.settings.paused {
                (Access::Deny, Some("全局访问已暂停"))
            } else if paused {
                (Access::Deny, Some("密钥已暂停"))
            } else if expired {
                (Access::Deny, Some("密钥已到期"))
            } else if grant.expires_at.is_some_and(|end| end <= now) {
                (Access::Deny, Some("本连接授权已到期，续期需重新确认范围"))
            } else if level == Access::Deny {
                (Access::Deny, Some("连接规则或全局上限已收紧"))
            } else if !grant.permits_structure(adapter)
                || (profile.file_driver == FileDriver::Duckdb && grant.duck_file.is_none())
            {
                (Access::Deny, Some("当前范围不可用，请重新配对"))
            } else if !wants_query {
                (Access::Structure, None)
            } else if level == Access::Structure
                || !adapter.agent_query
                || (adapter.agent_query_by_name && !grant.by_name)
            {
                (Access::Structure, Some("当前只允许查看结构"))
            } else {
                (Access::Query, None)
            };
            result.push(GrantStatus {
                source: source.into(),
                configured: scope.default_access,
                ceiling: scope.ceiling,
                write: scope.write,
                grant,
                effective,
                restriction,
                revision: snapshot.revision,
            });
        }
        Ok(result)
    }

    pub fn revoke_agent_at_revision(&self, id: &str, revision: i64) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if policy::policy(&tx)?.state_revision != revision
            || tx.execute("DELETE FROM agent_grants WHERE id=?", [id])? != 1
        {
            return Err(invalid("授权已变更，请刷新后重新确认"));
        }
        tx.commit()?;
        Ok(())
    }

    pub fn agent_grants(&self) -> Result<Vec<Grant>> {
        load_grants(&self.db()?, None)
    }

    pub async fn pair_agent(
        &self,
        name: String,
        connection: String,
        objects: Vec<ObjectGrant>,
    ) -> Result<Pairing> {
        self.pair_agent_with_binding(name, connection, objects, false)
            .await
    }

    pub async fn pair_agent_with_binding(
        &self,
        name: String,
        connection: String,
        objects: Vec<ObjectGrant>,
        by_name: bool,
    ) -> Result<Pairing> {
        self.create_pairing(
            name,
            connection,
            objects,
            by_name,
            None,
            PairOptions::default(),
        )
        .await
    }

    pub async fn pair_agent_at_revision(
        &self,
        name: String,
        connection: String,
        objects: Vec<ObjectGrant>,
        by_name: bool,
        revision: &str,
    ) -> Result<Pairing> {
        self.create_pairing(
            name,
            connection,
            objects,
            by_name,
            Some(revision),
            PairOptions::default(),
        )
        .await
    }

    pub async fn create_pairing(
        &self,
        name: String,
        connection: String,
        objects: Vec<ObjectGrant>,
        by_name: bool,
        revision: Option<&str>,
        options: PairOptions,
    ) -> Result<Pairing> {
        let page_limit = options.page_limit.unwrap_or_else(max_page_limit);
        let page_kib = options.page_kib.unwrap_or_else(max_page_kib);
        let timeout_seconds = options.timeout_seconds.unwrap_or_else(max_timeout_seconds);
        validate_limits(page_limit, page_kib, timeout_seconds)?;
        if name.trim().is_empty()
            || name.chars().count() > 100
            || objects.is_empty()
            || objects.len() > 100
        {
            return Err(invalid("请输入密钥名称并选择 1 至 100 个对象"));
        }
        let profile = self.get(&connection)?;
        if let Some(expected) = revision {
            profile.check_pairing_revision(expected)?;
        }
        let adapter = profile.adapter();
        if !adapter.agent_structure {
            return Err(invalid("该驱动尚未启用 Agent 访问"));
        }
        let wants_query = objects.iter().any(|object| object.query);
        if wants_query && !adapter.agent_query {
            return Err(invalid("此数据源目前只开放结构授权"));
        }
        let needs_name_confirmation =
            adapter.agent_structure_by_name || (adapter.agent_query_by_name && wants_query);
        if needs_name_confirmation && !by_name {
            return Err(invalid("请确认同一连接中的同名替换对象可以继承所选权限"));
        }
        if by_name && !needs_name_confirmation {
            return Err(invalid("当前授权范围无需按名称确认"));
        }
        let duckdb = profile.file_driver == FileDriver::Duckdb;
        let has_schemas = profile.network.is_some();
        let oracle = profile
            .network
            .as_ref()
            .is_some_and(|target| target.driver == Driver::Oracle);
        let visible = if is_time_series(&profile) {
            time_series_objects(&profile, &objects).await?
        } else if has_schemas && (!oracle || objects.iter().any(|object| !object.query)) {
            visible_objects(&profile).await?
        } else {
            Vec::new()
        };
        let mut used = std::collections::HashSet::new();
        let mut postgres_targets = Vec::new();
        let mut mysql_targets = Vec::new();
        let mut oracle_targets = Vec::new();
        let mut search_targets = Vec::new();
        let search = profile
            .meilisearch
            .as_ref()
            .map(|_| SearchClient::from_profile(&profile, true))
            .transpose()?;
        let message_catalog = match &search {
            Some(client) if client.engine().is_messaging() => Some(message_catalog(client).await?),
            _ => None,
        };
        for object in &objects {
            if !used.insert((&object.schema, &object.name))
                || object.fields.is_empty()
                || object.fields.len() > 100
            {
                return Err(invalid(
                    "每个对象须选择 1 至 100 个字段，且每个对象只能授权一次",
                ));
            }
            if duckdb {
                continue;
            }
            if profile.redis.is_some() {
                if object.schema.is_some() {
                    return Err(denied());
                }
                let columns = redis_agent_columns(&profile, &object.name).await?;
                if !object
                    .fields
                    .iter()
                    .all(|field| columns.iter().any(|column| &column.name == field))
                {
                    return Err(denied());
                }
                continue;
            }
            if let Some(search) = &search {
                if object.schema.is_some() {
                    return Err(denied());
                }
                if message_catalog
                    .as_ref()
                    .is_some_and(|catalog| !catalog.iter().any(|index| index.uid == object.name))
                {
                    return Err(denied());
                }
                let (revision, columns) = if message_catalog.is_none() {
                    let (index, columns) = agent_catalog(search_structure(search, &object.name))
                        .await?
                        .ok_or_else(denied)?;
                    (index.created_at, columns)
                } else {
                    let (index, columns) =
                        agent_catalog(search.index_structure(&object.name)).await?;
                    (index.created_at, columns)
                };
                if object
                    .fields
                    .iter()
                    .any(|field| !columns.iter().any(|column| &column.name == field))
                {
                    return Err(denied());
                }
                if object.query && search.engine() == SearchEngine::Meilisearch {
                    meilisearch_agent::validate_projection(&object.fields)?;
                }
                if message_catalog.is_none() && !adapter.agent_structure_by_name {
                    search_targets.push(SearchIdentity {
                        index: object.name.clone(),
                        revision,
                    });
                }
                continue;
            }
            if has_schemas {
                if oracle && object.query {
                    // Oracle 在同一个只读会话中核对指定表、字段和主键。
                    oracle_targets.push(oracle_agent::authorize(&profile, object).await?);
                    continue;
                }
                if !visible.iter().any(|item| object.matches(item)) {
                    return Err(denied());
                }
                let columns = visible_columns(&profile, object).await?;
                if object
                    .fields
                    .iter()
                    .any(|field| !columns.iter().any(|column| &column.name == field))
                {
                    return Err(denied());
                }
                if object.query
                    && let Some(target) = profile
                        .network
                        .as_ref()
                        .filter(|target| target.driver == Driver::Gbase8s)
                    && !target
                        .indexes(
                            profile.network_credentials()?,
                            object.schema.as_deref().unwrap_or_default(),
                            &object.name,
                        )
                        .await?
                        .iter()
                        .any(|index| index.primary_key)
                {
                    return Err(invalid("GBase 8s 结构化查询要求对象具有主键"));
                }
                if object.query
                    && profile.network.as_ref().is_some_and(|target| {
                        matches!(
                            target.driver,
                            Driver::Sqlserver | Driver::Firebird | Driver::Dameng | Driver::Iris
                        )
                    })
                {
                    native_sql::validate_agent_table(&profile, object).await?;
                }
                if object.query {
                    match profile.network.as_ref().map(|target| target.driver) {
                        Some(
                            Driver::Postgres
                            | Driver::Kingbase
                            | Driver::Timescaledb
                            | Driver::Cockroachdb
                            | Driver::Kwdb,
                        ) => postgres_targets
                            .push(postgres_agent::authorize(&profile, object).await?),
                        Some(
                            Driver::Mysql
                            | Driver::Mariadb
                            | Driver::Tidb
                            | Driver::Diros
                            | Driver::Starrocks,
                        ) => mysql_targets.push(mysql_agent::authorize(&profile, object).await?),
                        Some(Driver::Gbase8s) => {}
                        Some(Driver::Firebird) => {}
                        Some(Driver::Sqlserver) => {}
                        Some(Driver::Dameng) => {}
                        Some(Driver::Iris) => {}
                        Some(Driver::Influxdb) => {}
                        _ => {
                            return Err(denied());
                        }
                    }
                }
                continue;
            }
            if adapter.id != crate::AdapterId::Sqlite || object.schema.is_some() {
                return Err(denied());
            }
        }
        if adapter.id == crate::AdapterId::Sqlite {
            validate_sqlite_scope(&profile, &objects)?;
        }
        write::validate_pairing(&profile, &objects, &options.write_grants)?;
        let duck_file = if duckdb {
            let scopes = objects.clone();
            Some(
                duck_catalog(&profile, move |profile| {
                    duck::authorize_agent(profile, &scopes)
                })
                .await?,
            )
        } else {
            None
        };
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let target_snapshot = crate::store::get_profile(&tx, &connection)?;
        if !profile.same_agent_target(&target_snapshot) {
            return Err(denied());
        }
        if let Some(expected) = revision
            && target_snapshot.pairing_target(duck_file)? != expected
        {
            return Err(pairing_changed());
        }
        let current = policy::policy(&tx)?;
        let effective = if let Some(client) = options.client.as_deref() {
            if let Some(scope_policy) = options.scope_policy.as_ref() {
                Store::apply_scope_policy_in_tx(
                    &tx,
                    client,
                    "connection",
                    &connection,
                    scope_policy,
                    false,
                )?;
            }
            Store::effective_scope_access(&tx, client, &connection, &current.settings)?
        } else if current.settings.paused {
            policy::Access::Deny
        } else {
            current.settings.level(&connection)
        };
        if effective
            < if wants_query {
                policy::Access::Query
            } else {
                policy::Access::Structure
            }
        {
            return Err(denied());
        }
        if !options.write_grants.is_empty() {
            let write_policy = if let Some(client) = options.client.as_deref() {
                Store::effective_scope_policy(&tx, client, &connection, &current.settings)?.write
            } else {
                current.settings.write
            };
            if write_policy == write::WritePolicy::Disabled {
                return Err(denied());
            }
        }
        if let Some(end) = options.grant_expires_at
            && !tx.query_row("SELECT ? > unixepoch()", [end], |r| r.get::<_, bool>(0))?
        {
            return Err(invalid("连接授权的有效期须晚于当前时间"));
        }
        let fields = StoredScope {
            objects,
            write_grants: options.write_grants.clone(),
            sqlite_write_file: if options.write_grants.is_empty() {
                None
            } else {
                Some(duck_file::CheckedFile::open(Path::new(&profile.path))?.identity)
            },
            expires_at: options.grant_expires_at,
            page_limit,
            page_kib,
            timeout_seconds,
            by_name,
            targets: postgres_targets,
            mysql_targets,
            oracle_targets,
            search_targets,
            duck_file,
        };
        let stored_scope = serde_json::to_string(&fields)?;
        let (id, client, token) =
            policy::save_pairing(&tx, name.trim(), &connection, &stored_scope, options)?;
        let grant = Grant::from_storage(
            id,
            client,
            name.trim().to_owned(),
            connection,
            &stored_scope,
        )?;
        tx.commit()?;
        Ok(Pairing { grant, token })
    }

    pub fn revoke_agent(&self, id: &str) -> Result<()> {
        self.db()?
            .execute("DELETE FROM agent_grants WHERE id = ?", [id])?;
        Ok(())
    }

    pub fn authenticate_agent(&self, id: &str, token: &str) -> Result<Grant> {
        self.authorized(id, token)?
            .grants
            .into_iter()
            .next()
            .ok_or_else(denied)
    }

    fn record_agent_call(
        &self,
        id: &str,
        connection: &str,
        operation: &str,
        succeeded: bool,
        elapsed_ms: i64,
        returned_rows: Option<i64>,
    ) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        tx.execute(
            "INSERT INTO agent_audit (grant_id, connection, operation, succeeded, elapsed_ms, returned_rows)
             VALUES (?, ?, ?, ?, ?, ?)",
            params![id, (!connection.is_empty()).then_some(connection), operation, succeeded, elapsed_ms, returned_rows],
        )?;
        tx.execute(
            "DELETE FROM agent_audit WHERE id <= (SELECT max(id) - 10000 FROM agent_audit)",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn agent_audit(&self) -> Result<Vec<AgentAuditEntry>> {
        Ok(self.agent_audit_page(None)?.entries)
    }

    pub fn agent_audit_page(
        &self,
        before: Option<i64>,
    ) -> Result<crate::HistoryPage<AgentAuditEntry>> {
        self.filtered_agent_audit(before, AuditFilter::default())
    }

    pub fn filtered_agent_audit(
        &self,
        before: Option<i64>,
        filter: AuditFilter,
    ) -> Result<crate::HistoryPage<AgentAuditEntry>> {
        if matches!((filter.start, filter.end), (Some(start), Some(end)) if start >= end) {
            return Err(invalid("结束时间须晚于开始时间"));
        }
        let db = self.db()?;
        let source = if filter.changes {
            "SELECT id,created_at,coalesce(client,'') grant_id,connection,operation,1 succeeded,NULL elapsed_ms,NULL returned_rows FROM agent_changes"
        } else {
            "SELECT * FROM agent_audit"
        };
        let sql=format!("SELECT a.id,unixepoch(a.created_at),a.grant_id,a.connection,a.operation,a.succeeded,a.elapsed_ms,a.returned_rows
             FROM ({source}) a LEFT JOIN agent_clients c ON a.grant_id=c.id LEFT JOIN profiles p ON p.id=a.connection
             WHERE a.id < ?1 AND (?2 IS NULL OR a.succeeded=?2) AND (?3 IS NULL OR a.grant_id=?3)
             AND (?4 IS NULL OR a.connection=?4) AND (?5='' OR instr(lower(a.operation||' '||coalesce(c.name,a.grant_id)||' '||coalesce(p.name,a.connection,'')),lower(?5))>0)
             AND (?6 IS NULL OR unixepoch(a.created_at)>=?6) AND (?7 IS NULL OR unixepoch(a.created_at)<?7)
             ORDER BY a.id DESC LIMIT ?8");
        let mut query = db.prepare(&sql)?;
        Ok(crate::HistoryPage::new(
            query
                .query_map(
                    params![
                        before.unwrap_or(i64::MAX),
                        filter.succeeded,
                        filter.client,
                        filter.connection,
                        filter.search.trim(),
                        filter.start,
                        filter.end,
                        crate::HistoryPage::<AgentAuditEntry>::FETCH,
                    ],
                    |row| {
                        Ok(AgentAuditEntry {
                            id: row.get(0)?,
                            created_at: row.get(1)?,
                            grant_id: row.get(2)?,
                            connection: row.get(3)?,
                            operation: row.get(4)?,
                            succeeded: row.get(5)?,
                            elapsed_ms: row.get(6)?,
                            returned_rows: row.get(7)?,
                        })
                    },
                )?
                .collect::<rusqlite::Result<_>>()?,
        ))
    }

    pub fn clear_agent_audit(&self) -> Result<()> {
        self.db()?.execute("DELETE FROM agent_audit", [])?;
        Ok(())
    }
}

pub struct Session {
    store: Store,
    id: String,
    token: Zeroizing<String>,
    write_session: Option<String>,
}

impl Session {
    pub fn access_generation(&self) -> Result<i64> {
        Ok(self.store.authorized(&self.id, &self.token)?.generation)
    }

    pub fn new(store: Store, id: String, token: Zeroizing<String>) -> Self {
        Self {
            store,
            id,
            token,
            write_session: None,
        }
    }

    /// 会话身份只在服务端建立，客户端请求不能指定或续用。
    pub fn stdio(store: Store, id: String, token: Zeroizing<String>) -> Self {
        Self {
            store,
            id,
            token,
            write_session: Some(uuid::Uuid::new_v4().to_string()),
        }
    }

    async fn call<T, F>(
        &self,
        operation: &str,
        target: Option<&str>,
        action: impl FnOnce(Vec<Grant>) -> F,
        row_count: impl FnOnce(&T) -> Option<i64>,
    ) -> Result<T>
    where
        F: Future<Output = Result<T>>,
    {
        let start = Instant::now();
        let authorized = self.store.authorized(&self.id, &self.token)?;
        let generation = authorized.generation;
        let mut grants = authorized.grants;
        let connection = target
            .filter(|id| grants.iter().any(|g| g.connection == *id))
            .or_else(|| {
                (target.is_none() && grants.len() == 1).then(|| grants[0].connection.as_str())
            })
            .unwrap_or_default()
            .to_owned();
        if let Some(target) = target {
            grants.retain(|grant| grant.connection == target);
        }
        // 截止时间经过时没有数据库写入，代次不会改变。只复查本次实际使用的授权。
        let used = grants.iter().map(|g| g.id.clone()).collect::<Vec<_>>();
        let result = if grants.is_empty() {
            Err(denied())
        } else {
            action(grants).await
        };
        let recheck = || {
            let current = self.store.authorized(&self.id, &self.token)?;
            if current.generation != generation
                || used
                    .iter()
                    .any(|id| !current.grants.iter().any(|g| g.id == *id))
            {
                return Err(denied());
            }
            Ok(())
        };
        let authorized = recheck();
        let returned_rows = if authorized.is_ok() {
            result.as_ref().ok().and_then(row_count)
        } else {
            None
        };
        self.store.record_agent_call(
            &self.id,
            &connection,
            operation,
            result.is_ok() && authorized.is_ok(),
            i64::try_from(start.elapsed().as_millis()).unwrap_or(i64::MAX),
            returned_rows,
        )?;
        authorized?;
        recheck()?;
        result
    }

    pub async fn connection(&self) -> Result<serde_json::Value> {
        self.call("list_connections",None, |grants| async move {
            let mut connections = Vec::with_capacity(grants.len());
            for grant in grants {
            let profile = self.profile(&grant, &grant.connection)?;
            if profile.file_driver == FileDriver::Duckdb {
                let identity = grant.duck_file.ok_or_else(duck_file::changed)?;
                duck_catalog(&profile, move |profile| {
                    if duck_file::CheckedFile::open(Path::new(&profile.path))?.identity != identity {
                        return Err(duck_file::changed());
                    }
                    Ok(())
                }).await?;
            }
            let adapter = profile.adapter();
            let query = adapter.agent_query
                && (!adapter.agent_query_by_name || grant.by_name)
                && grant.objects.iter().any(|item| item.query);
            connections.push(serde_json::json!({"id":profile.id,"name":profile.name,"driver":adapter.id,"query":query}));
            }
            Ok(serde_json::json!({"connections":connections}))
        }, |_| None).await
    }

    pub async fn objects(&self, connection: &str) -> Result<Vec<SchemaObject>> {
        self.call(
            "list_objects",
            Some(connection),
            |mut grants| async move {
                let grant = grants.pop().ok_or_else(denied)?;
                let profile = self.profile(&grant, connection)?;
                if profile.redis.is_some() {
                    return agent_catalog(async {
                        let mut client = crate::redis_store::Client::from_profile(&profile).await?;
                        let mut keys = Vec::new();
                        for scope in &grant.objects {
                            if let Ok(kind) = redis_agent::key_kind(&mut client, &scope.name).await
                                && scope.fields.iter().any(|field| {
                                    kind.columns().iter().any(|(name, _)| name == field)
                                })
                            {
                                keys.push(SchemaObject {
                                    name: scope.name.clone(),
                                    kind: "key".into(),
                                    schema: None,
                                });
                            }
                        }
                        Ok(keys)
                    })
                    .await;
                }
                if profile.meilisearch.is_some() {
                    let client = SearchClient::from_profile(&profile, true)?;
                    if client.engine().is_messaging() {
                        return Ok(message_catalog(&client)
                            .await?
                            .into_iter()
                            .map(|index| client.schema_object(index))
                            .filter(|item| grant.objects.iter().any(|scope| scope.matches(item)))
                            .collect());
                    }
                    return agent_catalog(async {
                        futures_util::stream::iter(grant.objects.iter().map(Ok))
                            .map_ok(|scope| async {
                                let current =
                                    granted_search_structure(&client, &grant, scope).await?;
                                Ok(current
                                    .filter(|(_, columns)| {
                                        columns
                                            .iter()
                                            .any(|column| scope.fields.contains(&column.name))
                                    })
                                    .map(|(index, _)| client.schema_object(index)))
                            })
                            .try_buffered(8)
                            .try_filter_map(|object| async { Ok(object) })
                            .try_collect()
                            .await
                    })
                    .await;
                }
                if is_time_series(&profile) {
                    return time_series_objects(&profile, &grant.objects).await;
                }
                let visible = if profile.file_driver == FileDriver::Duckdb {
                    let identity = grant.duck_file.ok_or_else(duck_file::changed)?;
                    duck_catalog(&profile, move |profile| {
                        duck::agent_objects(profile, identity)
                    })
                    .await?
                } else {
                    visible_objects(&profile).await?
                };
                Ok(visible
                    .into_iter()
                    .filter(|item| grant.objects.iter().any(|scope| scope.matches(item)))
                    .collect())
            },
            |_| None,
        )
        .await
    }

    pub async fn describe(
        &self,
        connection: &str,
        schema: Option<&str>,
        object: &str,
    ) -> Result<Vec<ObjectColumn>> {
        self.call(
            "describe_object",
            Some(connection),
            |mut grants| async move {
                let grant = grants.pop().ok_or_else(denied)?;
                let profile = self.profile(&grant, connection)?;
                let scope = scope(&grant, schema, object)?;
                let columns = if profile.meilisearch.is_some() {
                    let client = SearchClient::from_profile(&profile, true)?;
                    if client.engine().is_messaging() {
                        if !message_catalog(&client)
                            .await?
                            .iter()
                            .any(|item| item.uid == scope.name)
                        {
                            return Err(denied());
                        }
                        agent_catalog(client.index_structure(&scope.name))
                            .await
                            .map_err(|_| denied())?
                            .1
                    } else {
                        agent_catalog(granted_search_structure(&client, &grant, scope))
                            .await?
                            .ok_or_else(denied)?
                            .1
                    }
                } else if profile.file_driver == FileDriver::Duckdb {
                    let identity = grant.duck_file.ok_or_else(duck_file::changed)?;
                    let scope = scope.clone();
                    duck_catalog(&profile, move |profile| {
                        duck::agent_describe(profile, identity, &scope)
                    })
                    .await?
                } else {
                    visible_columns(&profile, scope)
                        .await
                        .map_err(|_| denied())?
                };
                let visible: Vec<_> = columns
                    .into_iter()
                    .filter(|column| scope.fields.contains(&column.name))
                    .collect();
                if visible.is_empty() {
                    return Err(denied());
                }
                Ok(visible)
            },
            |_| None,
        )
        .await
    }

    pub async fn read(&self, request: &RecordsRequest, offset: u32) -> Result<RecordsPage> {
        self.read_at_revision(request, offset, None).await
    }

    pub async fn read_at_revision(
        &self,
        request: &RecordsRequest,
        offset: u32,
        source_revision: Option<&str>,
    ) -> Result<RecordsPage> {
        self.read_page(request, Some((offset, source_revision)))
            .await
    }

    /// 首页的位置为 (0, None)。客户端提供的游标失效时传入 None，拒绝读取并记录失败。
    pub async fn read_page(
        &self,
        request: &RecordsRequest,
        position: Option<(u32, Option<&str>)>,
    ) -> Result<RecordsPage> {
        self.call(
            "read_records",
            Some(&request.connection),
            |mut grants| async move {
                let grant = grants.pop().ok_or_else(denied)?;
                let bytes = grant.page_kib as usize * 1024;
                let duration = Duration::from_secs(grant.timeout_seconds.into());
                let deadline = Instant::now() + duration;
                // 驱动分支的 future 较大，避免超时包装和外层调用在栈上反复嵌套。
                let read = Box::pin(self.read_granted(&grant, request, position, deadline));
                timed_read(duration, async { read.await?.bounded(bytes) }).await
            },
            |page| i64::try_from(page.rows.len()).ok(),
        )
        .await
    }

    async fn read_granted(
        &self,
        grant: &Grant,
        request: &RecordsRequest,
        position: Option<(u32, Option<&str>)>,
        deadline: Instant,
    ) -> Result<RecordsPage> {
        let profile = self.profile(grant, &request.connection)?;
        let scope = scope(grant, request.schema.as_deref(), &request.object)?;
        let adapter = profile.adapter();
        if !scope.query || !adapter.agent_query || (adapter.agent_query_by_name && !grant.by_name) {
            return Err(denied());
        }
        let (offset, source_revision) =
            position.ok_or_else(|| invalid("游标已过期或查询参数已变更"))?;
        let limit = check_page(request, offset, grant.page_limit)?;
        if profile.redis.is_some() {
            return agent_catalog(redis_agent::read(
                &profile,
                scope,
                request,
                offset,
                limit,
                source_revision,
                grant.page_kib as usize * 1024,
            ))
            .await;
        }
        if profile.meilisearch.is_some() {
            let client = SearchClient::from_profile(&profile, true)?;
            return match client.engine() {
                SearchEngine::Chroma => {
                    let identity = grant
                        .search_targets
                        .iter()
                        .find(|target| target.index == scope.name)
                        .ok_or_else(denied)?;
                    agent_catalog(client.chroma_agent_read(
                        scope,
                        identity,
                        request,
                        offset,
                        limit,
                        source_revision,
                    ))
                    .await
                }
                SearchEngine::Etcd => {
                    let identity = grant
                        .search_targets
                        .iter()
                        .find(|target| target.index == scope.name)
                        .ok_or_else(denied)?;
                    agent_catalog(client.etcd_agent_read(scope, identity, request)).await
                }
                SearchEngine::Zookeeper => {
                    let identity = grant
                        .search_targets
                        .iter()
                        .find(|target| target.index == scope.name)
                        .ok_or_else(denied)?;
                    agent_catalog(client.zk_agent_read(scope, identity, request)).await
                }
                SearchEngine::Mongodb => {
                    let identity = grant
                        .search_targets
                        .iter()
                        .find(|target| target.index == scope.name)
                        .ok_or_else(denied)?;
                    agent_catalog(client.mongo_agent_read(
                        scope,
                        identity,
                        request,
                        offset,
                        limit,
                        source_revision,
                    ))
                    .await
                }
                SearchEngine::Meilisearch => {
                    meilisearch_agent::read(&client, scope, request, offset, limit, source_revision)
                        .await
                }
                _ => Err(denied()),
            };
        }
        if let Some(target) = &profile.network {
            return match target.driver {
                Driver::Postgres
                | Driver::Kingbase
                | Driver::Timescaledb
                | Driver::Cockroachdb
                | Driver::Kwdb => {
                    let identity = grant
                        .postgres_targets
                        .iter()
                        .find(|target| target.matches(scope))
                        .ok_or_else(denied)?;
                    postgres_agent::read(&profile, scope, identity, request, offset, limit).await
                }
                Driver::Mysql
                | Driver::Mariadb
                | Driver::Tidb
                | Driver::Diros
                | Driver::Starrocks => {
                    let identity = grant
                        .mysql_targets
                        .iter()
                        .find(|target| target.matches(scope))
                        .ok_or_else(denied)?;
                    mysql_agent::read(&profile, scope, identity, request, offset, limit).await
                }
                Driver::Oracle => {
                    let identity = grant
                        .oracle_targets
                        .iter()
                        .find(|target| target.matches(scope))
                        .ok_or_else(denied)?;
                    oracle_agent::read(&profile, scope, identity, request, offset, limit).await
                }
                Driver::Influxdb => {
                    agent_catalog(async {
                        let columns = visible_columns(&profile, scope).await?;
                        crate::http_sql::Session::new(target, true)?
                            .influx_agent_read(
                                &profile.network_credentials()?,
                                scope,
                                &columns,
                                request,
                                offset,
                                limit,
                            )
                            .await
                    })
                    .await
                }
                _ => native_sql::agent_read(&profile, scope, request, offset, limit).await,
            };
        }
        if profile.file_driver == FileDriver::Duckdb {
            let identity = grant.duck_file.ok_or_else(duck_file::changed)?;
            return duck::read_agent(&profile, identity, scope, request, offset, limit).await;
        }
        read_records(&profile, scope, request, offset, limit, deadline)
    }

    fn profile(&self, grant: &Grant, connection: &str) -> Result<Profile> {
        if grant.connection != connection {
            return Err(denied());
        }
        let profile = self.store.get(connection).map_err(|_| denied())?;
        // 读取目标与授权快照相邻的两次变更不能把旧授权带到新连接。
        let matches = self.store.db()?.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_grants WHERE id=? AND client=? AND connection=?)",
            params![grant.id, self.id, connection],
            |r| r.get::<_, bool>(0),
        )?;
        if !matches {
            return Err(denied());
        }
        let adapter = profile.adapter();
        if !grant.permits_structure(adapter) {
            return Err(denied());
        }
        Ok(profile)
    }
}

// 同一份授权只打开一次文件，在一个只读快照中核对全部对象。写入工作区前释放读锁。
fn validate_sqlite_scope(profile: &Profile, objects: &[ObjectGrant]) -> Result<()> {
    let mut db = agent_database(profile, None)?;
    let tx = db.transaction()?;
    for object in objects {
        let (columns, kind) = grid::schema(&tx, &object.name).map_err(|_| denied())?;
        if object
            .fields
            .iter()
            .any(|field| !columns.iter().any(|column| &column.name == field))
        {
            return Err(denied());
        }
        if object.query && (kind != "table" || !columns.iter().any(|column| column.primary_key)) {
            return Err(invalid("当前查询权限要求 SQLite 普通表具有主键"));
        }
    }
    Ok(())
}

fn agent_database(profile: &Profile, deadline: Option<Instant>) -> Result<rusqlite::Connection> {
    if !profile.adapter().agent_structure
        || profile.network.is_some()
        || profile.file_driver != FileDriver::Sqlite
    {
        return Err(invalid("该驱动尚未启用 Agent 访问"));
    }
    let mut db = sqlite::open_database(Path::new(&profile.path), true, true)?;
    db.busy_timeout(Duration::from_millis(300))?;
    let hard_limit = Instant::now() + Duration::from_secs(2);
    let deadline = deadline.unwrap_or(hard_limit).min(hard_limit);
    db.progress_handler(500, Some(move || Instant::now() >= deadline))?;
    Ok(db)
}

impl ObjectGrant {
    fn matches(&self, object: &SchemaObject) -> bool {
        self.name == object.name && self.schema == object.schema
    }
}

async fn visible_objects(profile: &Profile) -> Result<Vec<SchemaObject>> {
    match &profile.network {
        Some(target) => {
            catalog_within(
                catalog_timeout(target.driver),
                Box::pin(target.objects(profile.network_credentials()?)),
            )
            .await
        }
        None => sqlite::objects(profile),
    }
}

fn is_time_series(profile: &Profile) -> bool {
    profile.network.as_ref().is_some_and(|target| {
        matches!(
            target.driver,
            Driver::Tdengine | Driver::Influxdb | Driver::Iotdb | Driver::Kwdb | Driver::Questdb
        )
    })
}

async fn time_series_objects(
    profile: &Profile,
    scopes: &[ObjectGrant],
) -> Result<Vec<SchemaObject>> {
    let target = profile.network.as_ref().ok_or_else(denied)?;
    let mut schemas: BTreeSet<_> = scopes
        .iter()
        .filter_map(|scope| scope.schema.as_deref())
        .collect();
    catalog_within(catalog_timeout(target.driver), async {
        if target.driver == Driver::Iotdb {
            // SHOW DEVICES also accepts path prefixes that aren't databases.
            let databases = target.schemas(profile.network_credentials()?).await?;
            schemas.retain(|schema| databases.iter().any(|database| database == schema));
        }
        let mut visible = Vec::new();
        for schema in schemas {
            let objects = target
                .schema_objects(profile.network_credentials()?, Some(schema))
                .await?;
            visible.extend(
                objects
                    .into_iter()
                    .filter(|item| scopes.iter().any(|scope| scope.matches(item))),
            );
        }
        Ok(visible)
    })
    .await
}

async fn visible_columns(profile: &Profile, object: &ObjectGrant) -> Result<Vec<ObjectColumn>> {
    if profile.redis.is_some() {
        return redis_agent_columns(profile, &object.name).await;
    }
    match &profile.network {
        Some(target) => {
            let schema = object.schema.as_deref().ok_or_else(denied)?;
            catalog_within(catalog_timeout(target.driver), async {
                if is_time_series(profile)
                    && time_series_objects(profile, std::slice::from_ref(object))
                        .await?
                        .is_empty()
                {
                    return Err(denied());
                }
                target
                    .describe(profile.network_credentials()?, schema, &object.name)
                    .await
            })
            .await
        }
        None => grid::describe_table(profile, &object.name),
    }
}

pub async fn redis_agent_columns(profile: &Profile, key: &str) -> Result<Vec<ObjectColumn>> {
    agent_catalog(async {
        let mut client = crate::redis_store::Client::from_profile(profile).await?;
        Ok(redis_agent::key_kind(&mut client, key)
            .await?
            .columns()
            .iter()
            .map(|&(name, declared_type)| ObjectColumn {
                name: name.into(),
                declared_type: declared_type.into(),
            })
            .collect())
    })
    .await
}

async fn duck_catalog<T: Send + 'static>(
    profile: &Profile,
    request: impl FnOnce(&Profile) -> Result<T> + Send + 'static,
) -> Result<T> {
    let profile = profile.clone();
    agent_catalog(async move {
        tokio::task::spawn_blocking(move || request(&profile))
            .await
            .map_err(|_| invalid("读取 DuckDB 结构失败"))?
    })
    .await
}

async fn agent_catalog<T>(request: impl Future<Output = Result<T>>) -> Result<T> {
    catalog_within(Duration::from_secs(3), request).await
}

pub async fn search_agent_columns(profile: &Profile, name: &str) -> Result<Vec<ObjectColumn>> {
    let client = SearchClient::from_profile(profile, true)?;
    if client.engine().is_messaging() {
        return agent_catalog(client.index_structure(name))
            .await
            .map(|(_, columns)| columns);
    }
    agent_catalog(search_structure(&client, name))
        .await?
        .map(|(_, columns)| columns)
        .ok_or_else(denied)
}

pub(crate) fn single_record(
    request: &RecordsRequest,
    project: impl Fn(&str) -> Result<crate::Cell>,
) -> Result<RecordsPage> {
    let row = request
        .fields
        .iter()
        .map(|field| project(field))
        .collect::<Result<Vec<_>>>()?;
    if serde_json::to_vec(&row)?.len() > PAGE_BYTES {
        return Err(invalid("单条记录超过 Agent 响应大小限制，请缩小字段范围"));
    }
    Ok(RecordsPage {
        fields: request.fields.clone(),
        rows: vec![row],
        has_more: false,
        source_revision: None,
    })
}

pub(crate) fn byte_cell(bytes: Vec<u8>) -> crate::Cell {
    match crate::redis_store::Bytes::encode(bytes) {
        crate::redis_store::Bytes::Utf8(text) => crate::Cell::Text(text),
        crate::redis_store::Bytes::Hex(hex) => crate::Cell::Blob(format!("0x{hex}")),
    }
}

pub(crate) fn exact_read(scope: &ObjectGrant, request: &RecordsRequest) -> Result<()> {
    if request
        .fields
        .iter()
        .any(|field| !scope.fields.contains(field))
    {
        return Err(denied());
    }
    if !request.equals.is_empty() || !request.sort.is_empty() {
        return Err(invalid("精确对象读取只接受字段投影，请省略筛选和排序"));
    }
    Ok(())
}

async fn search_structure(
    client: &SearchClient,
    name: &str,
) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
    match client.engine() {
        SearchEngine::Elasticsearch | SearchEngine::Opensearch => {
            client.elastic_agent_structure(name).await
        }
        SearchEngine::Qdrant => client.qdrant_agent_structure(name).await,
        SearchEngine::Chroma => client.chroma_agent_structure(name).await,
        SearchEngine::Milvus => client.milvus_agent_structure(name).await,
        SearchEngine::Typesense => client.typesense_agent_structure(name).await,
        SearchEngine::Weaviate => client.weaviate_agent_structure(name).await,
        SearchEngine::Etcd => client.etcd_agent_structure(name).await,
        SearchEngine::Zookeeper => client.zk_agent_structure(name).await,
        SearchEngine::Mongodb => client.mongo_agent_structure(name).await,
        SearchEngine::Nacos => {
            if !client
                .catalog()
                .await?
                .iter()
                .any(|index| index.uid == name)
            {
                return Ok(None);
            }
            client.index_structure(name).await.map(Some)
        }
        SearchEngine::Xxljob => client.xxl_agent_structure(name).await.map(Some),
        SearchEngine::Meilisearch => client
            .meili_agent_structure(name)
            .await
            .map_err(|_| denied()),
        _ => Err(denied()),
    }
}

async fn granted_search_structure(
    client: &SearchClient,
    grant: &Grant,
    scope: &ObjectGrant,
) -> Result<Option<(Index, Vec<ObjectColumn>)>> {
    let target = grant
        .search_targets
        .iter()
        .find(|target| target.index == scope.name);
    if !grant.by_name && target.is_none() {
        return Ok(None);
    }
    let current = search_structure(client, &scope.name).await?;
    Ok(current
        .filter(|(index, _)| grant.by_name || target.is_some_and(|target| target.matches(index))))
}

async fn message_catalog(client: &SearchClient) -> Result<Vec<crate::meilisearch::Index>> {
    if client.engine() == crate::meilisearch::SearchEngine::Pulsar && client.database.is_empty() {
        return Err(invalid("Pulsar 结构授权需要配置只读的管理目录地址"));
    }
    catalog_within(Duration::from_secs(12), client.catalog()).await
}

fn catalog_timeout(driver: Driver) -> Duration {
    if driver == Driver::Hive {
        // Opening a worker and a HiveServer2 session precedes metadata statements.
        Duration::from_secs(22)
    } else {
        Duration::from_secs(3)
    }
}

async fn catalog_within<T>(
    timeout: Duration,
    request: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::time::timeout(timeout, request)
        .await
        .map_err(|_| invalid("读取数据库结构超时"))?
}

fn scope<'a>(grant: &'a Grant, schema: Option<&str>, object: &str) -> Result<&'a ObjectGrant> {
    grant
        .objects
        .iter()
        .find(|item| item.name == object && item.schema.as_deref() == schema)
        .ok_or_else(denied)
}

fn check_page(request: &RecordsRequest, offset: u32, page_limit: u32) -> Result<u32> {
    let limit = request.limit.unwrap_or(50.min(page_limit));
    if !(1..=page_limit.min(max_page_limit())).contains(&limit)
        || offset > 100_000
        || request.fields.is_empty()
        || request.fields.len() > 100
        || request.equals.len() > 20
        || request.sort.len() > 10
    {
        return Err(invalid("请求超过字段、过滤、排序或分页限制"));
    }
    Ok(limit)
}

fn read_records(
    profile: &Profile,
    scope: &ObjectGrant,
    request: &RecordsRequest,
    offset: u32,
    limit: u32,
    deadline: Instant,
) -> Result<RecordsPage> {
    let mut db = agent_database(profile, Some(deadline))?;
    let snapshot = db.transaction()?;
    let (columns, kind) = grid::schema(&snapshot, &request.object).map_err(|_| denied())?;
    let keys = columns
        .iter()
        .filter(|column| column.primary_key)
        .collect::<Vec<_>>();
    if kind != "table" || keys.is_empty() {
        return Err(denied());
    }
    let column = |name: &str| -> Result<String> {
        if !scope.fields.iter().any(|field| field == name)
            || !columns.iter().any(|field| field.name == name)
        {
            return Err(denied());
        }
        Ok(grid::identifier(name))
    };
    let fields = request
        .fields
        .iter()
        .map(|name| column(name))
        .collect::<Result<Vec<_>>>()?;
    let mut parameters = Vec::new();
    let mut predicates = Vec::new();
    for filter in &request.equals {
        predicates.push(format!("{} IS ?", column(&filter.field)?));
        parameters.push(match &filter.value {
            FilterValue::Null => Value::Null,
            FilterValue::Integer(text) => {
                Value::Integer(text.parse().map_err(|_| invalid("整数筛选值无效"))?)
            }
            FilterValue::Real(value) => Value::Real(*value),
            FilterValue::Text(text) if text.len() <= 4096 => Value::Text(text.clone()),
            FilterValue::Text(_) => return Err(invalid("筛选字符串超过大小限制")),
        });
    }
    let mut order = request
        .sort
        .iter()
        .map(|sort| {
            Ok(format!(
                "{} {}",
                column(&sort.field)?,
                if sort.descending { "DESC" } else { "ASC" }
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    order.extend(keys.iter().map(|key| grid::identifier(&key.name)));
    let where_clause = if predicates.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", predicates.join(" AND "))
    };
    parameters.extend([
        Value::Integer(i64::from(limit) + 1),
        Value::Integer(i64::from(offset)),
    ]);
    let sql = format!(
        "SELECT {} FROM main.{}{where_clause} ORDER BY {} LIMIT ? OFFSET ?",
        fields.join(", "),
        grid::identifier(&request.object),
        order.join(", ")
    );
    let mut statement = snapshot.prepare(&sql)?;
    let mut cursor = statement.query(params_from_iter(parameters))?;
    let mut rows = Vec::new();
    let mut budget = PAGE_BYTES;
    let mut has_more = false;
    while let Some(row) = cursor.next()? {
        if rows.len() == limit as usize {
            has_more = true;
            break;
        }
        match sqlite::collect_row(row, fields.len(), &mut budget)? {
            Some(row) => rows.push(row),
            None if rows.is_empty() => return Err(invalid("单行超过返回大小限制，请减少投影字段")),
            None => {
                has_more = true;
                break;
            }
        }
    }
    Ok(RecordsPage {
        fields: request.fields.clone(),
        rows,
        has_more,
        source_revision: None,
    })
}

pub(crate) fn denied() -> Error {
    invalid("此请求超出 Agent 授权范围或授权已撤销")
}
pub(crate) fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audit_filters_before_pagination_and_respects_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("ws.db")).unwrap();
        let db = store.db().unwrap();
        db.execute_batch("INSERT INTO agent_audit(created_at, grant_id, operation, succeeded)
            VALUES(datetime(99,'unixepoch'),'a','read_records',0), (datetime(100,'unixepoch'),'a','read_records',0);
            INSERT INTO agent_changes(created_at,client,operation) VALUES(datetime(100,'unixepoch'),'a','授予范围'),(datetime(101,'unixepoch'),'a','撤销范围');
            WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<210)
            INSERT INTO agent_audit(created_at, grant_id, operation, succeeded) SELECT datetime(101,'unixepoch'),'a','read_records',0 FROM n;").unwrap();
        let filter = |changes, end| AuditFilter {
            changes,
            client: Some("a".into()),
            start: Some(100),
            end: Some(end),
            ..Default::default()
        };
        for changes in [false, true] {
            let page = store
                .filtered_agent_audit(None, filter(changes, 101))
                .unwrap();
            assert_eq!(page.entries.len(), 1);
            assert_eq!(page.entries[0].created_at, 100);
            assert!(!page.has_more);
            assert!(
                store
                    .filtered_agent_audit(None, filter(changes, 100))
                    .is_err()
            );
        }
        let page = store
            .filtered_agent_audit(None, filter(false, 102))
            .unwrap();
        assert!(page.has_more);
        let tail = store
            .filtered_agent_audit(Some(page.entries.last().unwrap().id), filter(false, 102))
            .unwrap();
        assert_eq!(tail.entries.len(), 11);
        assert!(!tail.has_more);
    }

    #[tokio::test]
    async fn rejects_late_reads_including_blocking_completion() {
        let duration = Duration::from_millis(5);
        assert!(
            timed_read(duration, std::future::pending::<Result<()>>())
                .await
                .is_err()
        );
        assert!(
            timed_read(duration, async {
                std::thread::sleep(Duration::from_millis(10));
                Ok(())
            })
            .await
            .is_err()
        );
    }
}
