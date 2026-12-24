use std::{
    collections::BTreeSet,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, params_from_iter, types::Value,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::{FilterValue, Grant, ObjectGrant, Session, denied, invalid, policy};
use crate::{Profile, Result, Store, duck_file::CheckedFile, grid, sqlite};

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum WritePolicy {
    #[default]
    Disabled,
    Confirm,
    Allow,
}

#[derive(
    Clone, Copy, Debug, Deserialize, Serialize, JsonSchema, PartialEq, Eq, PartialOrd, Ord,
)]
#[serde(rename_all = "camelCase")]
pub enum WriteAction {
    Insert,
    Update,
    Delete,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteGrant {
    pub object: String,
    pub actions: Vec<WriteAction>,
    pub fields: Vec<String>,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteField {
    pub field: String,
    pub value: FilterValue,
}

#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriteRequest {
    /// UUID。同一编号只代表完全相同的一次请求。
    pub request_id: String,
    pub connection: String,
    pub object: String,
    pub action: WriteAction,
    #[serde(default)]
    pub values: Vec<WriteField>,
    /// 更新和删除使用完整非空主键。
    #[serde(default)]
    pub key: Vec<WriteField>,
    /// 更新提供每个修改字段的原值，删除提供全部已授权字段的原值。
    #[serde(default)]
    pub expected: Vec<WriteField>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteReceipt {
    pub request_id: String,
    pub state: String,
    pub affected: Option<u64>,
    pub message: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingWrite {
    pub request: WriteRequest,
    pub key_name: String,
    pub connection_name: String,
    pub target: String,
    pub target_label: String,
    pub generation: i64,
    pub policy_revision: i64,
    pub expires_at: i64,
    pub session_available: bool,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum WriteDecision {
    Deny,
    Once,
    Timed { seconds: u32 },
    Session,
    Default,
}

fn json_hash(value: &impl Serialize) -> Result<String> {
    let digest = Sha256::digest(serde_json::to_vec(value)?);
    Ok(digest.iter().map(|byte| format!("{byte:02x}")).collect())
}
fn identifier(value: &str) -> String {
    format!("\"{}\"", value.replace('"', "\"\""))
}

fn validate_database(db: &Connection, table: &str) -> Result<()> {
    let ordinary: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=? AND type='table')", [table], |r| r.get(0))?;
    let triggers: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='trigger')",
        [],
        |r| r.get(0),
    )?;
    let foreign_keys: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema s, pragma_foreign_key_list(s.name) f WHERE s.type='table')", [], |r| r.get(0))?;
    let uses_autoincrement: bool = db.query_row(
        "SELECT upper(COALESCE(sql,'')) LIKE '%AUTOINCREMENT%' FROM sqlite_schema WHERE type='table' AND name=?",
        [table], |r| r.get(0),
    ).optional()?.unwrap_or(false);
    if !ordinary || table.starts_with("sqlite_") || triggers || foreign_keys || uses_autoincrement {
        return Err(invalid(
            "Agent 写入支持无触发器、无外键及 AUTOINCREMENT 的普通 SQLite 表",
        ));
    }
    Ok(())
}

pub(super) fn validate_pairing(
    profile: &Profile,
    objects: &[ObjectGrant],
    grants: &[WriteGrant],
) -> Result<()> {
    if grants.is_empty() {
        return Ok(());
    }
    if profile.adapter().id != crate::AdapterId::Sqlite || profile.read_only {
        return Err(invalid("此连接尚未通过 Agent 写入验证，或连接已设为只读"));
    }
    let db = sqlite::open_database(Path::new(&profile.path), true, true)?;
    let mut seen = BTreeSet::new();
    for grant in grants {
        if !seen.insert(&grant.object)
            || grant.actions.is_empty()
            || grant.actions.len() > 3
            || (grant
                .actions
                .iter()
                .any(|action| matches!(action, WriteAction::Insert | WriteAction::Update))
                && grant.fields.is_empty())
            || (!grant
                .actions
                .iter()
                .any(|action| matches!(action, WriteAction::Insert | WriteAction::Update))
                && !grant.fields.is_empty())
            || grant.actions.iter().collect::<BTreeSet<_>>().len() != grant.actions.len()
            || grant.fields.iter().collect::<BTreeSet<_>>().len() != grant.fields.len()
        {
            return Err(denied());
        }
        let object = objects
            .iter()
            .find(|o| o.schema.is_none() && o.name == grant.object && o.query)
            .ok_or_else(denied)?;
        if !grant
            .fields
            .iter()
            .all(|field| object.fields.contains(field))
        {
            return Err(denied());
        }
        validate_database(&db, &grant.object)?;
        let (columns, kind) = grid::schema(&db, &grant.object)?;
        if kind != "table"
            || columns.iter().any(|column| !column.writable)
            || !columns.iter().any(|c| c.primary_key)
            || !columns
                .iter()
                .filter(|c| c.primary_key)
                .all(|c| object.fields.contains(&c.name))
        {
            return Err(invalid("Agent 写入要求无生成列的普通表，且已授权完整主键"));
        }
        if grant.actions.contains(&WriteAction::Update)
            && !columns
                .iter()
                .any(|column| !column.primary_key && grant.fields.contains(&column.name))
        {
            return Err(invalid("更新需要至少一个非主键的可写字段"));
        }
    }
    Ok(())
}

struct Context {
    permit: String,
    desktop_session: String,
    generation: i64,
    policy_revision: i64,
    target: String,
    scope_hash: String,
    mode: WritePolicy,
    allowed_fields: Vec<String>,
    write_fields: Vec<String>,
}

fn validate_fields(fields: &[WriteField], allowed: &[String]) -> Result<()> {
    let mut seen = BTreeSet::new();
    for field in fields {
        if !allowed.contains(&field.field) || !seen.insert(&field.field) {
            return Err(denied());
        }
        bound(&field.value)?;
    }
    Ok(())
}

fn bound(value: &FilterValue) -> Result<Value> {
    Ok(match value {
        FilterValue::Null => Value::Null,
        FilterValue::Integer(value) => {
            Value::Integer(value.parse().map_err(|_| invalid("整数超出范围"))?)
        }
        FilterValue::Real(value) if value.is_finite() => Value::Real(*value),
        FilterValue::Text(value) => Value::Text(value.clone()),
        _ => return Err(invalid("数值无效")),
    })
}

fn names(fields: &[WriteField]) -> BTreeSet<&str> {
    fields.iter().map(|f| f.field.as_str()).collect()
}

fn validate_request(db: &Connection, request: &WriteRequest, grant: &Grant) -> Result<Vec<String>> {
    let object = grant
        .objects
        .iter()
        .find(|o| o.schema.is_none() && o.name == request.object && o.query)
        .ok_or_else(denied)?;
    let write = grant
        .write_grants
        .iter()
        .find(|w| w.object == request.object && w.actions.contains(&request.action))
        .ok_or_else(denied)?;
    validate_fields(&request.values, &write.fields)?;
    validate_fields(&request.key, &object.fields)?;
    validate_fields(&request.expected, &object.fields)?;
    validate_database(db, &request.object)?;
    let (columns, kind) = grid::schema(db, &request.object).map_err(|_| denied())?;
    if kind != "table" || columns.iter().any(|c| !c.writable) {
        return Err(denied());
    }
    let keys = columns
        .iter()
        .filter(|c| c.primary_key)
        .map(|c| c.name.as_str())
        .collect::<BTreeSet<_>>();
    if keys.is_empty()
        || !keys
            .iter()
            .all(|name| object.fields.iter().any(|f| f == name))
    {
        return Err(denied());
    }
    if request
        .values
        .iter()
        .chain(&request.key)
        .chain(&request.expected)
        .any(|f| !columns.iter().any(|c| c.name == f.field))
    {
        return Err(denied());
    }
    match request.action {
        WriteAction::Insert => {
            if request.values.is_empty()
                || !request.key.is_empty()
                || !request.expected.is_empty()
                || !request
                    .values
                    .iter()
                    .all(|field| write.fields.contains(&field.field))
            {
                return Err(invalid("新增只接受字段值"));
            }
        }
        WriteAction::Update | WriteAction::Delete => {
            if names(&request.key) != keys
                || request
                    .key
                    .iter()
                    .any(|f| matches!(f.value, FilterValue::Null))
            {
                return Err(invalid("更新和删除须提供完整非空主键"));
            }
            let expected = names(&request.expected);
            if request.action == WriteAction::Update
                && (request.values.is_empty()
                    || request.values.iter().any(|f| {
                        keys.contains(f.field.as_str())
                            || !expected.contains(f.field.as_str())
                            || !write.fields.contains(&f.field)
                    }))
            {
                return Err(invalid("更新不能修改主键，且须提供每个修改字段的原值"));
            }
            if request.action == WriteAction::Delete
                && (!request.values.is_empty()
                    || expected != object.fields.iter().map(String::as_str).collect()
                    || expected
                        .iter()
                        .any(|field| !object.fields.iter().any(|name| name == field)))
            {
                return Err(invalid("删除须提供全部已授权字段的原值，且不接受新值"));
            }
        }
    }
    Ok(object.fields.clone())
}

