//! 管理预览和两种 MCP 传输共用这一份本地判定。这里不打开业务文件或取凭据。
use super::{
    Grant, Session, denied, desktop, invalid, load_grants,
    policy::{self, Access, Authorized},
};
use crate::{AdapterId, Profile, Result, Store};
use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Read {
    Off,
    List,
    Structure,
    Query,
}
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    All,
    Connected,
    Selected,
    None,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Selection {
    pub mode: Mode,
    pub groups: Vec<String>,
    pub connections: Vec<String>,
}
impl Selection {
    fn includes(&self, p: &Profile) -> bool {
        match self.mode {
            Mode::None => false,
            Mode::Selected => {
                self.connections.contains(&p.id)
                    || p.group_id.as_ref().is_some_and(|g| self.groups.contains(g))
            }
            _ => true,
        }
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rule {
    pub client: Option<String>,
    pub kind: String,
    pub id: String,
    pub visible: Option<Selection>,
    pub operate: Option<Selection>,
    pub read: Option<Read>,
    pub deny: bool,
    pub by_name: bool,
    pub future_fields: bool,
    #[serde(default)]
    pub confirm_target: bool,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Decision {
    pub client: String,
    pub connection: String,
    pub read: Read,
    pub visible: bool,
    pub connected: bool,
    pub unknown: bool,
    pub source: String,
    pub reason: &'static str,
    pub verified: bool,
    #[serde(skip)]
    name: String,
    #[serde(skip)]
    driver: AdapterId,
    #[serde(skip)]
    candidate: bool,
    #[serde(skip)]
    session: String,
}
#[derive(Serialize)]
pub struct Snapshot {
    pub revision: i64,
    pub rules: Vec<Rule>,
    pub decisions: Vec<Decision>,
}
struct Evaluation {
    decisions: Vec<Decision>,
    grants: Vec<Grant>,
    generation: i64,
}
struct DecisionEngine<'a> {
    db: &'a Connection,
    policy: policy::PolicySnapshot,
    rules: Vec<Rule>,
}
impl<'a> DecisionEngine<'a> {
    fn new(db: &'a Connection) -> Result<Self> {
        let raw=db.prepare("SELECT rule FROM agent_rules ORDER BY CASE kind WHEN 'global' THEN 0 WHEN 'key' THEN 1 WHEN 'group' THEN 2 ELSE 3 END,client,resource")?.query_map([],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(Self {
            db,
            policy: policy::policy(db)?,
            rules: raw
                .iter()
                .map(|v| serde_json::from_str(v))
                .collect::<serde_json::Result<_>>()?,
        })
    }
    fn evaluate(&self, id: &str, target: Option<&str>) -> Result<Evaluation> {
        let db = self.db;
        let (generation,active,now):(i64,bool,i64)=db.query_row("SELECT c.generation,NOT c.paused AND (k.expires_at IS NULL OR k.expires_at>unixepoch()),unixepoch() FROM agent_clients c JOIN agent_credentials k ON k.client=c.id WHERE c.id=?",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(|_|denied())?;
        let global = &self.policy.settings;
        let mut exact: HashMap<_, _> = load_grants(db, Some(id), target)?
            .into_iter()
            .map(|g| (g.connection.clone(), g))
            .collect();
        let mut result = Evaluation {
            generation,
            decisions: vec![],
            grants: vec![],
        };
        let mut stmt=db.prepare("SELECT p.id,t.epoch,t.blocked,t.file_identity,EXISTS(SELECT 1 FROM agent_revocations r WHERE r.connection=p.id AND r.client=?) FROM profiles p JOIN agent_targets t ON t.connection=p.id WHERE (?2 IS NULL OR p.id=?2) ORDER BY p.name,p.id")?;
        let mut rows = stmt.query(params![id, target])?;
        while let Some(row) = rows.next()? {
            let connection: String = row.get(0)?;
            let epoch: i64 = row.get(1)?;
            let blocked: bool = row.get(2)?;
            let file: Option<String> = row.get(3)?;
            let revoked: bool = row.get(4)?;
            let profile = crate::store::get_profile(db, &connection)?;
            let adapter = profile.adapter();
            let mut grant = exact.remove(&connection);
            let (scope, _) = Store::scope_with_source(db, id, &connection, global)?;
            let mut level = Read::Off;
            let mut source = "global";
            let (mut by_name, mut future) = (false, false);
            let (mut visible, mut operate) = (true, true);
            let (mut visible_online, mut operate_online) = (false, false);
            let mut hidden = false;
            for rule in &self.rules {
                if rule.client.as_deref().is_some_and(|key| key != id)
                    || !match rule.kind.as_str() {
                        "global" | "key" => true,
                        "group" => profile.group_id.as_ref() == Some(&rule.id),
                        "connection" => rule.id == connection,
                        _ => return Err(denied()),
                    }
                {
                    continue;
                }
                hidden |= rule.deny;
                if let Some(sel) = &rule.visible {
                    visible &= sel.includes(&profile);
                    visible_online |= sel.mode == Mode::Connected;
                }
                if let Some(sel) = &rule.operate {
                    operate &= sel.includes(&profile);
                    operate_online |= sel.mode == Mode::Connected;
                }
                if let Some(read) = rule.read {
                    level = read;
                    source = &rule.kind;
                    by_name = rule.by_name;
                    future = rule.future_fields;
                }
            }
            let mut reason = "";
            if let Some(g) = &grant {
                let fine = match scope.read_level() {
                    Access::Deny => Read::Off,
                    Access::Structure => Read::Structure,
                    Access::Query
                        if g.objects.iter().any(|o| o.query)
                            && adapter.agent_query
                            && (!adapter.agent_query_by_name || g.by_name) =>
                    {
                        Read::Query
                    }
                    _ => Read::Structure,
                };
                // 精确授权是连接上的明确选择。上级关闭预设不等于封禁。
                level = if source == "connection" {
                    level.min(fine)
                } else {
                    fine
                };
                source = "exact";
                if !g.permits_structure(adapter)
                    || (adapter.id == AdapterId::Duckdb && g.duck_file.is_none())
                {
                    level = Read::Off;
                    reason = "需重新配对";
                }
            } else if level >= Read::Structure {
                if !matches!(adapter.id, AdapterId::Sqlite | AdapterId::Duckdb) || file.is_none() {
                    level = Read::List;
                    reason = "需精确授权";
                } else if level == Read::Query && !by_name {
                    level = Read::Structure;
                    reason = "需按名称确认";
                }
            }
            level = level.min(match scope.ceiling {
                Access::Deny => Read::Off,
                Access::Structure => Read::Structure,
                Access::Query => Read::Query,
            });
            let restriction = if blocked && grant.is_none() {
                Some("目标待确认")
            } else if !active || global.paused {
                Some("密钥不可用或全局暂停")
            } else if hidden || revoked {
                Some("明确禁止")
            } else if !visible {
                Some("不在可见范围")
            } else if grant
                .as_ref()
                .and_then(|g| g.expires_at)
                .is_some_and(|t| t <= now)
            {
                Some("授权已过期")
            } else if level == Read::Off {
                Some("未开放读取")
            } else {
                None
            };
            let candidate = restriction.is_none();
            if let Some(r) = restriction {
                reason = r;
                level = Read::Off;
            }
            let proof = if !candidate {
                desktop::DesktopProof::default()
            } else if !desktop::can_verify(&profile) {
                desktop::DesktopProof {
                    session: None,
                    unknown: true,
                }
            } else {
                desktop::proof(db, &connection)?
            };
            let connected = proof.session.is_some();
            if candidate && visible_online && !connected {
                level = Read::Off;
                reason = if proof.unknown {
                    "桌面状态未知"
                } else {
                    "桌面未连接"
                };
            }
            if level >= Read::Structure && (!operate || operate_online && !connected) {
                level = Read::List;
                reason = "不在操作范围";
            }
            let session = proof.session.unwrap_or_default();
            if level >= Read::Structure {
                if grant.is_none() {
                    let mut dynamic = Grant::from_storage(
                        format!("dynamic:{id}:{connection}"),
                        id.into(),
                        String::new(),
                        connection.clone(),
                        r#"{"objects":[],"expires_at":null}"#,
                    )?;
                    let identity = serde_json::from_str(file.as_deref().ok_or_else(denied)?)?;
                    if adapter.id == AdapterId::Duckdb {
                        dynamic.duck_file = Some(identity);
                        dynamic.duck_file_bound = true;
                    }
                    dynamic.dynamic = Some(super::binding::Dynamic {
                        epoch,
                        query: level == Read::Query,
                        future,
                        terms: global.sensitive_terms.clone(),
                        file: identity,
                    });
                    dynamic.by_name = level == Read::Query;
                    grant = Some(dynamic);
                }
                let mut g = grant.ok_or_else(denied)?;
                if visible_online || operate_online {
                    g.desktop_session = session.clone();
                }
                g.permit = format!(
                    "{}:{}:{}:{}:{}",
                    generation, self.policy.state_revision, epoch, g.id, g.desktop_session
                );
                if level != Read::Query {
                    for o in &mut g.objects {
                        o.query = false;
                    }
                    g.write_grants.clear();
                }
                if profile.read_only || scope.write == super::write::WritePolicy::Disabled {
                    g.write_grants.clear();
                }
                result.grants.push(g);
            }
            result.decisions.push(Decision {
                client: id.into(),
                connection,
                read: level,
                visible: level != Read::Off,
                connected,
                unknown: proof.unknown,
                source: source.into(),
                reason,
                verified: false,
                name: profile.name,
                driver: adapter.id,
                candidate,
                session,
            });
        }
        Ok(result)
    }
    fn snapshot(self) -> Result<Snapshot> {
        let clients = self
            .db
            .prepare("SELECT client FROM agent_credentials ORDER BY client")?
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut decisions = vec![];
        for key in clients {
            decisions.extend(self.evaluate(&key, None)?.decisions);
        }
        Ok(Snapshot {
            revision: self.policy.state_revision,
            rules: self.rules,
            decisions,
        })
    }
}
impl Store {
    pub(super) fn authorized_for_client(
        db: &Connection,
        id: &str,
        target: Option<&str>,
    ) -> Result<Authorized> {
        let engine = DecisionEngine::new(db)?;
        if engine.policy.settings.paused || !db.query_row("SELECT EXISTS(SELECT 1 FROM agent_clients c JOIN agent_credentials k ON k.client=c.id WHERE c.id=? AND NOT c.paused AND (k.expires_at IS NULL OR k.expires_at>unixepoch()))",[id],|r|r.get::<_,bool>(0))? {return Err(denied());}
        let result = engine.evaluate(id, target)?;
        Ok(Authorized {
            generation: result.generation,
            grants: result.grants,
        })
    }
    pub(super) fn decisions_in_db(db: &Connection) -> Result<Vec<Decision>> {
        Ok(DecisionEngine::new(db)?.snapshot()?.decisions)
    }
    pub(super) fn write_permits(
        db: &Connection,
        client: &str,
    ) -> Result<std::collections::HashSet<String>> {
        Ok(DecisionEngine::new(db)?
            .evaluate(client, None)?
            .grants
            .into_iter()
            .filter(|g| !g.write_grants.is_empty())
            .map(|g| g.permit)
            .collect())
    }
    pub fn agent_rules(&self) -> Result<Snapshot> {
        let mut db = self.db()?;
        let tx = db.transaction()?;
        DecisionEngine::new(&tx)?.snapshot()
    }
    pub fn change_agent_rule(
        &self,
        mut rule: Rule,
        revision: i64,
        apply: bool,
    ) -> Result<Snapshot> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if policy::policy(&tx)?.state_revision != revision {
            return Err(invalid("权限或目标已变化，请刷新后重新预览"));
        }
        let client = rule.client.as_deref().unwrap_or_default();
        if rule.client.is_some()
            && !tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_clients WHERE id=?)",
                [client],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(denied());
        }
        let resource = client.is_empty() && rule.kind != "global";
        let valid = match rule.kind.as_str() {
            "global" => client.is_empty() && rule.id.is_empty(),
            "key" => !client.is_empty() && rule.id.is_empty(),
            "connection" => tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=?)",
                [&rule.id],
                |r| r.get(0),
            )?,
            "group" => tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_groups WHERE id=?)",
                [&rule.id],
                |r| r.get(0),
            )?,
            _ => false,
        };
        let inherit = rule.visible.is_none() && rule.operate.is_none() && rule.read.is_none();
        if !valid
            || resource && !inherit
            || rule.confirm_target && !(resource && rule.kind == "connection")
        {
            return Err(invalid("规则目标无效"));
        }
        for selection in [&rule.visible, &rule.operate].into_iter().flatten() {
            if selection.mode == Mode::Selected
                && selection.groups.is_empty()
                && selection.connections.is_empty()
            {
                return Err(invalid("请选择分组或连接"));
            }
            for (ids, sql) in [
                (
                    &selection.groups,
                    "SELECT EXISTS(SELECT 1 FROM agent_groups WHERE id=?)",
                ),
                (
                    &selection.connections,
                    "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=?)",
                ),
            ] {
                for id in ids {
                    if !tx.query_row(sql, [id], |r| r.get::<_, bool>(0))? {
                        return Err(invalid("范围已变化，请重新选择"));
                    }
                }
            }
        }
        if rule.confirm_target {
            tx.execute(
                "UPDATE agent_targets SET blocked=0 WHERE connection=?",
                [&rule.id],
            )?;
            rule.confirm_target = false;
        }
        if inherit && !rule.deny {
            tx.execute(
                "DELETE FROM agent_rules WHERE client=? AND kind=? AND resource=?",
                params![client, rule.kind, rule.id],
            )?;
        } else {
            tx.execute("INSERT INTO agent_rules VALUES(?,?,?,?) ON CONFLICT(client,kind,resource) DO UPDATE SET rule=excluded.rule",params![client,rule.kind,rule.id,serde_json::to_string(&rule)?])?;
        }
        tx.execute(
            "UPDATE agent_policy SET revision=revision+1,policy_revision=policy_revision+1",
            [],
        )?;
        tx.execute(
            "INSERT INTO agent_changes(client,connection,operation) VALUES(?,?,?)",
            params![
                rule.client,
                (rule.kind == "connection").then_some(&rule.id),
                if rule.deny {
                    "禁止 MCP 访问"
                } else {
                    "调整动态读取规则"
                }
            ],
        )?;
        let mut snapshot = DecisionEngine::new(&tx)?.snapshot()?;
        if apply {
            tx.commit()?;
        } else {
            tx.rollback()?;
            snapshot.revision = revision;
        }
        Ok(snapshot)
    }
}
impl Session {
    pub fn read_permit(&self, connection: &str) -> Result<String> {
        self.store
            .authorized(&self.id, &self.token, Some(connection))?
            .grants
            .into_iter()
            .find(|g| g.connection == connection)
            .map(|g| g.permit)
            .ok_or_else(denied)
    }
    // 游标预检早于 read_page；未进入正常读取路径的拒绝也应留下脱敏审计。
    pub fn page_permit(&self, connection: &str) -> Result<String> {
        let permit = self.read_permit(connection);
        if permit.is_err() {
            self.store
                .record_agent_call(&self.id, "", "read_records", false, 0, None)?;
        }
        permit
    }
    pub async fn connections(&self, connected: bool) -> Result<serde_json::Value> {
        let project = || -> Result<_> {
            let mut db = self.store.db()?;
            let tx = db.transaction()?;
            let engine = DecisionEngine::new(&tx)?;
            if engine.policy.settings.paused {
                return Err(denied());
            }
            let generation = Store::authenticate_agent_key(&tx, &self.id, &self.token)?;
            let mut rows = vec![];
            let mut sessions = vec![];
            let mut complete = true;
            for d in engine.evaluate(&self.id, None)?.decisions {
                if !d.candidate {
                    continue;
                }
                complete &= !d.unknown;
                if !d.visible || connected && !d.connected {
                    continue;
                }
                sessions.push(d.session);
                rows.push(serde_json::json!({"id":d.connection,"name":d.name,"driver":d.driver,"query":d.read==Read::Query,"read":d.read,"connected":d.connected,"unknown":d.unknown}));
            }
            Ok((
                generation,
                engine.policy.state_revision,
                sessions,
                serde_json::json!({"connections":rows,"complete":complete}),
            ))
        };
        let result = project()?;
        self.store
            .record_agent_call(&self.id, "", "list_connections", true, 0, None)?;
        if result != project()? {
            return Err(denied());
        }
        Ok(result.3)
    }
}
