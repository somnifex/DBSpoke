use std::collections::BTreeMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::{Grant, StoredScope, denied, invalid, pairing_changed};
use crate::{Result, Store};

mod desktop_keys;
pub use desktop_keys::DesktopKey;

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum Access {
    Deny,
    Structure,
    Query,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Policy {
    pub paused: bool,
    pub ceiling: Access,
    pub default_access: Access,
    pub overrides: BTreeMap<String, Access>,
    pub sensitive_terms: Vec<String>,
    #[serde(default)]
    pub write: super::write::WritePolicy,
}

impl Policy {
    pub(super) fn read_level(&self) -> Access {
        if self.paused {
            Access::Deny
        } else {
            self.default_access.min(self.ceiling)
        }
    }

    pub fn level(&self, connection: &str) -> Access {
        self.ceiling.min(
            self.overrides
                .get(connection)
                .copied()
                .unwrap_or(self.default_access),
        )
    }
}

fn scope_template(mut settings: Policy) -> Policy {
    settings.paused = false;
    settings.overrides.clear();
    settings.sensitive_terms.clear();
    settings
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicySnapshot {
    pub settings: Policy,
    // Strategy configuration revision, independent from grant/status changes.
    pub revision: i64,
    pub state_revision: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopePolicySnapshot {
    pub settings: Policy,
    pub parent_settings: Policy,
    pub revision: i64,
    pub follows_parent: bool,
    pub parent_revision: i64,
    pub parent_scope_id: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScopePolicyUpdate {
    pub settings: Policy,
    pub revision: i64,
    pub follows_parent: bool,
    pub parent_revision: i64,
    pub parent_scope_id: String,
    #[serde(default)]
    pub target_revision: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Impact {
    pub client: String,
    pub connection: String,
    pub action: &'static str,
    pub objects: Vec<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MemberAction {
    Deny,
    ReadOnly,
    Follow,
    Copy,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GroupSelection {
    pub client: String,
    pub group: String,
    pub group_revision: i64,
    pub state_revision: i64,
    pub action: MemberAction,
    pub targets: BTreeMap<String, String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberChange {
    connection: String,
    before: Access,
    after: Access,
    write: super::write::WritePolicy,
    changed: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientInfo {
    pub id: String,
    pub name: String,
    pub note: String,
    pub paused: bool,
    pub expires_at: Option<i64>,
    pub last_used: Option<i64>,
    pub last_success: Option<i64>,
    pub recent_failures: i64,
    pub global_defaults: i64,
    pub group_defaults: i64,
    pub connection_defaults: i64,
    pub generation: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientAction {
    Pause,
    Resume,
    Rotate,
    Revoke,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PairOptions {
    pub client: Option<String>,
    pub replace: Option<String>,
    pub expires_at: Option<i64>,
    pub generation: Option<i64>,
    pub intent: Option<String>,
    pub scope_policy: Option<ScopePolicyUpdate>,
    pub grant_expires_at: Option<i64>,
    pub page_limit: Option<u32>,
    pub page_kib: Option<u32>,
    pub timeout_seconds: Option<u32>,
    #[serde(default)]
    pub write_grants: Vec<super::write::WriteGrant>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionRule {
    pub revision: i64,
    // 空值表示跟随全局。只允许修改本次授权对应的连接。
    pub access: Option<Access>,
}

impl PolicySnapshot {
    fn set_rule(&mut self, connection: &str, rule: &ConnectionRule) -> Result<()> {
        if self.state_revision != rule.revision {
            return Err(invalid("授权或策略已修改，请刷新后重新预览"));
        }
        match rule.access {
            Some(level) => self.settings.overrides.insert(connection.to_owned(), level),
            None => self.settings.overrides.remove(connection),
        };
        Ok(())
    }
}

#[derive(Serialize)]
pub struct IssuedKey {
    pub id: String,
    pub token: String,
}

pub(super) fn policy(db: &Connection) -> Result<PolicySnapshot> {
    let (json, revision, policy_revision): (String, i64, i64) = db.query_row(
        "SELECT settings,revision,policy_revision FROM agent_policy WHERE id=1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    Ok(PolicySnapshot {
        settings: serde_json::from_str(&json)?,
        revision: policy_revision,
        state_revision: revision,
    })
}

fn validate_expiry(db: &Connection, expires: Option<i64>) -> Result<()> {
    if let Some(expiry) = expires
        && !db.query_row("SELECT ? > unixepoch()", [expiry], |row| {
            row.get::<_, bool>(0)
        })?
    {
        return Err(invalid("有效期须晚于当前时间"));
    }
    Ok(())
}

fn new_credential(db: &Connection, client: &str, expires: Option<i64>) -> Result<String> {
    validate_expiry(db, expires)?;
    let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
    db.execute("INSERT INTO agent_credentials (client, token_hash, expires_at) VALUES (?, ?, ?)
        ON CONFLICT(client) DO UPDATE SET token_hash=excluded.token_hash, expires_at=excluded.expires_at",
        params![client,Sha256::digest(token.as_bytes()).as_slice(),expires])?;
    Ok(token)
}

fn reserve_intent(db: &Connection, intent: &str) -> Result<()> {
    if Uuid::parse_str(intent).is_err() {
        return Err(invalid("创建标识无效"));
    }
    if db.execute(
        "INSERT OR IGNORE INTO agent_intents(id) VALUES (?)",
        [intent],
    )? == 0
    {
        return Err(invalid(
            "此操作已完成，请刷新列表核对。若未保存密钥，请重置密钥。",
        ));
    }
    Ok(())
}

fn validate_client_name(name: &str) -> Result<&str> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(invalid("请输入 1 至 100 个字符的密钥名称"));
    }
    Ok(name)
}

fn validate_client_note(note: &str) -> Result<()> {
    if note.chars().count() > 500 {
        return Err(invalid("密钥备注不能超过 500 个字符"));
    }
    Ok(())
}

fn insert_client(db: &Connection, id: &str, name: &str, expires: Option<i64>) -> Result<String> {
    let name = validate_client_name(name)?;
    db.execute(
        "INSERT INTO agent_clients(id,name) VALUES (?,?)",
        params![id, name],
    )?;
    db.execute(
        "INSERT INTO agent_changes(client,operation) VALUES(?,'生成密钥')",
        [id],
    )?;
    new_credential(db, id, expires)
}

pub(super) fn save_pairing(
    db: &Connection,
    name: &str,
    connection: &str,
    scope: &str,
    options: PairOptions,
) -> Result<(String, String, String)> {
    let id = Uuid::new_v4().to_string();
    reserve_intent(db, options.intent.as_deref().unwrap_or(&id))?;
    let (client, token) = if let Some(client) = options.client {
        let valid: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM agent_clients c JOIN agent_credentials k ON c.id=k.client
            WHERE c.id=? AND c.name=? AND c.generation=? AND NOT c.paused AND (k.expires_at IS NULL OR k.expires_at>unixepoch()))",
            params![client,name,options.generation], |row| row.get(0))?;
        if !valid {
            return Err(invalid("客户端已变更、暂停或到期，请刷新后重新确认"));
        }
        (client, String::new())
    } else {
        (
            id.clone(),
            insert_client(db, &id, name, options.expires_at)?,
        )
    };
    if let Some(grant) = options.replace {
        if !token.is_empty()
            || db.execute(
                "UPDATE agent_grants SET scope=? WHERE id=? AND client=? AND connection=?",
                params![scope, grant, client, connection],
            )? != 1
        {
            return Err(invalid("原授权已变化，请刷新后核对连接及范围"));
        }
        return Ok((grant, client, token));
    }
    if db.execute(
        "INSERT OR IGNORE INTO agent_grants (id, client, connection, scope) VALUES (?, ?, ?, ?)",
        params![id, client, connection, scope],
    )? == 0
    {
        return Err(invalid("此客户端已经拥有该连接的授权，请先核对现有范围"));
    }
    Ok((id, client, token))
}

pub(super) struct Authorized {
    pub generation: i64,
    pub grants: Vec<Grant>,
}

impl Store {
    pub(super) fn parent_scope_policy(
        db: &Connection,
        client: &str,
        scope_type: &str,
        scope_id: &str,
    ) -> Result<(Policy, i64, String)> {
        let global = policy(db)?;
        if scope_type == "group" {
            return Ok((
                scope_template(global.settings),
                global.revision,
                "global".to_owned(),
            ));
        }
        let group: Option<String> = db.query_row(
            "SELECT group_id FROM profiles WHERE id=?",
            [scope_id],
            |row| row.get(0),
        )?;
        let global_level = global.settings.overrides.get(scope_id).copied();
        let (mut parent, revision, parent_id, group_follows_global) = if let Some(group_id) = group
        {
            let stored: Option<(String, i64, bool)> = db.query_row(
                "SELECT settings,revision,follows_parent FROM agent_scope_policies WHERE client=? AND scope_type='group' AND scope_id=?",
                params![client, group_id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            ).optional()?;
            match stored {
                Some((settings, revision, false)) => (
                    serde_json::from_str::<Policy>(&settings)?,
                    revision,
                    group_id,
                    false,
                ),
                _ => (global.settings.clone(), global.revision, group_id, true),
            }
        } else {
            (
                global.settings.clone(),
                global.revision,
                "global".to_owned(),
                true,
            )
        };
        if group_follows_global && let Some(level) = global_level {
            parent.default_access = level;
        }
        parent = scope_template(parent);
        parent.ceiling = parent
            .ceiling
            .min(global.settings.ceiling)
            .min(global_level.unwrap_or(Access::Query));
        if global.settings.write == super::write::WritePolicy::Disabled {
            parent.write = super::write::WritePolicy::Disabled;
        }
        Ok((parent, revision, parent_id))
    }
    pub(super) fn apply_scope_policy_in_tx(
        tx: &rusqlite::Transaction<'_>,
        client: &str,
        scope_type: &str,
        scope_id: &str,
        update: &ScopePolicyUpdate,
        bump_generation: bool,
    ) -> Result<i64> {
        validate_scope_type(scope_type)?;
        let settings = &update.settings;
        if settings.paused || !settings.overrides.is_empty() || !settings.sensitive_terms.is_empty()
        {
            return Err(invalid("分组或连接规则只接受授权级别配置"));
        }
        let exists: bool = if scope_type == "group" {
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_groups WHERE id=?)",
                [scope_id],
                |r| r.get(0),
            )?
        } else {
            let Some(target_revision) = &update.target_revision else {
                return Err(invalid("连接版本缺失，请重新读取后再保存"));
            };
            if crate::store::get_profile(tx, scope_id)?.revision() != Some(target_revision.as_str())
            {
                return Err(pairing_changed());
            }
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=?)",
                [scope_id],
                |r| r.get(0),
            )?
        };
        if !exists {
            return Err(invalid("授权范围不存在或已删除"));
        }
        let client_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_clients WHERE id=?)",
            [client],
            |r| r.get(0),
        )?;
        if !client_exists {
            return Err(invalid("密钥不存在或已撤销"));
        }
        let current: Option<(i64, String, bool)> = tx.query_row(
            "SELECT revision,settings,follows_parent FROM agent_scope_policies WHERE client=? AND scope_type=? AND scope_id=?",
            params![client, scope_type, scope_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).optional()?;
        let current_revision = current.as_ref().map(|value| value.0).unwrap_or(0);
        if current_revision != update.revision {
            return Err(invalid("授权策略已改变，请刷新后重新预览"));
        }
        let (parent_settings, parent_revision, parent_scope_id) =
            Store::parent_scope_policy(tx, client, scope_type, scope_id)?;
        if parent_revision != update.parent_revision || parent_scope_id != update.parent_scope_id {
            return Err(invalid("上级授权策略已改变，请刷新并重新预览"));
        }
        let settings = if update.follows_parent {
            &parent_settings
        } else {
            &update.settings
        };
        let previous_follows = current.as_ref().map(|value| value.2).unwrap_or(true);
        let previous = match current.as_ref() {
            Some((_, _raw, true)) => parent_settings.clone(),
            Some((_, raw, false)) => serde_json::from_str::<Policy>(raw)?,
            None => parent_settings.clone(),
        };
        let changed = previous.default_access != settings.default_access
            || previous.ceiling != settings.ceiling
            || previous.write != settings.write
            || previous_follows != update.follows_parent;
        if !changed {
            return Ok(current_revision);
        }
        let revision = current_revision + 1;
        tx.execute(
            "INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision,revision) VALUES(?,?,?,?,?,?,?) ON CONFLICT(client,scope_type,scope_id) DO UPDATE SET settings=excluded.settings,follows_parent=excluded.follows_parent,parent_revision=excluded.parent_revision,revision=excluded.revision",
            params![client, scope_type, scope_id, serde_json::to_string(settings)?, update.follows_parent, parent_revision, revision],
        )?;
        if changed {
            let global = policy(tx)?.settings;
            Store::reconcile_scope_grants(tx, client, scope_type, scope_id, &global)?;
            if bump_generation {
                tx.execute(
                    "UPDATE agent_clients SET generation=generation+1 WHERE id=?",
                    [client],
                )?;
            }
            tx.execute("UPDATE agent_policy SET revision=revision+1 WHERE id=1", [])?;
            tx.execute("INSERT INTO agent_changes(client,connection,operation) VALUES(?,?, '修改分层授权规则')", params![client, (scope_type == "connection").then_some(scope_id)])?;
        }
        Ok(revision)
    }

    pub fn agent_scope_policy(
        &self,
        client: &str,
        scope_type: &str,
        scope_id: &str,
    ) -> Result<ScopePolicySnapshot> {
        validate_scope_type(scope_type)?;
        let db = self.db()?;
        if !db.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_clients WHERE id=?)",
            [client],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(invalid("密钥不存在或已撤销"));
        }
        if scope_type == "group"
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_groups WHERE id=?)",
                [scope_id],
                |row| row.get::<_, bool>(0),
            )?
        {
            return Err(invalid("分组不存在或已删除"));
        }
        let stored: Option<(String,i64,bool,i64)> = db.query_row(
            "SELECT settings,revision,follows_parent,parent_revision FROM agent_scope_policies WHERE client=? AND scope_type=? AND scope_id=?",
            params![client,scope_type,scope_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))
        ).optional()?;
        let (settings, revision, follows_parent, _stored_parent_revision) = match stored {
            Some(stored) => stored,
            None => {
                let settings: String =
                    db.query_row("SELECT settings FROM agent_policy WHERE id=1", [], |r| {
                        r.get(0)
                    })?;
                (settings, 0, true, 0)
            }
        };
        let (parent_settings, parent_revision, parent_scope_id) =
            Self::parent_scope_policy(&db, client, scope_type, scope_id)?;
        let settings = if follows_parent {
            serde_json::to_string(&parent_settings)?
        } else {
            settings
        };
        Ok(ScopePolicySnapshot {
            settings: scope_template(serde_json::from_str(&settings)?),
            parent_settings,
            revision,
            follows_parent,
            parent_revision,
            parent_scope_id,
        })
    }

    pub fn change_agent_scope_policy(
        &self,
        client: &str,
        scope_type: &str,
        scope_id: &str,
        update: &ScopePolicyUpdate,
    ) -> Result<i64> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let revision =
            Self::apply_scope_policy_in_tx(&tx, client, scope_type, scope_id, update, true)?;
        tx.commit()?;
        Ok(revision)
    }
    // 预览和保存都经过单连接的版本、范围及撤权校验。预览事务始终回滚。
    pub fn change_group_members(
        &self,
        selection: &GroupSelection,
        apply: bool,
    ) -> Result<Vec<MemberChange>> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut global = policy(&tx)?;
        // 只计算恢复访问后生效的配置。工作区的暂停标志和实际调用检查保持原值。
        global.settings.paused = false;
        let valid_group: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM agent_groups WHERE id=? AND revision=?)",
            params![selection.group, selection.group_revision],
            |row| row.get(0),
        )?;
        if !valid_group
            || global.state_revision != selection.state_revision
            || selection.targets.is_empty()
        {
            return Err(invalid("分组或授权已改变，请重新选择并预览"));
        }
        let client = &selection.client;
        let mut changes = Vec::new();
        for (id, target) in &selection.targets {
            let (mut settings, parent_revision, parent_scope_id) =
                Self::parent_scope_policy(&tx, client, "connection", id)?;
            if parent_scope_id != selection.group {
                return Err(invalid("连接不属于当前分组，请重新读取"));
            }
            let revision = tx.query_row(
                "SELECT revision FROM agent_scope_policies WHERE client=? AND scope_type='connection' AND scope_id=?",
                params![client, id], |row| row.get::<_, i64>(0),
            ).optional()?.unwrap_or(0);
            match selection.action {
                MemberAction::Deny | MemberAction::ReadOnly => {
                    if matches!(selection.action, MemberAction::Deny) {
                        settings.ceiling = Access::Deny;
                    }
                    settings.default_access = settings.ceiling;
                    settings.write = super::write::WritePolicy::Disabled;
                }
                MemberAction::Follow | MemberAction::Copy => {}
            }
            let before = Self::effective_scope_policy(&tx, client, id, &global.settings)?;
            let update = ScopePolicyUpdate {
                settings,
                revision,
                parent_revision,
                parent_scope_id,
                follows_parent: matches!(selection.action, MemberAction::Follow),
                target_revision: Some(target.clone()),
            };
            let saved =
                Self::apply_scope_policy_in_tx(&tx, client, "connection", id, &update, true)?;
            let after = Self::effective_scope_policy(&tx, client, id, &global.settings)?;
            changes.push(MemberChange {
                connection: id.clone(),
                before: before.level(id),
                after: after.level(id),
                write: after.write,
                changed: saved != revision,
            });
        }
        if apply {
            tx.commit()?;
        } else {
            tx.rollback()?;
        }
        Ok(changes)
    }

    pub(crate) fn reconcile_scope_grants(
        tx: &rusqlite::Transaction<'_>,
        client: &str,
        scope_type: &str,
        scope_id: &str,
        global: &Policy,
    ) -> Result<()> {
        // 临时暂停只影响调用。按配置本身判断哪些授权需要永久收紧。
        let mut configured = global.clone();
        configured.paused = false;
        let query = if scope_type == "group" {
            "SELECT g.id,g.connection,g.scope FROM agent_grants g JOIN profiles p ON p.id=g.connection WHERE g.client=? AND p.group_id=?"
        } else {
            "SELECT id,connection,scope FROM agent_grants WHERE client=? AND connection=?"
        };
        let grants = {
            let mut stmt = tx.prepare(query)?;
            stmt.query_map(params![client, scope_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        for (id, connection, raw) in grants {
            let level = Self::effective_scope_access(tx, client, &connection, &configured)?;
            if level == Access::Deny {
                tx.execute("DELETE FROM agent_grants WHERE id=?", [&id])?;
                continue;
            }
            let effective = Self::effective_scope_policy(tx, client, &connection, &configured)?;
            if level == Access::Structure || effective.write == super::write::WritePolicy::Disabled
            {
                let mut scope: StoredScope = serde_json::from_str(&raw)?;
                let mut changed = false;
                for object in &mut scope.objects {
                    if level == Access::Structure && object.query {
                        object.query = false;
                        changed = true;
                    }
                }
                if !scope.write_grants.is_empty() {
                    scope.write_grants.clear();
                    changed = true;
                }
                if changed {
                    tx.execute(
                        "UPDATE agent_grants SET scope=? WHERE id=?",
                        params![serde_json::to_string(&scope)?, id],
                    )?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn profile_group_changed_in_tx(
        tx: &rusqlite::Transaction<'_>,
        connection: &str,
    ) -> Result<()> {
        let clients = {
            let mut stmt = tx.prepare(
                "SELECT DISTINCT c.id FROM agent_clients c LEFT JOIN agent_grants g ON g.client=c.id AND g.connection=? LEFT JOIN agent_scope_policies s ON s.client=c.id AND s.scope_type='connection' AND s.scope_id=? WHERE g.id IS NOT NULL OR s.client IS NOT NULL",
            )?;
            stmt.query_map(params![connection, connection], |row| {
                row.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };
        if clients.is_empty() {
            return Ok(());
        }
        let global = policy(tx)?.settings;
        for client in clients {
            Self::reconcile_scope_grants(tx, &client, "connection", connection, &global)?;
            tx.execute(
                "UPDATE agent_clients SET generation=generation+1 WHERE id=?",
                [&client],
            )?;
        }
        Ok(())
    }

    pub(super) fn effective_scope_policy(
        db: &Connection,
        client: &str,
        connection: &str,
        global: &Policy,
    ) -> Result<Policy> {
        Ok(Self::scope_with_source(db, client, connection, global)?.0)
    }

    pub(super) fn scope_with_source(
        db: &Connection,
        client: &str,
        connection: &str,
        global: &Policy,
    ) -> Result<(Policy, &'static str)> {
        let group: Option<String> = db.query_row(
            "SELECT group_id FROM profiles WHERE id=?",
            [connection],
            |row| row.get(0),
        )?;
        let global_override = global.overrides.get(connection).copied();
        if global.paused || global_override == Some(Access::Deny) {
            let mut denied = scope_template(global.clone());
            denied.default_access = Access::Deny;
            denied.ceiling = Access::Deny;
            return Ok((denied, "global"));
        }
        let mut effective = scope_template(global.clone());
        if let Some(level) = global_override {
            effective.default_access = level;
        }
        let group_policy = if let Some(group) = group {
            let stored: Option<(String, bool)> = db.query_row(
                "SELECT settings,follows_parent FROM agent_scope_policies WHERE client=? AND scope_type='group' AND scope_id=?",
                params![client, group], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?;
            match stored {
                Some((settings, false)) => Some(serde_json::from_str::<Policy>(&settings)?),
                _ => None,
            }
        } else {
            None
        };
        let connection_policy: Option<(String, bool)> = db.query_row(
            "SELECT settings,follows_parent FROM agent_scope_policies WHERE client=? AND scope_type='connection' AND scope_id=?",
            params![client, connection], |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let connection_policy = match connection_policy {
            Some((settings, false)) => Some(serde_json::from_str::<Policy>(&settings)?),
            _ => None,
        };
        let mut source = "global";
        if let Some(group_policy) = group_policy {
            source = "group";
            effective.ceiling = effective.ceiling.min(group_policy.ceiling);
            effective.write = group_policy.write;
            effective.default_access = group_policy.default_access;
        }
        if let Some(connection_policy) = connection_policy {
            source = "connection";
            effective.ceiling = effective.ceiling.min(connection_policy.ceiling);
            effective.write = connection_policy.write;
            effective.default_access = connection_policy.default_access;
        }
        effective.paused = false;
        effective.overrides.clear();
        effective.sensitive_terms.clear();
        effective.ceiling = effective
            .ceiling
            .min(global.ceiling)
            .min(global_override.unwrap_or(Access::Query));
        if global.write == super::write::WritePolicy::Disabled {
            effective.write = super::write::WritePolicy::Disabled;
        }
        Ok((effective, source))
    }

    pub(crate) fn initialize_connection_scope_in_tx(
        tx: &rusqlite::Transaction<'_>,
        client: &str,
        connection: &str,
    ) -> Result<()> {
        let (settings, parent_revision, _) =
            Self::parent_scope_policy(tx, client, "connection", connection)?;
        tx.execute(
            "INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision) VALUES(?,'connection',?,?,0,?) ON CONFLICT(client,scope_type,scope_id) DO UPDATE SET settings=excluded.settings,parent_revision=excluded.parent_revision WHERE agent_scope_policies.revision=0 AND agent_scope_policies.follows_parent=0",
            params![client, connection, serde_json::to_string(&settings)?, parent_revision],
        )?;
        Ok(())
    }

    pub(crate) fn initialize_profile_scopes_in_tx(
        tx: &rusqlite::Transaction<'_>,
        connection: &str,
    ) -> Result<()> {
        let clients = tx
            .prepare("SELECT id FROM agent_clients")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for client in clients {
            Self::initialize_connection_scope_in_tx(tx, &client, connection)?;
        }
        Ok(())
    }

    pub(crate) fn detach_group_scopes_in_tx(
        tx: &rusqlite::Transaction<'_>,
        group: &str,
    ) -> Result<Vec<String>> {
        let connections = tx
            .prepare("SELECT id FROM profiles WHERE group_id=?")?
            .query_map([group], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let clients = tx
            .prepare("SELECT id FROM agent_clients")?
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for connection in &connections {
            for client in &clients {
                let (settings, parent_revision, _) =
                    Self::parent_scope_policy(tx, client, "connection", connection)?;
                tx.execute(
                    "INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision) VALUES(?,'connection',?,?,0,?) ON CONFLICT(client,scope_type,scope_id) DO UPDATE SET settings=excluded.settings,follows_parent=0,parent_revision=excluded.parent_revision,revision=agent_scope_policies.revision+1 WHERE agent_scope_policies.follows_parent=1",
                    params![client, connection, serde_json::to_string(&settings)?, parent_revision],
                )?;
            }
        }
        Ok(connections)
    }
    pub(super) fn effective_scope_access(
        db: &Connection,
        client: &str,
        connection: &str,
        global: &Policy,
    ) -> Result<Access> {
        Ok(Self::effective_scope_policy(db, client, connection, global)?.read_level())
    }
    #[cfg(test)]
    fn scoped_policy_allows(
        db: &Connection,
        client: &str,
        connection: &str,
        global: &Policy,
        query: bool,
    ) -> Result<bool> {
        let required = if query {
            Access::Query
        } else {
            Access::Structure
        };
        Ok(Self::effective_scope_access(db, client, connection, global)? >= required)
    }

    pub fn issue_agent_key(
        &self,
        name: &str,
        expires: Option<i64>,
        intent: &str,
    ) -> Result<IssuedKey> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let issued = Self::issue_key_in_tx(&tx, name, expires, intent)?;
        tx.commit()?;
        Ok(issued)
    }

    fn issue_key_in_tx(
        tx: &Connection,
        name: &str,
        expires: Option<i64>,
        intent: &str,
    ) -> Result<IssuedKey> {
        reserve_intent(tx, intent)?;
        let id = Uuid::new_v4().to_string();
        let token = insert_client(tx, &id, name, expires)?;
        tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision)
            SELECT ?1,'group',g.id,json_set(json_remove(p.settings,'$.overrides','$.sensitiveTerms'),'$.paused',json('false')),1,p.policy_revision FROM agent_groups g CROSS JOIN agent_policy p WHERE p.id=1", [&id])?;
        tx.execute("UPDATE agent_policy SET revision=revision+1,policy_revision=policy_revision+1 WHERE id=1", [])?;
        Ok(IssuedKey { id, token })
    }

    pub fn agent_http_config(&self) -> Result<(bool, u16)> {
        Ok(self
            .db()?
            .query_row("SELECT enabled,port FROM agent_http WHERE id=1", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?)
    }

    pub fn save_agent_http(&self, enabled: bool, port: u16, previous: (bool, u16)) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if tx.execute(
            "UPDATE agent_http SET enabled=?,port=? WHERE id=1 AND enabled=? AND port=?",
            params![enabled, port, previous.0, previous.1],
        )? != 1
        {
            return Err(invalid("接口设置已改变，请重新打开应用核对"));
        }
        let action = if enabled {
            "开启或调整本机接口"
        } else {
            "关闭本机接口"
        };
        tx.execute("INSERT INTO agent_changes(operation) VALUES(?)", [action])?;
        tx.commit()?;
        Ok(())
    }

    // 本机 stdio 和 HTTP 共用。没有授权的密钥可建立会话，所有工具调用仍逐次核对范围。
    pub fn agent_client_for_key(&self, token: &str) -> Result<String> {
        if token.len() != 64 {
            return Err(denied());
        }
        let mut db = self.db()?;
        let tx = db.transaction()?;
        if policy(&tx)?.settings.paused {
            return Err(denied());
        }
        tx.query_row("SELECT c.id FROM agent_clients c JOIN agent_credentials k ON k.client=c.id
            WHERE k.token_hash=? AND NOT c.paused AND (k.expires_at IS NULL OR k.expires_at>unixepoch())",
            [Sha256::digest(token.as_bytes()).as_slice()], |row| row.get(0)).map_err(|_| denied())
    }

    pub fn agent_policy(&self) -> Result<PolicySnapshot> {
        policy(&self.db()?)
    }

    // 即使该连接还没有任何授权，换目标也应使原窗口中的规则草稿失效。
    pub fn change_connection_rule(
        &self,
        connection: &str,
        target: &str,
        rule: &ConnectionRule,
        apply: bool,
    ) -> Result<Vec<Impact>> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(if apply {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        if crate::store::get_profile(&tx, connection)?.revision() != Some(target) {
            return Err(super::pairing_changed());
        }
        let mut current = policy(&tx)?;
        let previous = current.settings.clone();
        current.set_rule(connection, rule)?;
        let changes = Self::update_policy(&tx, &current.settings, &previous, apply)?;
        if apply {
            tx.commit()?;
        }
        Ok(changes)
    }

    // 预览和保存共用计算路径。授权增删也使策略预览过期。
    pub fn change_agent_policy(
        &self,
        settings: &Policy,
        revision: i64,
        apply: bool,
    ) -> Result<Vec<Impact>> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(if apply {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        })?;
        let current = policy(&tx)?;
        if revision != current.revision {
            return Err(invalid("授权或策略已修改，请刷新后重新预览"));
        }
        // 全局页只能恢复跟随。与预览版本、保存共用一个事务快照。
        let previous = &current.settings;
        if settings.overrides != previous.overrides
            && (settings.paused != previous.paused
                || settings.ceiling != previous.ceiling
                || settings.default_access != previous.default_access
                || settings.sensitive_terms != previous.sensitive_terms
                || settings.write != previous.write
                || settings
                    .overrides
                    .iter()
                    .any(|(id, level)| previous.overrides.get(id) != Some(level)))
        {
            return Err(invalid(
                "恢复跟随不能同时修改其他规则。请在编辑连接中调整独立权限。",
            ));
        }
        let changes = Self::update_policy(&tx, settings, &current.settings, apply)?;
        if apply {
            tx.commit()?;
        }
        Ok(changes)
    }

    pub(super) fn update_policy(
        tx: &rusqlite::Transaction<'_>,
        settings: &Policy,
        previous: &Policy,
        apply: bool,
    ) -> Result<Vec<Impact>> {
        if settings.sensitive_terms.len() > 50
            || settings.sensitive_terms.iter().any(|word| {
                word.trim().is_empty() || word.trim() != word || word.chars().count() > 64
            })
        {
            return Err(invalid("最多添加 50 个敏感词，每个词为 1 至 64 个字符"));
        }
        for key in settings.overrides.keys() {
            if !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=?)",
                [key],
                |row| row.get::<_, bool>(0),
            )? {
                return Err(invalid("连接已删除，请重新加载策略"));
            }
        }
        let mut changes = vec![];
        let rows = tx
            .prepare(
                "SELECT id,client,connection,scope FROM agent_grants ORDER BY client,connection",
            )?
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, client, connection, raw) in rows {
            let mut scope: StoredScope = serde_json::from_str(&raw)?;
            // 暂停只影响即时访问，不应把已保存的授权当成永久拒绝处理。
            let mut authorization_policy = settings.clone();
            authorization_policy.paused = false;
            let scope_policy =
                Self::effective_scope_policy(tx, &client, &connection, &authorization_policy)?;
            let level = scope_policy.level(&connection).min(settings.ceiling);
            let objects = scope
                .objects
                .iter()
                .filter(|obj| level == Access::Deny || (obj.query && level == Access::Structure))
                .map(|obj| {
                    format!(
                        "{}{}（{}）",
                        obj.schema
                            .as_deref()
                            .map(|s| format!("{s} / "))
                            .unwrap_or_default(),
                        obj.name,
                        obj.fields.join("、")
                    )
                })
                .collect::<Vec<_>>();
            if !objects.is_empty() {
                let action = if level == Access::Deny {
                    if apply {
                        tx.execute("DELETE FROM agent_grants WHERE id=?", [&id])?;
                    }
                    "撤销授权"
                } else {
                    if apply {
                        for object in &mut scope.objects {
                            object.query = false;
                        }
                        tx.execute(
                            "UPDATE agent_grants SET scope=? WHERE id=?",
                            params![serde_json::to_string(&scope)?, id],
                        )?;
                    }
                    "移除数据读取"
                };
                changes.push(Impact {
                    client: client.clone(),
                    connection: connection.clone(),
                    action,
                    objects,
                });
            }
            if !scope.write_grants.is_empty()
                && (level < Access::Query
                    || scope_policy.write == super::write::WritePolicy::Disabled)
            {
                let objects = scope
                    .write_grants
                    .iter()
                    .map(|grant| grant.object.clone())
                    .collect();
                if apply {
                    scope.write_grants.clear();
                    tx.execute(
                        "UPDATE agent_grants SET scope=? WHERE id=?",
                        params![serde_json::to_string(&scope)?, id],
                    )?;
                }
                changes.push(Impact {
                    client: client.clone(),
                    connection: connection.clone(),
                    action: "移除 Agent 写入",
                    objects,
                });
            }
            if settings.paused != previous.paused && level != Access::Deny {
                changes.push(Impact {
                    client,
                    connection,
                    action: if settings.paused {
                        "暂停访问"
                    } else {
                        "恢复保留的授权"
                    },
                    objects: scope.objects.iter().map(|o| o.name.clone()).collect(),
                });
            }
        }
        if apply {
            if settings.paused != previous.paused {
                let action = if settings.paused {
                    "暂停全部访问"
                } else {
                    "恢复全部访问"
                };
                tx.execute("INSERT INTO agent_changes(operation) VALUES(?)", [action])?;
            }
            if settings.paused != previous.paused
                || settings.default_access != previous.default_access
                || settings.ceiling != previous.ceiling
                || settings.overrides != previous.overrides
                || settings.write != previous.write
            {
                tx.execute("UPDATE agent_clients SET generation=generation+1", [])?;
            }
            if settings.default_access != previous.default_access
                || settings.ceiling != previous.ceiling
            {
                tx.execute(
                    "INSERT INTO agent_changes(operation) VALUES('修改全局规则')",
                    [],
                )?;
            }
            if settings.sensitive_terms != previous.sensitive_terms {
                tx.execute(
                    "INSERT INTO agent_changes(operation) VALUES('修改敏感词提示')",
                    [],
                )?;
            }
            for id in previous
                .overrides
                .keys()
                .chain(settings.overrides.keys())
                .collect::<std::collections::BTreeSet<_>>()
            {
                if settings.overrides.get(id) != previous.overrides.get(id) {
                    tx.execute(
                        "INSERT INTO agent_changes(connection,operation) VALUES(?,'修改连接规则')",
                        [id],
                    )?;
                }
            }
            tx.execute(
                "UPDATE agent_policy SET settings=?, revision=revision+1, policy_revision=policy_revision+1 WHERE id=1",
                [serde_json::to_string(settings)?],
            )?;
        }
        Ok(changes)
    }

    pub fn agent_clients(&self) -> Result<Vec<ClientInfo>> {
        let mut connection = self.db()?;
        let db = connection.transaction()?;
        let mut q = db.prepare("SELECT c.id,c.name,c.paused,k.expires_at,c.generation,
            (SELECT unixepoch(created_at) FROM agent_audit a WHERE a.grant_id=c.id ORDER BY a.id DESC LIMIT 1),
            (SELECT unixepoch(created_at) FROM agent_audit a WHERE a.grant_id=c.id AND a.succeeded ORDER BY a.id DESC LIMIT 1),
            (SELECT count(*) FROM agent_audit a WHERE a.grant_id=c.id AND NOT a.succeeded AND a.created_at >= datetime('now','-10 minutes')),
            count(p.id) FILTER (WHERE local.scope_id IS NULL AND grouped.scope_id IS NULL),
            count(p.id) FILTER (WHERE local.scope_id IS NULL AND grouped.scope_id IS NOT NULL),
            count(local.scope_id)
            FROM agent_clients c JOIN agent_credentials k ON k.client=c.id
            LEFT JOIN profiles p ON true
            LEFT JOIN agent_scope_policies local ON local.client=c.id AND local.scope_type='connection'
                AND local.scope_id=p.id AND NOT local.follows_parent
            LEFT JOIN agent_scope_policies grouped ON grouped.client=c.id AND grouped.scope_type='group'
                AND grouped.scope_id=p.group_id AND NOT grouped.follows_parent
            GROUP BY c.id ORDER BY c.name,c.id")?;
        let mut clients = q
            .query_map([], |r| {
                Ok(ClientInfo {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    note: String::new(),
                    paused: r.get(2)?,
                    expires_at: r.get(3)?,
                    generation: r.get(4)?,
                    last_used: r.get(5)?,
                    last_success: r.get(6)?,
                    recent_failures: r.get(7)?,
                    global_defaults: r.get(8)?,
                    group_defaults: r.get(9)?,
                    connection_defaults: r.get(10)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        desktop_keys::load_notes(&db, &mut clients)?;
        Ok(clients)
    }

    pub fn manage_agent_client(
        &self,
        id: &str,
        generation: i64,
        action: ClientAction,
        expires_at: Option<i64>,
    ) -> Result<Option<String>> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let token = Self::manage_client_in_tx(&tx, id, generation, action, expires_at)?;
        tx.commit()?;
        Ok(token)
    }

    fn manage_client_in_tx(
        tx: &Connection,
        id: &str,
        generation: i64,
        action: ClientAction,
        expires_at: Option<i64>,
    ) -> Result<Option<String>> {
        if tx.execute(
            "UPDATE agent_clients SET generation=generation+1 WHERE id=? AND generation=?",
            params![id, generation],
        )? == 0
        {
            return Err(invalid("客户端已变更，请刷新后重新确认"));
        }
        let mut token = None;
        let event = match action {
            ClientAction::Pause => "暂停密钥",
            ClientAction::Resume => "恢复密钥",
            ClientAction::Rotate => "重置密钥",
            ClientAction::Revoke => "撤销密钥",
        };
        tx.execute(
            "INSERT INTO agent_changes(client,operation) VALUES(?,?)",
            params![id, event],
        )?;
        match action {
            ClientAction::Pause | ClientAction::Resume => {
                tx.execute(
                    "UPDATE agent_clients SET paused=? WHERE id=?",
                    params![matches!(action, ClientAction::Pause), id],
                )?;
            }
            ClientAction::Rotate => token = Some(new_credential(tx, id, expires_at)?),
            ClientAction::Revoke => {
                tx.execute("DELETE FROM agent_clients WHERE id=?", [id])?;
            }
        }
        tx.execute("UPDATE agent_policy SET revision=revision+1", [])?;
        Ok(token)
    }

    pub(super) fn authorized(&self, id: &str, token: &str) -> Result<Authorized> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        Self::authorized_in_db(&tx, id, token)
    }

    pub(super) fn authorized_in_db(tx: &Connection, id: &str, token: &str) -> Result<Authorized> {
        let generation = Self::authenticate_agent_key(tx, id, token)?;
        let settings = policy(tx)?.settings;
        let mut grants = super::load_grants(tx, Some(id))?;
        let now: i64 = tx.query_row("SELECT unixepoch()", [], |row| row.get(0))?;
        grants.retain(|grant| grant.expires_at.is_none_or(|end| end > now));
        let mut available = Vec::with_capacity(grants.len());
        for mut grant in grants {
            let level = Self::effective_scope_access(tx, id, &grant.connection, &settings)?;
            if level == Access::Deny {
                continue;
            }
            if level == Access::Structure {
                for object in &mut grant.objects {
                    object.query = false;
                }
            }
            available.push(grant);
        }
        if available.is_empty() {
            return Err(denied());
        }
        Ok(Authorized {
            generation,
            grants: available,
        })
    }

    pub(super) fn authenticate_agent_key(tx: &Connection, id: &str, token: &str) -> Result<i64> {
        if id.len() != 36 || token.len() != 64 {
            return Err(denied());
        }
        let (hash, generation): (Vec<u8>, i64) = tx.query_row("SELECT k.token_hash,c.generation FROM agent_clients c
            JOIN agent_credentials k ON k.client=c.id WHERE c.id=? AND NOT c.paused AND (k.expires_at IS NULL OR k.expires_at>unixepoch())",
            [id], |r| Ok((r.get(0)?,r.get(1)?))).map_err(|_|denied())?;
        if !bool::from(
            hash.as_slice()
                .ct_eq(Sha256::digest(token.as_bytes()).as_slice()),
        ) {
            return Err(denied());
        }
        Ok(generation)
    }
}

fn validate_scope_type(scope_type: &str) -> Result<()> {
    if matches!(scope_type, "group" | "connection") {
        Ok(())
    } else {
        Err(invalid("授权范围类型无效"))
    }
}

#[cfg(test)]
mod scope_policy_tests {
    use super::*;

    #[test]
    fn client_policy_counts_follow_the_nearest_independent_scope() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let db = store.db().unwrap();
        insert_client(&db, "one", "One", None).unwrap();
        let counts = || {
            store
                .agent_clients()
                .unwrap()
                .into_iter()
                .map(|client| {
                    (
                        client.global_defaults,
                        client.group_defaults,
                        client.connection_defaults,
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(counts(), [(0, 0, 0)]);
        let group = store.create_agent_group("Reports").unwrap();
        db.execute(
            "INSERT INTO profiles(id,name,path,read_only,group_id) VALUES
            ('a','a','a',1,?1),('b','b','b',1,?1),('c','c','c',1,NULL)",
            [&group.id],
        )
        .unwrap();
        insert_client(&db, "two", "Two", None).unwrap();
        let settings = serde_json::to_string(&policy(&db).unwrap().settings).unwrap();
        db.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision)
            VALUES('one','connection','a',?1,0,0),('one','connection','b',?1,1,0)", [settings]).unwrap();
        assert_eq!(counts(), [(1, 1, 1), (3, 0, 0)]);
        db.execute(
            "UPDATE agent_scope_policies SET follows_parent=1 WHERE scope_type='connection'",
            [],
        )
        .unwrap();
        assert_eq!(counts(), [(1, 2, 0), (3, 0, 0)]);
        db.execute(
            "UPDATE agent_scope_policies SET follows_parent=1 WHERE scope_type='group'",
            [],
        )
        .unwrap();
        assert_eq!(counts(), [(3, 0, 0), (3, 0, 0)]);
    }

    #[test]
    fn member_batch_scales_without_partial_revocation_or_cross_key_changes() {
        for count in [10, 100] {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
            let group = store.create_agent_group("Reports").unwrap();
            let mut db = store.db().unwrap();
            let tx = db.transaction().unwrap();
            tx.execute_batch(
                "INSERT INTO agent_clients(id,name) VALUES ('one','One'),('two','Two');",
            )
            .unwrap();
            let mut targets = BTreeMap::new();
            for index in 0..count {
                let id = format!("db-{index:03}");
                tx.execute(
                    "INSERT INTO profiles(id,name,path,read_only,group_id) VALUES(?1,?1,?1,1,?2)",
                    params![id, group.id],
                )
                .unwrap();
                let profile = crate::store::get_profile(&tx, &id).unwrap();
                targets.insert(id.clone(), profile.revision().unwrap().to_owned());
                for key in ["one", "two"] {
                    tx.execute("INSERT INTO agent_grants(id,client,connection,scope) VALUES(?,?,?,?)", params![format!("{key}-{id}"),key,id,r#"{"objects":[{"name":"items","fields":["id"],"query":false}],"expires_at":null}"#]).unwrap();
                }
            }
            tx.commit().unwrap();
            let mut batch = GroupSelection {
                group: group.id,
                group_revision: group.revision,
                client: "one".into(),
                state_revision: policy(&db).unwrap().state_revision,
                action: MemberAction::Deny,
                targets,
            };
            let totals = |key: &str| {
                db.query_row("SELECT generation,(SELECT count(*) FROM agent_grants WHERE client=?1),(SELECT count(*) FROM agent_changes WHERE client=?1) FROM agent_clients WHERE id=?1", [key], |row| Ok((row.get::<_,i64>(0)?,row.get::<_,i64>(1)?,row.get::<_,i64>(2)?))).unwrap()
            };
            let initial = totals("one");
            assert_eq!(initial.1, count);
            assert_eq!(totals("two"), initial);
            let preview = store.change_group_members(&batch, false).unwrap();
            assert_eq!(preview.len() as i64, count);
            assert!(
                preview
                    .iter()
                    .all(|item| item.after == Access::Deny && item.changed)
            );
            assert_eq!(totals("one"), initial);
            let last = batch.targets.last_key_value().unwrap().0.clone();
            let previous = batch.targets.insert(last.clone(), "stale".into()).unwrap();
            assert!(store.change_group_members(&batch, true).is_err());
            assert_eq!(totals("one"), initial);
            assert_eq!(policy(&db).unwrap().state_revision, batch.state_revision);
            batch.targets.insert(last, previous);
            let saved = store.change_group_members(&batch, true).unwrap();
            assert_eq!(saved.len(), preview.len());
            assert!(saved.iter().all(|item| item.changed));
            assert_eq!(totals("one").1, 0);
            // 每个连接各有一次独立策略修改和一次实授撤销。
            let audited: i64 = db
                .query_row(
                    "SELECT count(*) FROM (
                    SELECT connection FROM agent_changes
                    WHERE client='one' AND connection IN (SELECT id FROM profiles WHERE group_id=?)
                    GROUP BY connection
                    HAVING sum(operation='修改分层授权规则')=1
                       AND sum(operation='撤销范围 · 1 个对象')=1
                 )",
                    [&batch.group],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(audited, count);
            assert_eq!(totals("one").2 - initial.2, 2 * count);
            assert_eq!(totals("two"), initial);
            batch.action = MemberAction::Follow;
            batch.state_revision = policy(&db).unwrap().state_revision;
            store.change_group_members(&batch, true).unwrap();
            assert_eq!(totals("one").1, 0);
            assert_eq!(totals("two"), initial);
        }
    }

    #[test]
    fn member_batch_is_atomic_and_scoped_to_reviewed_key_group_and_targets() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("Reports").unwrap();
        let db = store.db().unwrap();
        db.execute_batch("INSERT INTO agent_clients(id,name) VALUES ('one','One'),('two','Two');")
            .unwrap();
        for id in ["a", "b", "outside"] {
            db.execute(
                "INSERT INTO profiles(id,name,path,read_only,group_id) VALUES(?1,?1,?1,1,?2)",
                params![id, (id != "outside").then_some(&group.id)],
            )
            .unwrap();
        }
        let target = |id: &str| store.get(id).unwrap().revision().unwrap().to_owned();
        let mut batch = GroupSelection {
            group: group.id,
            group_revision: group.revision,
            client: "one".into(),
            state_revision: policy(&db).unwrap().state_revision,
            action: MemberAction::Deny,
            targets: BTreeMap::from([("a".into(), target("a")), ("b".into(), target("b"))]),
        };
        let level = |client: &str, id: &str| {
            store
                .agent_scope_policy(client, "connection", id)
                .unwrap()
                .settings
                .level(id)
        };
        let preview = store.change_group_members(&batch, false).unwrap();
        assert_eq!(preview.len(), 2);
        assert!(
            preview
                .iter()
                .all(|item| item.changed && item.after == Access::Deny)
        );
        assert_eq!(level("one", "a"), Access::Structure);
        batch.targets.insert("b".into(), "stale".into());
        assert!(store.change_group_members(&batch, true).is_err());
        assert_eq!(level("one", "a"), Access::Structure);
        batch.targets.insert("b".into(), target("b"));
        batch.targets.insert("outside".into(), target("outside"));
        assert!(store.change_group_members(&batch, true).is_err());
        batch.targets.remove("outside");
        assert_eq!(policy(&db).unwrap().state_revision, batch.state_revision);
        store.change_group_members(&batch, true).unwrap();
        assert_eq!(level("one", "a"), Access::Deny);
        assert_eq!(level("one", "b"), Access::Deny);
        assert_eq!(level("two", "a"), Access::Structure);
        assert!(store.change_group_members(&batch, true).is_err());
        batch.state_revision = policy(&db).unwrap().state_revision;
        batch.action = MemberAction::ReadOnly;
        store.change_group_members(&batch, true).unwrap();
        assert_eq!(level("one", "a"), Access::Query);
        batch.state_revision = policy(&db).unwrap().state_revision;
        batch.action = MemberAction::Follow;
        store
            .rename_agent_group(&batch.group, "Changed", batch.group_revision)
            .unwrap();
        assert!(store.change_group_members(&batch, true).is_err());
        batch.group_revision += 1;
        store.change_group_members(&batch, true).unwrap();
        assert_eq!(level("one", "a"), Access::Structure);
        batch.action = MemberAction::Copy;
        batch.state_revision = policy(&db).unwrap().state_revision;
        store.change_group_members(&batch, true).unwrap();
        assert!(
            !store
                .agent_scope_policy("one", "connection", "a")
                .unwrap()
                .follows_parent
        );
        db.execute("UPDATE agent_policy SET settings=json_set(settings,'$.paused',json('true')),revision=revision+1 WHERE id=1", []).unwrap();
        batch.state_revision = policy(&db).unwrap().state_revision;
        batch.action = MemberAction::ReadOnly;
        let preview = store.change_group_members(&batch, false).unwrap();
        assert!(preview.iter().all(|item| item.before == Access::Structure
            && item.after == Access::Query
            && item.write == super::super::write::WritePolicy::Disabled));
        assert_eq!(level("one", "a"), Access::Structure);
        store.change_group_members(&batch, true).unwrap();
        assert_eq!(level("one", "a"), Access::Query);
        let paused = policy(&db).unwrap().settings;
        assert!(paused.paused);
        assert_eq!(
            Store::effective_scope_access(&db, "one", "a", &paused).unwrap(),
            Access::Deny
        );
        assert_eq!(level("two", "a"), Access::Structure);
    }

    #[test]
    fn scoped_policy_isolated_per_key_and_uses_global_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("Reports").unwrap();
        let mut db = store.db().unwrap();
        let tx = db.transaction().unwrap();
        for (id, name) in [("key-one", "One"), ("key-two", "Two")] {
            tx.execute(
                "INSERT INTO agent_clients(id,name) VALUES(?,?)",
                params![id, name],
            )
            .unwrap();
        }
        tx.execute("INSERT INTO profiles(id,name,path,read_only,file_driver,group_id) VALUES('conn','Conn','unused',1,'sqlite',?)", [&group.id]).unwrap();
        let global = policy(&tx).unwrap();
        for key in ["key-one", "key-two"] {
            tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision) VALUES(?,'group',?,?,1,?)",
                params![key,group.id,serde_json::to_string(&global.settings).unwrap(),global.revision]).unwrap();
        }
        tx.commit().unwrap();
        let snapshot = store
            .agent_scope_policy("key-one", "group", &group.id)
            .unwrap();
        let mut restricted = snapshot.settings;
        restricted.default_access = Access::Deny;
        store
            .change_agent_scope_policy(
                "key-one",
                "group",
                &group.id,
                &ScopePolicyUpdate {
                    settings: restricted,
                    revision: snapshot.revision,
                    follows_parent: false,
                    parent_revision: snapshot.parent_revision,
                    parent_scope_id: snapshot.parent_scope_id.clone(),
                    target_revision: None,
                },
            )
            .unwrap();
        let db = store.db().unwrap();
        let global = policy(&db).unwrap().settings;
        assert!(!Store::scoped_policy_allows(&db, "key-one", "conn", &global, false).unwrap());
        assert!(Store::scoped_policy_allows(&db, "key-two", "conn", &global, false).unwrap());
        assert!(!Store::scoped_policy_allows(&db, "key-one", "conn", &global, true).unwrap());
    }

    #[test]
    fn lower_scope_denial_is_key_and_connection_local_and_global_ceiling_is_absolute() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let first_group = store.create_agent_group("Restricted").unwrap();
        let second_group = store.create_agent_group("Allowed").unwrap();
        let mut db = store.db().unwrap();
        let tx = db.transaction().unwrap();
        for key in ["key-one", "key-two"] {
            tx.execute(
                "INSERT INTO agent_clients(id,name) VALUES(?,?)",
                params![key, key],
            )
            .unwrap();
        }
        for (id, group) in [
            ("conn-one", &first_group.id),
            ("conn-two", &second_group.id),
        ] {
            tx.execute("INSERT INTO profiles(id,name,path,read_only,file_driver,group_id) VALUES(?,?,?,1,'sqlite',?)", params![id,id,"unused",group]).unwrap();
        }
        let global = policy(&tx).unwrap();
        let mut denied_policy = global.settings.clone();
        denied_policy.default_access = Access::Deny;
        for client in ["key-one", "key-two"] {
            for group in [&first_group.id, &second_group.id] {
                let settings = if client == "key-one" && group == &first_group.id {
                    &denied_policy
                } else {
                    &global.settings
                };
                tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings) VALUES(?,'group',?,?)", params![client,group,serde_json::to_string(settings).unwrap()]).unwrap();
            }
        }
        tx.commit().unwrap();
        let db = store.db().unwrap();
        let global = policy(&db).unwrap().settings;
        assert!(!Store::scoped_policy_allows(&db, "key-one", "conn-one", &global, false).unwrap());
        assert!(Store::scoped_policy_allows(&db, "key-one", "conn-two", &global, false).unwrap());
        assert!(Store::scoped_policy_allows(&db, "key-two", "conn-one", &global, false).unwrap());
        let mut capped = global.clone();
        capped.ceiling = Access::Structure;
        assert!(!Store::scoped_policy_allows(&db, "key-two", "conn-two", &capped, true).unwrap());
    }

    #[test]
    fn connection_following_group_reports_effective_group_or_global_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("Reports").unwrap();
        let db = store.db().unwrap();
        db.execute("INSERT INTO agent_clients(id,name) VALUES('key','Key')", [])
            .unwrap();
        db.execute("INSERT INTO profiles(id,name,path,read_only,file_driver,group_id) VALUES('conn','Conn','unused',1,'sqlite',?)", [&group.id]).unwrap();
        let group_snapshot = store.agent_scope_policy("key", "group", &group.id).unwrap();
        let connection_snapshot = store
            .agent_scope_policy("key", "connection", "conn")
            .unwrap();
        assert_eq!(
            connection_snapshot.settings.default_access,
            group_snapshot.settings.default_access
        );
        assert_eq!(connection_snapshot.parent_revision, group_snapshot.revision);
        assert_eq!(
            group_snapshot.parent_revision,
            store.agent_policy().unwrap().revision
        );
    }

    #[test]
    fn stale_scoped_policy_revision_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("Reports").unwrap();
        let mut db = store.db().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO agent_clients(id,name) VALUES('key','Key')", [])
            .unwrap();
        tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings) SELECT 'key','group',?,settings FROM agent_policy WHERE id=1", [&group.id]).unwrap();
        tx.commit().unwrap();
        let snapshot = store.agent_scope_policy("key", "group", &group.id).unwrap();
        store
            .change_agent_scope_policy(
                "key",
                "group",
                &group.id,
                &ScopePolicyUpdate {
                    settings: {
                        let mut settings = snapshot.settings.clone();
                        settings.default_access = Access::Deny;
                        settings
                    },
                    revision: snapshot.revision,
                    follows_parent: false,
                    parent_revision: snapshot.parent_revision,
                    parent_scope_id: snapshot.parent_scope_id.clone(),
                    target_revision: None,
                },
            )
            .unwrap();
        assert!(
            store
                .change_agent_scope_policy(
                    "key",
                    "group",
                    &group.id,
                    &ScopePolicyUpdate {
                        settings: snapshot.settings.clone(),
                        revision: snapshot.revision,
                        follows_parent: false,
                        parent_revision: snapshot.parent_revision,
                        parent_scope_id: snapshot.parent_scope_id.clone(),
                        target_revision: None,
                    }
                )
                .is_err()
        );
    }

    #[test]
    fn tightening_group_policy_revokes_or_downgrades_only_its_key_grants() {
        for paused in [false, true] {
            check_group_tightening(paused);
        }
    }

    fn check_group_tightening(paused: bool) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("Reports").unwrap();
        let mut db = store.db().unwrap();
        let tx = db.transaction().unwrap();
        for key in ["key-one", "key-two"] {
            tx.execute(
                "INSERT INTO agent_clients(id,name) VALUES(?,?)",
                params![key, key],
            )
            .unwrap();
        }
        tx.execute("INSERT INTO profiles(id,name,path,read_only,file_driver,group_id) VALUES('conn','Conn','unused',1,'sqlite',?)", [&group.id]).unwrap();
        let global = policy(&tx).unwrap();
        for key in ["key-one", "key-two"] {
            tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision) VALUES(?,'group',?,?,1,?)", params![key,group.id,serde_json::to_string(&global.settings).unwrap(),global.revision]).unwrap();
            tx.execute("INSERT INTO agent_grants(id,client,connection,scope) VALUES(?,?, 'conn', ?)", params![format!("grant-{key}"),key,r#"{"objects":[{"name":"items","fields":["id"],"query":true}],"expires_at":null}"#]).unwrap();
        }
        tx.commit().unwrap();
        if paused {
            db.execute("UPDATE agent_policy SET settings=json_set(settings,'$.paused',json('true')),revision=revision+1 WHERE id=1", []).unwrap();
        }

        let snapshot = store
            .agent_scope_policy("key-one", "group", &group.id)
            .unwrap();
        let mut structure_only = snapshot.settings;
        structure_only.default_access = Access::Structure;
        store
            .change_agent_scope_policy(
                "key-one",
                "group",
                &group.id,
                &ScopePolicyUpdate {
                    settings: structure_only,
                    revision: snapshot.revision,
                    follows_parent: false,
                    parent_revision: snapshot.parent_revision,
                    parent_scope_id: snapshot.parent_scope_id.clone(),
                    target_revision: None,
                },
            )
            .unwrap();
        let db = store.db().unwrap();
        let one: String = db
            .query_row(
                "SELECT scope FROM agent_grants WHERE id='grant-key-one'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let two: String = db
            .query_row(
                "SELECT scope FROM agent_grants WHERE id='grant-key-two'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!serde_json::from_str::<StoredScope>(&one).unwrap().objects[0].query);
        assert!(serde_json::from_str::<StoredScope>(&two).unwrap().objects[0].query);

        let snapshot = store
            .agent_scope_policy("key-one", "group", &group.id)
            .unwrap();
        let mut denied = snapshot.settings;
        denied.default_access = Access::Deny;
        store
            .change_agent_scope_policy(
                "key-one",
                "group",
                &group.id,
                &ScopePolicyUpdate {
                    settings: denied,
                    revision: snapshot.revision,
                    follows_parent: false,
                    parent_revision: snapshot.parent_revision,
                    parent_scope_id: snapshot.parent_scope_id.clone(),
                    target_revision: None,
                },
            )
            .unwrap();
        let db = store.db().unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM agent_grants WHERE id='grant-key-one'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM agent_grants WHERE id='grant-key-two'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn following_connection_tracks_effective_group_then_global_policy() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("Reports").unwrap();
        let mut db = store.db().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO agent_clients(id,name) VALUES('key','Key')", [])
            .unwrap();
        tx.execute("INSERT INTO profiles(id,name,path,read_only,file_driver,group_id) VALUES('conn','Conn','unused',1,'sqlite',?)", [&group.id]).unwrap();
        let global = policy(&tx).unwrap();
        tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision) VALUES('key','group',?,?,1,?)", params![group.id,serde_json::to_string(&global.settings).unwrap(),global.revision]).unwrap();
        tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision) VALUES('key','connection','conn',?,1,?)", params![serde_json::to_string(&global.settings).unwrap(),global.revision]).unwrap();
        tx.commit().unwrap();
        let mut restricted = global.settings.clone();
        restricted.default_access = Access::Deny;
        let snapshot = store.agent_scope_policy("key", "group", &group.id).unwrap();
        store
            .change_agent_scope_policy(
                "key",
                "group",
                &group.id,
                &ScopePolicyUpdate {
                    settings: restricted,
                    revision: snapshot.revision,
                    follows_parent: false,
                    parent_revision: snapshot.parent_revision,
                    parent_scope_id: snapshot.parent_scope_id.clone(),
                    target_revision: None,
                },
            )
            .unwrap();
        let db = store.db().unwrap();
        let current_global = policy(&db).unwrap().settings;
        assert!(!Store::scoped_policy_allows(&db, "key", "conn", &current_global, false).unwrap());
    }

    #[test]
    fn connection_write_policy_overrides_group_default_but_global_disable_is_hard_cap() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("Writes").unwrap();
        let db = store.db().unwrap();
        db.execute("INSERT INTO agent_clients(id,name) VALUES('key','Key')", [])
            .unwrap();
        db.execute("INSERT INTO profiles(id,name,path,read_only,file_driver,group_id) VALUES('conn','Conn','unused',1,'sqlite',?)", [&group.id]).unwrap();
        let mut global = policy(&db).unwrap().settings;
        global.write = super::super::write::WritePolicy::Confirm;
        db.execute(
            "UPDATE agent_policy SET settings=? WHERE id=1",
            [serde_json::to_string(&global).unwrap()],
        )
        .unwrap();

        let mut group_settings = global.clone();
        group_settings.write = super::super::write::WritePolicy::Disabled;
        db.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent) VALUES('key','group',?,?,0)", params![group.id,serde_json::to_string(&group_settings).unwrap()]).unwrap();
        let mut connection_settings = global.clone();
        connection_settings.write = super::super::write::WritePolicy::Allow;
        db.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent) VALUES('key','connection','conn',?,0)", [serde_json::to_string(&connection_settings).unwrap()]).unwrap();

        let effective = Store::effective_scope_policy(&db, "key", "conn", &global).unwrap();
        assert_eq!(effective.write, super::super::write::WritePolicy::Allow);

        global.write = super::super::write::WritePolicy::Disabled;
        let effective = Store::effective_scope_policy(&db, "key", "conn", &global).unwrap();
        assert_eq!(effective.write, super::super::write::WritePolicy::Disabled);
    }

    #[test]
    fn group_reconciliation_respects_global_ceiling_and_never_restores_revoked_query() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("Analytics").unwrap();
        let mut db = store.db().unwrap();
        let tx = db.transaction().unwrap();
        tx.execute("INSERT INTO agent_clients(id,name) VALUES('key','Key')", [])
            .unwrap();
        tx.execute("INSERT INTO profiles(id,name,path,read_only,file_driver,group_id) VALUES('conn','Conn','unused',1,'sqlite',?)", [&group.id]).unwrap();
        let global = policy(&tx).unwrap();
        let mut group_settings = global.settings.clone();
        group_settings.default_access = Access::Structure;
        tx.execute("INSERT INTO agent_scope_policies(client,scope_type,scope_id,settings,follows_parent,parent_revision) VALUES('key','group',?,?,0,?)", params![group.id,serde_json::to_string(&group_settings).unwrap(),global.revision]).unwrap();
        tx.execute(
            "INSERT INTO agent_grants(id,client,connection,scope) VALUES('grant','key','conn',?)",
            [r#"{"objects":[{"name":"items","fields":["id"],"query":true}],"expires_at":null}"#],
        )
        .unwrap();
        let mut global_settings = global.settings.clone();
        global_settings.ceiling = Access::Structure;
        tx.execute(
            "UPDATE agent_policy SET settings=? WHERE id=1",
            [serde_json::to_string(&global_settings).unwrap()],
        )
        .unwrap();
        tx.commit().unwrap();

        let current_global = store.agent_policy().unwrap().settings;
        let snapshot = store.agent_scope_policy("key", "group", &group.id).unwrap();
        let mut widened_group = snapshot.settings.clone();
        widened_group.default_access = Access::Query;
        widened_group.ceiling = Access::Query;
        store
            .change_agent_scope_policy(
                "key",
                "group",
                &group.id,
                &ScopePolicyUpdate {
                    settings: widened_group,
                    revision: snapshot.revision,
                    follows_parent: false,
                    parent_revision: snapshot.parent_revision,
                    parent_scope_id: snapshot.parent_scope_id.clone(),
                    target_revision: None,
                },
            )
            .unwrap();

        let db = store.db().unwrap();
        assert_eq!(
            Store::effective_scope_access(&db, "key", "conn", &current_global).unwrap(),
            Access::Structure
        );
        let raw: String = db
            .query_row("SELECT scope FROM agent_grants WHERE id='grant'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(!serde_json::from_str::<StoredScope>(&raw).unwrap().objects[0].query);

        let global = store.agent_policy().unwrap();
        let mut widened_global = global.settings.clone();
        widened_global.ceiling = Access::Query;
        store
            .change_agent_policy(&widened_global, global.revision, true)
            .unwrap();
        let db = store.db().unwrap();
        let raw: String = db
            .query_row("SELECT scope FROM agent_grants WHERE id='grant'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(!serde_json::from_str::<StoredScope>(&raw).unwrap().objects[0].query);
    }
}