impl Session {
    fn write_context(
        &self,
        request: &WriteRequest,
        db: &Connection,
        file: &CheckedFile,
        workspace: &Connection,
    ) -> Result<Context> {
        let authorized =
            Store::authorized_in_db(workspace, &self.id, &self.token, Some(&request.connection))?;
        let grant = authorized
            .grants
            .iter()
            .find(|g| g.connection == request.connection)
            .ok_or_else(denied)?;
        let profile = crate::store::get_profile(workspace, &request.connection)?;
        if profile.read_only
            || profile.adapter().id != crate::AdapterId::Sqlite
            || grant.sqlite_write_file != Some(file.identity)
        {
            return Err(denied());
        }
        file.verify_identity(Path::new(&profile.path))?;
        let allowed_fields = validate_request(db, request, grant)?;
        let snapshot = policy::policy(workspace)?;
        let effective = Store::effective_scope_policy(
            workspace,
            &self.id,
            &request.connection,
            &snapshot.settings,
        )?;
        if effective.write == WritePolicy::Disabled
            || effective.level(&request.connection) < policy::Access::Query
        {
            return Err(denied());
        }
        let schema: Vec<(String, String, i64, Option<String>)> = db
            .prepare("SELECT type,name,rootpage,sql FROM sqlite_schema ORDER BY type,name")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let target = json_hash(&(profile.revision(), file.identity, schema))?;
        // 租约只对同一目标、对象、动作及对应字段授权有效。具体主键和载荷仍由
        // request_hash 绑定，不能在已确认的请求编号下替换。
        let scope_hash = json_hash(&(
            &target,
            &request.object,
            request.action,
            names(&request.values),
            names(&request.key),
            names(&request.expected),
            &grant.write_grants,
            &grant.permit,
        ))?;
        let write_fields = grant
            .write_grants
            .iter()
            .find(|w| w.object == request.object && w.actions.contains(&request.action))
            .ok_or_else(denied)?
            .fields
            .clone();
        Ok(Context {
            permit: grant.permit.clone(),
            desktop_session: grant.desktop_session.clone(),
            generation: authorized.generation,
            policy_revision: snapshot.revision,
            target,
            scope_hash,
            mode: effective.write,
            allowed_fields,
            write_fields,
        })
    }

    pub fn write_records(&self, request: &WriteRequest) -> Result<WriteReceipt> {
        if Uuid::parse_str(&request.request_id).is_err()
            || serde_json::to_vec(request)?.len() > 64 * 1024
        {
            return Err(invalid("写入请求须包含 UUID，且内容不能超过 64 KiB"));
        }
        Store::authenticate_agent_key(&self.store.db()?, &self.id, &self.token)?;
        let mut content = request.clone();
        content.request_id.clear();
        let request_hash = json_hash(&content)?;
        let session = self.write_session.as_deref().unwrap_or("http");
        // 清理超时及异常退出的 executing 状态后再读取回执。
        let mut preflight_db = self.store.db()?;
        let preflight = preflight_db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Store::expire_write_requests(&preflight)?;
        let generation = Store::authenticate_agent_key(&preflight, &self.id, &self.token)?;
        let saved = SavedRequest::load(&preflight, &request.request_id)?;
        preflight.commit()?;
        // 终态先返回回执，不因记录已删除、目标已变化而再次执行。
        if let Some(saved) = saved {
            saved.matches(&self.id, session, &request_hash)?;
            if saved.generation != generation {
                return Err(denied());
            }
            if !matches!(saved.state.as_str(), "pending" | "approved") {
                return Ok(receipt(request, &saved.state, saved.affected));
            }
        }
        // 查询终态回执仅校验 Key。任何目标数据库访问路径仍须完整核对连接授权。
        let mut local = self.store.db()?;
        let auth = local.transaction()?;
        if !Store::authorized_in_db(&auth, &self.id, &self.token, Some(&request.connection))?
            .grants
            .iter()
            .any(|g| g.connection == request.connection && !g.write_grants.is_empty())
        {
            return Err(denied());
        }
        let profile = crate::store::get_profile(&auth, &request.connection)?;
        auth.commit()?;
        if profile.read_only || profile.adapter().id != crate::AdapterId::Sqlite {
            return Err(denied());
        }
        let file = CheckedFile::open(Path::new(&profile.path))?;
        let mut database = sqlite::open_database(Path::new(&profile.path), false, true)?;
        database.busy_timeout(Duration::from_millis(300))?;
        let mut workspace = self.store.db()?;
        let tx = workspace.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Store::expire_write_requests(&tx)?;
        let context = self.write_context(request, &database, &file, &tx)?;
        if context.generation != generation {
            return Err(denied());
        }
        // 两个编号可能在第一个提交前都曾处于待审批状态，执行已有审批也必须复查。
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM agent_write_requests WHERE client=? AND connection=? AND request_hash=? AND id<>? AND state IN ('unknown','executing'))",params![self.id,request.connection,request_hash,request.request_id],|r|r.get::<_,bool>(0))? {
            return Err(invalid("相同写入尚无确定结果，请核对原请求，禁止重试"));
        }
        let mut state = "pending".to_owned();
        if let Some(saved) = SavedRequest::load(&tx, &request.request_id)? {
            saved.matches(&self.id, session, &request_hash)?;
            if saved.generation != generation {
                return Err(denied());
            }
            state = saved.state;
            if matches!(state.as_str(), "pending" | "approved")
                && (saved.generation != context.generation
                    || saved.policy_revision != context.policy_revision
                    || saved.permit != context.permit
                    || saved.target != context.target)
            {
                state = "invalidated".into();
                tx.execute(
                    "UPDATE agent_write_requests SET state=?,payload=NULL WHERE id=?",
                    params![state, request.request_id],
                )?;
            }
            if !matches!(state.as_str(), "pending" | "approved") {
                tx.commit()?;
                return Ok(receipt(request, &state, saved.affected));
            }
        } else {
            let count: i64 = tx.query_row("SELECT count(*) FROM agent_write_requests WHERE state IN ('pending','approved') AND client=?", [&self.id], |r| r.get(0))?;
            if count >= 20 {
                return Err(invalid("待确认写入已达 20 条，请先处理或取消"));
            }
            let lease:Option<String>=tx.query_row("SELECT id FROM agent_write_leases WHERE client=? AND connection=? AND scope_hash=? AND generation=? AND policy_revision=? AND expires_at>unixepoch() AND session=? ORDER BY expires_at DESC LIMIT 1", params![self.id, request.connection, context.scope_hash, context.generation, context.policy_revision, session], |r| r.get(0)).optional()?;
            if context.mode == WritePolicy::Allow || lease.is_some() {
                state = "approved".into();
            }
            tx.execute("INSERT INTO agent_write_requests(id,client,connection,session,request_hash,target,generation,policy_revision,scope_hash,payload,state,permit,lease_id,expires_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,unixepoch()+300)", params![request.request_id,self.id,request.connection,session,request_hash,context.target,context.generation,context.policy_revision,context.scope_hash,serde_json::to_string(request)?,state,context.permit,lease])?;
        }
        if state != "approved" {
            tx.commit()?;
            return Ok(receipt(request, &state, None));
        }
        let started = tx.execute("UPDATE agent_write_requests SET state='executing',execution_started_at=unixepoch(),payload=NULL WHERE id=? AND state='approved' AND expires_at>unixepoch()", [&request.request_id])?;
        if started != 1 {
            let (state, affected): (String, Option<i64>) = tx.query_row(
                "SELECT state,affected FROM agent_write_requests WHERE id=? AND client=?",
                params![request.request_id, self.id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            tx.commit()?;
            return Ok(receipt(
                request,
                &state,
                affected.and_then(|count| u64::try_from(count).ok()),
            ));
        }
        tx.commit()?;
        let result = self.execute_sqlite_write(request, &mut database, &file, &context);
        let (state, affected) = match result {
            Ok(count) => ("succeeded", Some(count)),
            Err(crate::Error::GridCommitUnknown) => ("unknown", None),
            Err(_) => ("failed", None),
        };
        // 数据库提交和工作区回执不是跨库原子事务。保存失败只返回未知，永不重放。
        let stored_affected = affected
            .map(i64::try_from)
            .transpose()
            .map_err(|_| invalid("写入行数超出范围"))?;
        let persisted = self.store.db().and_then(|db| Ok(db.execute("UPDATE agent_write_requests SET state=?,affected=? WHERE id=? AND state='executing'", params![state,stored_affected,request.request_id])?));
        if !matches!(persisted, Ok(1)) {
            return Ok(receipt(request, "unknown", None));
        }
        let _ = self.store.record_agent_call(
            &self.id,
            &request.connection,
            "write_records",
            state == "succeeded",
            0,
            affected.map(|n| n as i64),
        );
        let current = self
            .store
            .authorized(&self.id, &self.token, Some(&request.connection))?;
        let current_revision = policy::policy(&self.store.db()?)?.revision;
        if current.generation != context.generation
            || current_revision != context.policy_revision
            || !current.grants.iter().any(|g| g.permit == context.permit)
        {
            return Err(invalid("授权已变化，请在桌面核对原请求结果，禁止重试写入"));
        }
        Ok(receipt(request, state, affected))
    }

    fn execute_sqlite_write(
        &self,
        request: &WriteRequest,
        database: &mut Connection,
        file: &CheckedFile,
        context: &Context,
    ) -> Result<u64> {
        let authorization_enabled = database_write_authorizer(
            database,
            request.object.clone(),
            context.write_fields.clone(),
            context.allowed_fields.clone(),
            request.action,
        )?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 持有工作区写锁直至数据库提交，撤权与目标修改不能穿过本次复核。
        let mut workspace = self.store.db()?;
        let guard = workspace.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let checked = self.write_context(request, &transaction, file, &guard)?;
        let active: bool = guard.query_row("SELECT EXISTS(SELECT 1 FROM agent_write_requests WHERE id=? AND state='executing' AND expires_at>unixepoch())", [&request.request_id], |r| r.get(0))?;
        if !active
            || checked.permit != context.permit
            || checked.target != context.target
            || checked.generation != context.generation
            || checked.policy_revision != context.policy_revision
            || checked.scope_hash != context.scope_hash
        {
            return Err(denied());
        }
        let (sql, values) = statement(request)?;
        authorization_enabled.store(true, Ordering::SeqCst);
        let execution = transaction.execute(&sql, params_from_iter(values));
        authorization_enabled.store(false, Ordering::SeqCst);
        let affected = execution?;
        if affected != 1 {
            return Err(invalid("原记录已变化或主键无法唯一定位，本次未写入"));
        }
        let profile = crate::store::get_profile(&guard, &request.connection)?;
        file.verify_identity(Path::new(&profile.path))?;
        // 工作区写锁不能冻结自然到期的许可，也不能阻止窗口断开。最后一次检查失败会回滚业务事务。
        let final_check = self.write_context(request, &transaction, file, &guard)?;
        if final_check.permit != context.permit
            || final_check.target != context.target
            || final_check.scope_hash != context.scope_hash
            || (!context.desktop_session.is_empty()
                && !super::desktop::valid_session(
                    &guard,
                    &request.connection,
                    &context.desktop_session,
                )?)
        {
            return Err(denied());
        }
        let current: bool = guard.query_row(
            "SELECT EXISTS(
            SELECT 1 FROM agent_write_requests r
            JOIN agent_clients c ON c.id=r.client AND c.generation=r.generation AND NOT c.paused
            JOIN agent_credentials k ON k.client=c.id
            JOIN agent_grants g ON g.client=c.id AND g.connection=r.connection
            WHERE r.id=? AND r.permit=? AND r.state='executing' AND r.expires_at>unixepoch()
              AND (k.expires_at IS NULL OR k.expires_at>unixepoch())
              AND coalesce(json_extract(g.scope,'$.expires_at')>unixepoch(),1)
              AND (r.lease_id IS NULL OR EXISTS(SELECT 1 FROM agent_write_leases l
                 WHERE l.id=r.lease_id AND l.expires_at>unixepoch() AND l.session=r.session
                   AND l.scope_hash=r.scope_hash AND l.client=r.client AND l.connection=r.connection
                   AND l.generation=r.generation AND l.policy_revision=r.policy_revision)))",
            params![request.request_id, context.permit],
            |r| r.get(0),
        )?;
        if !current {
            return Err(denied());
        }
        transaction
            .commit()
            .map_err(|_| crate::Error::GridCommitUnknown)?;
        file.verify_identity(Path::new(&profile.path))
            .map_err(|_| crate::Error::GridCommitUnknown)?;
        // guard 未修改工作区。释放锁失败不能把已提交写入误报为回滚。
        drop(guard);
        Ok(affected as u64)
    }

    pub fn write_request_status(&self, id: &str, cancel: bool) -> Result<WriteReceipt> {
        Store::authenticate_agent_key(&self.store.db()?, &self.id, &self.token)?;
        let mut db = self.store.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Store::expire_write_requests(&tx)?;
        let generation = Store::authenticate_agent_key(&tx, &self.id, &self.token)?;
        let saved = SavedRequest::load(&tx, id)?;
        if !saved.is_some_and(|saved| {
            saved.client == self.id
                && saved.generation == generation
                && saved.session == self.write_session.as_deref().unwrap_or("http")
        }) {
            // 归属不符只拒绝读取/取消；已经到期的请求仍应清除载荷。
            tx.commit()?;
            return Err(denied());
        }
        if cancel {
            tx.execute("UPDATE agent_write_requests SET state='canceled',payload=NULL WHERE id=? AND client=? AND state IN ('pending','approved')", params![id,self.id])?;
        }
        let (state, affected): (String, Option<i64>) = tx
            .query_row(
                "SELECT state,affected FROM agent_write_requests WHERE id=? AND client=?",
                params![id, self.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(|_| denied())?;
        tx.commit()?;
        Ok(WriteReceipt {
            request_id: id.to_owned(),
            message: state_message(&state),
            state,
            affected: affected
                .map(u64::try_from)
                .transpose()
                .map_err(|_| invalid("回执行数无效"))?,
        })
    }
}

struct SavedRequest {
    permit: String,
    client: String,
    session: String,
    hash: String,
    target: String,
    generation: i64,
    policy_revision: i64,
    state: String,
    affected: Option<u64>,
}
impl SavedRequest {
    fn load(db: &Connection, id: &str) -> Result<Option<Self>> {
        Ok(db.query_row("SELECT client,session,request_hash,target,generation,policy_revision,state,affected,permit FROM agent_write_requests WHERE id=?", [id], |r| {
            let affected: Option<i64> = r.get(7)?;
            Ok(Self { permit:r.get(8)?,client:r.get(0)?,session:r.get(1)?,hash:r.get(2)?,target:r.get(3)?,generation:r.get(4)?,policy_revision:r.get(5)?,state:r.get(6)?,affected:affected.and_then(|n| u64::try_from(n).ok()) })
        }).optional()?)
    }
    fn matches(&self, client: &str, session: &str, hash: &str) -> Result<()> {
        if self.client != client || self.session != session || self.hash != hash {
            return Err(invalid("请求编号已使用，不能更换内容或会话后复用"));
        }
        Ok(())
    }
}

fn statement(request: &WriteRequest) -> Result<(String, Vec<Value>)> {
    let mut values = Vec::new();
    let table = identifier(&request.object);
    let sql = match request.action {
        WriteAction::Insert => {
            let fields = request
                .values
                .iter()
                .map(|f| identifier(&f.field))
                .collect::<Vec<_>>()
                .join(",");
            for field in &request.values {
                values.push(bound(&field.value)?);
            }
            format!(
                "INSERT INTO {table} ({fields}) VALUES ({})",
                vec!["?"; values.len()].join(",")
            )
        }
        WriteAction::Update | WriteAction::Delete => {
            let mut assignments = Vec::new();
            for field in &request.values {
                assignments.push(format!("{}=?", identifier(&field.field)));
                values.push(bound(&field.value)?);
            }
            let mut predicates = Vec::new();
            for field in request.key.iter().chain(&request.expected) {
                let name = identifier(&field.field);
                predicates.push(format!(
                    "{name} COLLATE BINARY IS ? AND typeof({name})=typeof(?)"
                ));
                let value = bound(&field.value)?;
                values.push(value.clone());
                values.push(value);
            }
            let conditions = predicates.join(" AND ");
            if request.action == WriteAction::Update {
                format!(
                    "UPDATE {table} SET {} WHERE {conditions}",
                    assignments.join(",")
                )
            } else {
                format!("DELETE FROM {table} WHERE {conditions}")
            }
        }
    };
    Ok((sql, values))
}

fn database_write_authorizer(
    db: &mut Connection,
    table: String,
    write_fields: Vec<String>,
    readable_fields: Vec<String>,
    action: WriteAction,
) -> Result<Arc<AtomicBool>> {
    let enabled = Arc::new(AtomicBool::new(false));
    let hook_enabled = Arc::clone(&enabled);
    db.authorizer(Some(move |context: rusqlite::hooks::AuthContext<'_>| {
        use rusqlite::hooks::{AuthAction, Authorization};
        if !hook_enabled.load(Ordering::SeqCst) {
            return Authorization::Allow;
        }
        let allowed = context.accessor.is_none()
            && match context.action {
                AuthAction::Insert { table_name } => {
                    action == WriteAction::Insert && table_name == table
                }
                AuthAction::Update {
                    table_name,
                    column_name,
                } => {
                    action == WriteAction::Update
                        && table_name == table
                        && write_fields.iter().any(|f| f == column_name)
                }
                AuthAction::Delete { table_name } => {
                    action == WriteAction::Delete && table_name == table
                }
                AuthAction::Read {
                    table_name,
                    column_name,
                } => table_name == table && readable_fields.iter().any(|f| f == column_name),
                AuthAction::Function { function_name } => {
                    function_name.eq_ignore_ascii_case("typeof")
                }
                AuthAction::Transaction { .. } | AuthAction::Select => true,
                _ => false,
            };
        if allowed {
            Authorization::Allow
        } else {
            Authorization::Deny
        }
    }))?;
    Ok(enabled)
}

fn receipt(request: &WriteRequest, state: &str, affected: Option<u64>) -> WriteReceipt {
    WriteReceipt {
        request_id: request.request_id.clone(),
        state: state.to_owned(),
        affected,
        message: state_message(state),
    }
}
fn state_message(state: &str) -> &'static str {
    match state {
        "pending" => "请在 DBSpoke 确认，获准后使用相同编号及内容再次调用 write_records",
        "approved" => "已授权，请使用相同编号及内容调用 write_records 执行",
        "succeeded" => "写入已完成，重复请求只返回此回执",
        "executing" | "unknown" => "执行状态需要核对，禁止换编号或自动重试，请在桌面核对原目标",
        "denied" => "用户已拒绝，未执行",
        "canceled" => "已取消，未执行",
        "expired" | "invalidated" => "确认已过期或目标、授权已变化，未执行",
        _ => "本次未完成，事务已撤销，请核对原值、权限和约束",
    }
}

impl Store {
    fn expire_write_requests(db: &Connection) -> Result<()> {
        db.pragma_update(None, "secure_delete", true)?;
        db.execute("UPDATE agent_write_requests SET state='expired',payload=NULL WHERE state IN ('pending','approved') AND expires_at<=unixepoch()", [])?;
        // 异常退出时将陈旧执行中请求标为未知，防止重放。
        db.execute("UPDATE agent_write_requests SET state='unknown',payload=NULL WHERE state='executing' AND execution_started_at<=unixepoch()-300", [])?;
        for (id, valid) in Self::queued_permissions(db, false)? {
            if !valid {
                db.execute("UPDATE agent_write_requests SET state='invalidated',payload=NULL WHERE id=? AND state IN ('pending','approved')", [id])?;
            }
        }
        db.execute(
            "DELETE FROM agent_write_leases WHERE expires_at<=unixepoch()",
            [],
        )?;
        Ok(())
    }

    // 按 Key 复用一次本地判定，不读请求正文，也不探测业务库。断开后另一窗口
    // 可以继续接新请求，但不能接管旧审批；permit 包含原会话、目标和权限版本。
    fn queued_permissions(db: &Connection, pending_only: bool) -> Result<Vec<(String, bool)>> {
        let mut stmt=db.prepare("SELECT r.id,r.client,r.permit,
            r.expires_at>unixepoch() AND r.generation=c.generation AND r.policy_revision=p.policy_revision
            FROM agent_write_requests r JOIN agent_clients c ON c.id=r.client JOIN agent_policy p ON p.id=1
            WHERE r.state='pending' OR (NOT ? AND r.state='approved') ORDER BY r.client")?;
        let mut rows = stmt.query([pending_only])?;
        let mut last = None;
        let mut permits = std::collections::HashSet::new();
        let mut result = Vec::new();
        while let Some(row) = rows.next()? {
            let client: String = row.get(1)?;
            if last.as_ref() != Some(&client) {
                permits = Self::write_permits(db, &client)?;
                last = Some(client);
            }
            let valid = row.get::<_, bool>(3)? && permits.contains(&row.get::<_, String>(2)?);
            result.push((row.get(0)?, valid));
        }
        Ok(result)
    }

    pub fn pending_agent_write_count(&self) -> Result<i64> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        Ok(Self::queued_permissions(&tx, true)?
            .iter()
            .filter(|(_, valid)| *valid)
            .count() as i64)
    }

    pub fn pending_agent_writes(&self) -> Result<Vec<PendingWrite>> {
        let mut db = self.db()?;
        // 空闲轮询不抢占工作区写锁。仍有待处理请求或到期租约时，在原事务内重新核对并清理。
        let needs_work: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_write_requests
                           WHERE state IN ('pending','approved','executing'))
                 OR EXISTS(SELECT 1 FROM agent_write_leases WHERE expires_at<=unixepoch())",
            [],
            |row| row.get(0),
        )?;
        if !needs_work {
            return Ok(Vec::new());
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::expire_write_requests(&tx)?;
        let mut query = tx.prepare("SELECT r.payload,c.name,p.name,r.target,p.path,r.generation,r.policy_revision,r.expires_at,r.session FROM agent_write_requests r JOIN agent_clients c ON c.id=r.client JOIN profiles p ON p.id=r.connection WHERE r.state='pending' ORDER BY r.created_at,r.id LIMIT 20")?;
        let rows = query
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    PendingWrite {
                        request: WriteRequest {
                            request_id: String::new(),
                            connection: String::new(),
                            object: String::new(),
                            action: WriteAction::Insert,
                            values: vec![],
                            key: vec![],
                            expected: vec![],
                        },
                        key_name: r.get(1)?,
                        connection_name: r.get(2)?,
                        target: r.get(3)?,
                        target_label: r.get(4)?,
                        generation: r.get(5)?,
                        policy_revision: r.get(6)?,
                        expires_at: r.get(7)?,
                        session_available: r.get::<_, String>(8)? != "http",
                    },
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let pending = rows
            .into_iter()
            .map(|(payload, mut item)| {
                item.request = serde_json::from_str(&payload)?;
                Ok(item)
            })
            .collect::<Result<Vec<_>>>()?;
        drop(query);
        tx.commit()?;
        Ok(pending)
    }

    pub fn decide_agent_write(
        &self,
        id: &str,
        target: &str,
        generation: i64,
        policy_revision: i64,
        decision: WriteDecision,
    ) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        Self::expire_write_requests(&tx)?;
        let row: Option<DecisionContext> = tx.query_row("SELECT r.client,r.connection,r.scope_hash,r.session FROM agent_write_requests r JOIN agent_clients c ON c.id=r.client JOIN agent_credentials k ON k.client=c.id JOIN agent_grants g ON g.client=c.id AND g.connection=r.connection WHERE r.id=? AND r.state='pending' AND r.target=? AND r.generation=? AND c.generation=r.generation AND r.policy_revision=? AND (SELECT policy_revision FROM agent_policy WHERE id=1)=r.policy_revision AND NOT c.paused AND (k.expires_at IS NULL OR k.expires_at>unixepoch()) AND (json_extract(g.scope,'$.expires_at') IS NULL OR json_extract(g.scope,'$.expires_at')>unixepoch())", params![id,target,generation,policy_revision], |r| Ok(DecisionContext { client:r.get(0)?,connection:r.get(1)?,scope_hash:r.get(2)?,session:r.get(3)? })).optional()?;
        let row = row.ok_or_else(|| invalid("请求、授权或目标已改变，请刷新后核对"))?;
        let current = Store::authorized_for_client(&tx, &row.client, Some(&row.connection))?
            .grants
            .into_iter()
            .find(|g| g.connection == row.connection && !g.write_grants.is_empty())
            .ok_or_else(denied)?;
        if SavedRequest::load(&tx, id)?.ok_or_else(denied)?.permit != current.permit {
            return Err(denied());
        }
        if matches!(decision, WriteDecision::Default) {
            let (parent, parent_revision, _) =
                Store::parent_scope_policy(&tx, &row.client, "connection", &row.connection)?;
            if policy::policy(&tx)?.settings.write == WritePolicy::Disabled {
                return Err(invalid("全局策略禁止 Agent 写入，不能在连接上开启默认允许"));
            }
            // 默认允许只应用于此 Key 和连接，实际写入仍由全局禁写上限拦截。
            let stored: Option<(String,i64,bool)> = tx.query_row("SELECT settings,revision,follows_parent FROM agent_scope_policies WHERE client=? AND scope_type='connection' AND scope_id=?", params![row.client,row.connection], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
            let (mut settings, revision) = match stored {
                Some((value, revision, false)) => (
                    serde_json::from_str::<super::policy::Policy>(&value)?,
                    revision,
                ),
                _ => (parent, 0),
            };
            settings.write = WritePolicy::Allow;
            let revision = revision + 1;
            tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision,revision) VALUES(?,'connection',?,?,0,?,?) ON CONFLICT(client,scope_type,scope_id) DO UPDATE SET settings=excluded.settings,follows_parent=0,parent_revision=excluded.parent_revision,revision=excluded.revision", params![row.client,row.connection,serde_json::to_string(&settings)?,parent_revision,revision])?;
            tx.execute(
                "UPDATE agent_clients SET generation=generation+1 WHERE id=?",
                [&row.client],
            )?;
            let generation: i64 = tx.query_row(
                "SELECT generation FROM agent_clients WHERE id=?",
                [&row.client],
                |r| r.get(0),
            )?;
            let policy_revision: i64 = tx.query_row(
                "SELECT policy_revision FROM agent_policy WHERE id=1",
                [],
                |r| r.get(0),
            )?;
            tx.execute("UPDATE agent_policy SET revision=revision+1", [])?;
            let updated = Store::authorized_for_client(&tx, &row.client, Some(&row.connection))?
                .grants
                .into_iter()
                .find(|g| {
                    g.connection == row.connection && g.desktop_session == current.desktop_session
                })
                .ok_or_else(denied)?;
            tx.execute("UPDATE agent_write_requests SET generation=?,policy_revision=?,permit=?,state='approved' WHERE id=? AND state='pending'", params![generation,policy_revision,updated.permit,id])?;
            tx.execute("INSERT INTO agent_changes(client,connection,operation) VALUES(?,?,'设置此 Key 此连接默认允许 Agent 写入')", params![row.client,row.connection])?;
            tx.commit()?;
            return Ok(());
        }
        let seconds = match decision {
            WriteDecision::Timed { seconds } if (1..=86400).contains(&seconds) => Some(seconds),
            WriteDecision::Timed { .. } => return Err(invalid("限时授权须为 1 秒至 24 小时")),
            WriteDecision::Session if row.session != "http" => Some(86400),
            WriteDecision::Session => {
                return Err(invalid("无状态 HTTP 不提供会话期限，请选择仅本次或限时"));
            }
            _ => None,
        };
        if let Some(seconds) = seconds {
            let lease_id = Uuid::new_v4().to_string();
            tx.execute("UPDATE agent_write_requests SET lease_id=?,expires_at=min(expires_at,unixepoch()+?) WHERE id=?",params![lease_id,seconds,id])?;
            tx.execute("INSERT INTO agent_write_leases(id,client,request_id,connection,scope_hash,generation,policy_revision,session,expires_at) VALUES(?,?,?,?,?,?,?,?,unixepoch()+?)", params![lease_id,row.client,id,row.connection,row.scope_hash,generation,policy_revision,row.session,seconds])?;
        }
        let state = if matches!(decision, WriteDecision::Deny) {
            "denied"
        } else {
            "approved"
        };
        tx.execute("UPDATE agent_write_requests SET state=?,payload=CASE WHEN ?='denied' THEN NULL ELSE payload END WHERE id=? AND state='pending'", params![state,state,id])?;
        tx.execute(
            "INSERT INTO agent_changes(client,connection,operation) VALUES(?,?,?)",
            params![
                row.client,
                row.connection,
                if state == "denied" {
                    "拒绝 Agent 写入"
                } else {
                    "确认 Agent 写入"
                }
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
}

struct DecisionContext {
    client: String,
    connection: String,
    scope_hash: String,
    session: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ProfileInput,
        agent::{
            ObjectGrant,
            policy::{Access, PairOptions, ScopePolicyUpdate},
        },
    };
    use zeroize::Zeroizing;

    async fn fixture(
        global_write: WritePolicy,
        scoped_write: WritePolicy,
    ) -> (tempfile::TempDir, Store, Session, Profile) {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("workspace.sqlite")).unwrap();
        let mut global = store.agent_policy().unwrap();
        global.settings.ceiling = Access::Query;
        global.settings.default_access = Access::Query;
        global.settings.write = global_write;
        store
            .change_agent_policy(&global.settings, global.revision, true)
            .unwrap();
        let key = store
            .issue_agent_key("Writer", None, &Uuid::new_v4().to_string())
            .unwrap();
        let data_path = directory.path().join("business.sqlite");
        let business = Connection::open(&data_path).unwrap();
        business.execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT NOT NULL); INSERT INTO items VALUES(1,'old');").unwrap();
        business
            .execute_batch("CREATE TABLE lookup(id INTEGER PRIMARY KEY);")
            .unwrap();
        drop(business);
        let profile = store
            .save(
                None,
                ProfileInput {
                    name: "Business".into(),
                    path: data_path.to_string_lossy().into_owned(),
                    read_only: false,
                    file_driver: crate::FileDriver::Sqlite,
                },
            )
            .unwrap();
        let group = store.create_agent_group("Writes").unwrap();
        store
            .assign_profile_group(&profile.id, Some(&group.id))
            .unwrap();
        let group_policy = store
            .agent_scope_policy(&key.id, "group", &group.id)
            .unwrap();
        let mut group_settings = group_policy.settings.clone();
        group_settings.default_access = Access::Query;
        group_settings.ceiling = Access::Query;
        group_settings.write = scoped_write;
        store
            .change_agent_scope_policy(
                &key.id,
                "group",
                &group.id,
                &ScopePolicyUpdate {
                    settings: group_settings,
                    revision: group_policy.revision,
                    follows_parent: false,
                    parent_revision: group_policy.parent_revision,
                    parent_scope_id: group_policy.parent_scope_id.clone(),
                    target_revision: None,
                },
            )
            .unwrap();
        let scope = store
            .agent_scope_policy(&key.id, "connection", &profile.id)
            .unwrap();
        let mut connection_settings = scope.settings.clone();
        connection_settings.default_access = Access::Query;
        connection_settings.ceiling = Access::Query;
        connection_settings.write = scoped_write;
        store
            .change_agent_scope_policy(
                &key.id,
                "connection",
                &profile.id,
                &ScopePolicyUpdate {
                    settings: connection_settings,
                    revision: scope.revision,
                    follows_parent: false,
                    parent_revision: scope.parent_revision,
                    parent_scope_id: scope.parent_scope_id.clone(),
                    target_revision: profile.revision().map(str::to_owned),
                },
            )
            .unwrap();
        let client = store
            .agent_clients()
            .unwrap()
            .into_iter()
            .find(|client| client.id == key.id)
            .unwrap();
        store
            .create_pairing(
                "Writer".into(),
                profile.id.clone(),
                vec![
                    ObjectGrant {
                        name: "items".into(),
                        schema: None,
                        fields: vec!["id".into(), "name".into()],
                        query: true,
                    },
                    ObjectGrant {
                        name: "lookup".into(),
                        schema: None,
                        fields: vec!["id".into()],
                        query: true,
                    },
                ],
                true,
                None,
                PairOptions {
                    client: Some(key.id.clone()),
                    generation: Some(client.generation),
                    intent: Some(Uuid::new_v4().to_string()),
                    write_grants: vec![WriteGrant {
                        object: "items".into(),
                        actions: vec![
                            WriteAction::Insert,
                            WriteAction::Update,
                            WriteAction::Delete,
                        ],
                        fields: vec!["id".into(), "name".into()],
                    }],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let session = Session::stdio(store.clone(), key.id, Zeroizing::new(key.token));
        (directory, store, session, profile)
    }

    #[tokio::test]
    async fn global_disable_only_lists_writable_objects() {
        let (dir, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Allow).await;
        let path = dir.path().join("workspace.sqlite");
        drop(session);
        let mut global = store.agent_policy().unwrap();
        global.settings.write = WritePolicy::Disabled;
        for apply in [false, true] {
            let changes = store
                .change_agent_policy(&global.settings, global.revision, apply)
                .unwrap();
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].connection, profile.id);
            assert_eq!(changes[0].action, "移除 Agent 写入");
            assert_eq!(changes[0].objects, ["items"]);
            let reopened = Store::open(path.clone()).unwrap();
            let saved = reopened.agent_policy().unwrap();
            if apply {
                assert_eq!(saved.revision, global.revision + 1);
                assert_eq!(saved.settings.write, WritePolicy::Disabled);
            } else {
                assert_eq!(saved.revision, global.revision);
                assert_eq!(saved.settings.write, WritePolicy::Confirm);
            }
            let grants = reopened.agent_grants().unwrap();
            assert_eq!(grants.len(), 1);
            assert_eq!(grants[0].objects.len(), 2);
            assert!(grants[0].objects.iter().all(|object| object.query));
            assert_eq!(grants[0].write_grants.len(), usize::from(!apply));
        }
        // 旧窗口的免确认草稿不能覆盖已保存的全局禁写。
        global.settings.write = WritePolicy::Allow;
        let conflict = store
            .change_agent_policy(&global.settings, global.revision, true)
            .err()
            .expect("旧版本策略应被拒绝");
        assert!(conflict.to_string().contains("请刷新后重新预览"));
        drop(store);
        let store = Store::open(path.clone()).unwrap();
        let mut saved = store.agent_policy().unwrap();
        assert_eq!(saved.revision, global.revision + 1);
        assert_eq!(saved.settings.write, WritePolicy::Disabled);
        saved.settings.write = WritePolicy::Confirm;
        store
            .change_agent_policy(&saved.settings, saved.revision, true)
            .unwrap();
        drop(store);
        let store = Store::open(path).unwrap();
        let restored = store.agent_policy().unwrap();
        assert_eq!(restored.revision, saved.revision + 1);
        assert_eq!(restored.settings.write, WritePolicy::Confirm);
        let grants = store.agent_grants().unwrap();
        assert_eq!(grants[0].objects.len(), 2);
        assert!(grants[0].objects.iter().all(|object| object.query));
        assert!(grants[0].write_grants.is_empty());
    }

    fn write_request(
        profile: &Profile,
        request_id: &str,
        action: WriteAction,
        values: Vec<WriteField>,
        key: Vec<WriteField>,
        expected: Vec<WriteField>,
    ) -> WriteRequest {
        WriteRequest {
            request_id: request_id.into(),
            connection: profile.id.clone(),
            object: "items".into(),
            action,
            values,
            key,
            expected,
        }
    }

    fn update(profile: &Profile, request_id: &str, value: &str) -> WriteRequest {
        write_request(
            profile,
            request_id,
            WriteAction::Update,
            vec![WriteField {
                field: "name".into(),
                value: FilterValue::Text(value.into()),
            }],
            vec![WriteField {
                field: "id".into(),
                value: FilterValue::Integer("1".into()),
            }],
            vec![WriteField {
                field: "name".into(),
                value: FilterValue::Text("old".into()),
            }],
        )
    }

    #[tokio::test]
    async fn idle_write_queue_does_not_compete_with_workspace_writer() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let mut writer = store.db().unwrap();
        let lock = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        assert!(store.pending_agent_writes().unwrap().is_empty());
        lock.rollback().unwrap();

        let request = update(&profile, &Uuid::new_v4().to_string(), "new");
        assert_eq!(session.write_records(&request).unwrap().state, "pending");
        assert_eq!(store.pending_agent_writes().unwrap().len(), 1);
        session
            .write_request_status(&request.request_id, true)
            .unwrap();
        let _lock = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        assert!(store.pending_agent_writes().unwrap().is_empty());
    }

    #[tokio::test]
    async fn tray_count_is_read_only_and_excludes_invalid_and_expired_requests() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let request = update(&profile, &Uuid::new_v4().to_string(), "new");
        assert_eq!(session.write_records(&request).unwrap().state, "pending");
        let mut db = store.db().unwrap();
        let lock = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        assert_eq!(store.pending_agent_write_count().unwrap(), 1);
        lock.rollback().unwrap();
        for (invalidate, restore) in [
            ("generation=generation+1", "generation=generation-1"),
            (
                "policy_revision=policy_revision+1",
                "policy_revision=policy_revision-1",
            ),
            ("expires_at=unixepoch()-1", "expires_at=unixepoch()+60"),
        ] {
            db.execute(&format!("UPDATE agent_write_requests SET {invalidate}"), [])
                .unwrap();
            assert_eq!(store.pending_agent_write_count().unwrap(), 0);
            db.execute(&format!("UPDATE agent_write_requests SET {restore}"), [])
                .unwrap();
            assert_eq!(store.pending_agent_write_count().unwrap(), 1);
        }
    }

    #[tokio::test]
    async fn queue_maintenance_without_pending_requests() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let request = update(&profile, &Uuid::new_v4().to_string(), "change");
        session.write_records(&request).unwrap();
        let item = &store.pending_agent_writes().unwrap()[0];
        store
            .decide_agent_write(
                &request.request_id,
                &item.target,
                item.generation,
                item.policy_revision,
                WriteDecision::Timed { seconds: 300 },
            )
            .unwrap();
        let db = store.db().unwrap();
        assert_eq!(
            db.execute(
                "UPDATE agent_write_requests SET expires_at=unixepoch()-1 WHERE state='approved'",
                []
            )
            .unwrap(),
            1
        );
        assert!(store.pending_agent_writes().unwrap().is_empty());
        assert!(
            db.query_row(
                "SELECT state='expired' AND payload IS NULL FROM agent_write_requests",
                [],
                |r| r.get::<_, bool>(0)
            )
            .unwrap()
        );
        assert_eq!(
            db.execute("UPDATE agent_write_leases SET expires_at=unixepoch()-1", [])
                .unwrap(),
            1
        );
        assert!(store.pending_agent_writes().unwrap().is_empty());
        assert_eq!(
            db.query_row("SELECT count(*) FROM agent_write_leases", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn confirmation_rejects_by_default_and_once_execution_is_idempotent() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let request = update(&profile, &Uuid::new_v4().to_string(), "new");
        let pending = session.write_records(&request).unwrap();
        assert_eq!(pending.state, "pending");
        assert_eq!(store.pending_agent_writes().unwrap().len(), 1);
        let item = &store.pending_agent_writes().unwrap()[0];
        store
            .decide_agent_write(
                &request.request_id,
                &item.target,
                item.generation,
                item.policy_revision,
                WriteDecision::Once,
            )
            .unwrap();
        let receipt = session.write_records(&request).unwrap();
        assert_eq!(receipt.state, "succeeded");
        assert_eq!(receipt.affected, Some(1));
        assert_eq!(session.write_records(&request).unwrap().state, "succeeded");
        let db = Connection::open(&profile.path).unwrap();
        assert_eq!(
            db.query_row("SELECT name FROM items WHERE id=1", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "new"
        );
    }

    #[tokio::test]
    async fn denied_expired_or_changed_request_never_writes() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let request = update(&profile, &Uuid::new_v4().to_string(), "new");
        session.write_records(&request).unwrap();
        let item = &store.pending_agent_writes().unwrap()[0];
        store
            .decide_agent_write(
                &request.request_id,
                &item.target,
                item.generation,
                item.policy_revision,
                WriteDecision::Deny,
            )
            .unwrap();
        assert_eq!(session.write_records(&request).unwrap().state, "denied");
        let db = Connection::open(&profile.path).unwrap();
        assert_eq!(
            db.query_row("SELECT name FROM items WHERE id=1", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "old"
        );
        let mut altered = request.clone();
        altered.values[0].value = FilterValue::Text("tampered".into());
        assert!(session.write_records(&altered).is_err());
    }

    #[tokio::test]
    async fn update_grants_require_explicit_writable_fields() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("workspace.sqlite")).unwrap();
        let data_path = directory.path().join("business.sqlite");
        let business = Connection::open(&data_path).unwrap();
        business
            .execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, name TEXT NOT NULL);")
            .unwrap();
        drop(business);
        let profile = store
            .save(
                None,
                ProfileInput {
                    name: "Business".into(),
                    path: data_path.to_string_lossy().into_owned(),
                    read_only: false,
                    file_driver: crate::FileDriver::Sqlite,
                },
            )
            .unwrap();
        let error = validate_pairing(
            &profile,
            &[ObjectGrant {
                name: "items".into(),
                schema: None,
                fields: vec!["id".into(), "name".into()],
                query: true,
            }],
            &[WriteGrant {
                object: "items".into(),
                actions: vec![WriteAction::Update],
                fields: vec![],
            }],
        )
        .unwrap_err();
        assert!(error.to_string().contains("权限") || error.to_string().contains("授权"));

        validate_pairing(
            &profile,
            &[ObjectGrant {
                name: "items".into(),
                schema: None,
                fields: vec!["id".into(), "name".into()],
                query: true,
            }],
            &[WriteGrant {
                object: "items".into(),
                actions: vec![WriteAction::Delete],
                fields: vec![],
            }],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn composite_keys_cannot_supply_the_update_field() {
        let (_directory, _store, _session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        Connection::open(&profile.path)
            .unwrap()
            .execute_batch("CREATE TABLE lines(order_id INTEGER, line INTEGER, note TEXT, PRIMARY KEY(order_id, line));")
            .unwrap();
        let mut object = ObjectGrant {
            name: "lines".into(),
            schema: None,
            fields: vec!["order_id".into(), "line".into(), "note".into()],
            query: true,
        };
        let mut write = WriteGrant {
            object: object.name.clone(),
            actions: vec![WriteAction::Insert],
            fields: vec!["order_id".into(), "line".into()],
        };
        let check = |read: &ObjectGrant, grant: &WriteGrant| {
            validate_pairing(
                &profile,
                std::slice::from_ref(read),
                std::slice::from_ref(grant),
            )
        };
        check(&object, &write).unwrap();
        write.actions.push(WriteAction::Update);
        assert!(
            check(&object, &write)
                .unwrap_err()
                .to_string()
                .contains("非主键")
        );
        write.fields.push("note".into());
        check(&object, &write).unwrap();
        write.actions = vec![WriteAction::Delete];
        write.fields.clear();
        object.fields.remove(1);
        assert!(check(&object, &write).is_err());
    }

    #[tokio::test]
    async fn default_decision_sets_only_this_key_connection_to_allow() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let request = update(&profile, &Uuid::new_v4().to_string(), "new");
        assert_eq!(session.write_records(&request).unwrap().state, "pending");
        let item = &store.pending_agent_writes().unwrap()[0];
        store
            .decide_agent_write(
                &request.request_id,
                &item.target,
                item.generation,
                item.policy_revision,
                WriteDecision::Default,
            )
            .unwrap();

        assert_eq!(session.write_records(&request).unwrap().state, "succeeded");
        let connection = store
            .agent_scope_policy(&session.id, "connection", &profile.id)
            .unwrap();
        assert_eq!(connection.settings.write, WritePolicy::Allow);
        assert_eq!(
            store.agent_policy().unwrap().settings.write,
            WritePolicy::Confirm
        );
    }

    #[tokio::test]
    async fn receipt_ownership_and_deleted_target_do_not_allow_replay() {
        let (_dir, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let http = Session::new(store.clone(), session.id.clone(), session.token.clone());
        let peer = Session::stdio(store.clone(), session.id.clone(), session.token.clone());
        let request = update(&profile, &Uuid::new_v4().to_string(), "new");
        assert_eq!(session.write_records(&request).unwrap().state, "pending");
        for other in [&http, &peer] {
            assert!(
                other
                    .write_request_status(&request.request_id, false)
                    .is_err()
            );
            assert!(
                other
                    .write_request_status(&request.request_id, true)
                    .is_err()
            );
            assert!(other.write_records(&request).is_err());
        }
        assert_eq!(store.pending_agent_write_count().unwrap(), 1);
        let second = update(&profile, &Uuid::new_v4().to_string(), "other");
        assert_eq!(http.write_records(&second).unwrap().state, "pending");
        let db = store.db().unwrap();
        db.execute(
            "UPDATE agent_write_requests SET state='executing',payload=NULL WHERE id=?",
            [&second.request_id],
        )
        .unwrap();
        store.delete(&profile.id).unwrap();
        store
            .manage_agent_client(
                &session.id,
                store.agent_clients().unwrap()[0].generation,
                policy::ClientAction::Revoke,
                None,
            )
            .unwrap();
        for (id, state) in [
            (&request.request_id, "invalidated"),
            (&second.request_id, "unknown"),
        ] {
            assert!(db.query_row("SELECT state=? AND payload IS NULL AND request_hash<>'' FROM agent_write_requests WHERE id=?",params![state,id],|r|r.get::<_,bool>(0)).unwrap());
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn disconnect_during_sqlite_update_rolls_back_and_retires_original_queue() {
        use crate::agent::{decision::Rule, desktop};
        let (_dir, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let rule:Rule=serde_json::from_value(serde_json::json!({"kind":"global","id":"","operate":{"mode":"connected","connections":[],"groups":[]},"deny":false,"byName":false,"futureFields":false})).unwrap();
        store
            .change_agent_rule(rule, store.agent_policy().unwrap().state_revision, true)
            .unwrap();
        let open = || desktop::Session::open(&store, &profile.id, profile.revision().unwrap());
        let mut original = open().await.unwrap().unwrap();
        let mut lease = Some(original.activate(&store, "original").unwrap());
        let mut other = open().await.unwrap().unwrap();
        let _other_lease = other.activate(&store, "other").unwrap();
        let request = update(&profile, &Uuid::new_v4().to_string(), "new");
        assert_eq!(session.write_records(&request).unwrap().state, "pending");
        let pending = &store.pending_agent_writes().unwrap()[0];
        store
            .decide_agent_write(
                &request.request_id,
                &pending.target,
                pending.generation,
                pending.policy_revision,
                WriteDecision::Once,
            )
            .unwrap();
        let queued = update(&profile, &Uuid::new_v4().to_string(), "queued");
        assert_eq!(session.write_records(&queued).unwrap().state, "pending");
        let ws = store.db().unwrap();
        let mut db = Connection::open(&profile.path).unwrap();
        let file = CheckedFile::open(Path::new(&profile.path)).unwrap();
        let context = session.write_context(&request, &db, &file, &ws).unwrap();
        assert_eq!(ws.execute("UPDATE agent_write_requests SET state='executing',payload=NULL WHERE id=? AND state='approved'",[&request.request_id]).unwrap(),1);
        // SQLite 已实际更新行、尚未 COMMIT 时，窗口释放原生撤销句柄。另一窗口仍在线。
        let observed = Arc::new(AtomicBool::new(false));
        let hit = observed.clone();
        db.update_hook(Some(
            move |_: rusqlite::hooks::Action, _: &str, table: &str, _: i64| {
                if table == "items" {
                    drop(lease.take());
                    hit.store(true, Ordering::SeqCst);
                }
            },
        ))
        .unwrap();
        assert!(
            session
                .execute_sqlite_write(&request, &mut db, &file, &context)
                .is_err()
        );
        assert!(observed.load(Ordering::SeqCst));
        assert_eq!(
            db.query_row("SELECT name FROM items WHERE id=1", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "old"
        );
        assert!(session.read_permit(&profile.id).is_ok());
        assert_eq!(store.pending_agent_write_count().unwrap(), 0);
        assert!(store.pending_agent_writes().unwrap().is_empty());
        assert_eq!(
            session
                .write_request_status(&queued.request_id, false)
                .unwrap()
                .state,
            "invalidated"
        );
    }

    #[tokio::test]
    async fn expired_or_canceled_requests_cannot_be_replayed() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let canceled = update(&profile, &Uuid::new_v4().to_string(), "canceled");
        assert_eq!(session.write_records(&canceled).unwrap().state, "pending");
        assert_eq!(
            session
                .write_request_status(&canceled.request_id, true)
                .unwrap()
                .state,
            "canceled"
        );
        assert_eq!(session.write_records(&canceled).unwrap().state, "canceled");

        let expired = update(&profile, &Uuid::new_v4().to_string(), "expired");
        assert_eq!(session.write_records(&expired).unwrap().state, "pending");
        store
            .db()
            .unwrap()
            .execute(
                "UPDATE agent_write_requests SET expires_at=unixepoch()-1 WHERE id=?",
                [&expired.request_id],
            )
            .unwrap();
        assert_eq!(session.write_records(&expired).unwrap().state, "expired");

        let db = Connection::open(&profile.path).unwrap();
        assert_eq!(
            db.query_row("SELECT name FROM items WHERE id=1", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "old"
        );
    }

    #[tokio::test]
    async fn missing_receipt_update_returns_unknown_without_replaying() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Allow, WritePolicy::Allow).await;
        let request = update(&profile, &Uuid::new_v4().to_string(), "committed");
        let workspace = store.db().unwrap();
        // 仅在此临时工作区跳过成功回执，模拟条件更新未命中且没有 SQL 错误。
        workspace
            .execute_batch(
                "CREATE TRIGGER skip_receipt BEFORE UPDATE OF state ON agent_write_requests
                 WHEN OLD.state='executing' AND NEW.state='succeeded'
                 BEGIN SELECT RAISE(IGNORE); END;",
            )
            .unwrap();
        let first = session.write_records(&request).unwrap();
        workspace
            .execute_batch("DROP TRIGGER skip_receipt")
            .unwrap();
        let db = Connection::open(&profile.path).unwrap();
        let name = || {
            db.query_row("SELECT name FROM items WHERE id=1", [], |row| {
                row.get::<_, String>(0)
            })
            .unwrap()
        };
        assert_eq!(name(), "committed");
        assert_eq!(first.state, "unknown");
        assert_eq!(first.affected, None);
        // 恢复原值，让任何意外重放都能命中原条件。
        db.execute("UPDATE items SET name='old' WHERE id=1", [])
            .unwrap();
        assert_eq!(session.write_records(&request).unwrap().state, "executing");
        assert_eq!(name(), "old");
        let aged = workspace
            .execute(
                "UPDATE agent_write_requests SET execution_started_at=unixepoch()-301
                 WHERE id=? AND state='executing' AND payload IS NULL AND affected IS NULL",
                [&request.request_id],
            )
            .unwrap();
        assert_eq!(aged, 1);
        assert_eq!(session.write_records(&request).unwrap().state, "unknown");
        let mut duplicate = request.clone();
        duplicate.request_id = Uuid::new_v4().to_string();
        assert!(session.write_records(&duplicate).is_err());
        assert_eq!(name(), "old");
    }

    #[tokio::test]
    async fn abandoned_execution_becomes_unknown_and_is_not_replayed() {
        let (_directory, store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;
        let request = update(&profile, &Uuid::new_v4().to_string(), "maybe-written");
        assert_eq!(session.write_records(&request).unwrap().state, "pending");
        let item = &store.pending_agent_writes().unwrap()[0];
        store
            .decide_agent_write(
                &request.request_id,
                &item.target,
                item.generation,
                item.policy_revision,
                WriteDecision::Once,
            )
            .unwrap();
        store.db().unwrap().execute(
            "UPDATE agent_write_requests SET state='executing',execution_started_at=unixepoch()-301,payload=NULL WHERE id=?",
            [&request.request_id],
        ).unwrap();
        assert!(store.pending_agent_writes().unwrap().is_empty());
        assert!(
            store
                .db()
                .unwrap()
                .query_row(
                    "SELECT state='unknown' FROM agent_write_requests WHERE id=?",
                    [&request.request_id],
                    |r| r.get::<_, bool>(0)
                )
                .unwrap()
        );
        assert_eq!(session.write_records(&request).unwrap().state, "unknown");
        let db = Connection::open(&profile.path).unwrap();
        assert_eq!(
            db.query_row("SELECT name FROM items WHERE id=1", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "old"
        );
    }

    #[tokio::test]
    async fn insert_update_and_delete_each_obey_their_grant_and_original_values() {
        let (_directory, _store, session, profile) =
            fixture(WritePolicy::Confirm, WritePolicy::Confirm).await;

        let insert = write_request(
            &profile,
            &Uuid::new_v4().to_string(),
            WriteAction::Insert,
            vec![
                WriteField {
                    field: "id".into(),
                    value: FilterValue::Integer("2".into()),
                },
                WriteField {
                    field: "name".into(),
                    value: FilterValue::Text("second".into()),
                },
            ],
            vec![],
            vec![],
        );
        assert_eq!(session.write_records(&insert).unwrap().state, "pending");

        let update_request = update(&profile, &Uuid::new_v4().to_string(), "changed");
        assert_eq!(
            session.write_records(&update_request).unwrap().state,
            "pending"
        );
        let mut missing_expected = update_request.clone();
        missing_expected.request_id = Uuid::new_v4().to_string();
        missing_expected.expected.clear();
        assert!(session.write_records(&missing_expected).is_err());

        let delete = write_request(
            &profile,
            &Uuid::new_v4().to_string(),
            WriteAction::Delete,
            vec![],
            vec![WriteField {
                field: "id".into(),
                value: FilterValue::Integer("1".into()),
            }],
            vec![
                WriteField {
                    field: "id".into(),
                    value: FilterValue::Integer("1".into()),
                },
                WriteField {
                    field: "name".into(),
                    value: FilterValue::Text("old".into()),
                },
            ],
        );
        assert_eq!(session.write_records(&delete).unwrap().state, "pending");
        let mut stale_delete = delete.clone();
        stale_delete.request_id = Uuid::new_v4().to_string();
        stale_delete.expected[1].value = FilterValue::Text("stale".into());
        assert_eq!(
            session.write_records(&stale_delete).unwrap().state,
            "pending"
        );
        let item = _store
            .pending_agent_writes()
            .unwrap()
            .into_iter()
            .find(|item| item.request.request_id == stale_delete.request_id)
            .unwrap();
        _store
            .decide_agent_write(
                &stale_delete.request_id,
                &item.target,
                item.generation,
                item.policy_revision,
                WriteDecision::Once,
            )
            .unwrap();
        assert_eq!(
            session.write_records(&stale_delete).unwrap().state,
            "failed"
        );
        let db = Connection::open(&profile.path).unwrap();
        assert_eq!(
            db.query_row("SELECT name FROM items WHERE id=1", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "old"
        );

        let mut valid_delete = delete.clone();
        valid_delete.request_id = Uuid::new_v4().to_string();
        assert_eq!(
            session.write_records(&valid_delete).unwrap().state,
            "pending"
        );
        let item = _store
            .pending_agent_writes()
            .unwrap()
            .into_iter()
            .find(|item| item.request.request_id == valid_delete.request_id)
            .unwrap();
        _store
            .decide_agent_write(
                &valid_delete.request_id,
                &item.target,
                item.generation,
                item.policy_revision,
                WriteDecision::Once,
            )
            .unwrap();
        let receipt = session.write_records(&valid_delete).unwrap();
        assert_eq!(receipt.state, "succeeded");
        assert_eq!(receipt.affected, Some(1));
        assert_eq!(
            db.query_row("SELECT count(*) FROM items WHERE id=1", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );

        let mut unknown_action = delete.clone();
        unknown_action.request_id = Uuid::new_v4().to_string();
        unknown_action.object = "sqlite_schema".into();
        assert!(session.write_records(&unknown_action).is_err());
    }
}
