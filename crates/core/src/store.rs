use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::{Error, NetworkTarget, Result, duck, meilisearch, redis_store, sqlite};

// 只在工作区保留空文件。同名文件可能已被另一进程打开，释放句柄时不能删除它。
pub(crate) fn lock_write(workspace: &Path, directory: &str, key: &str, busy: &str) -> Result<File> {
    try_workspace_lock(workspace, directory, key)?.ok_or_else(|| Error::Invalid(busy.into()))
}

fn try_workspace_lock(workspace: &Path, directory: &str, key: &str) -> Result<Option<File>> {
    let directory = workspace.with_file_name(directory);
    std::fs::create_dir_all(&directory)?;
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(key.as_bytes()));
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(format!("{digest}.lock")))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error.into()),
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileDriver {
    #[default]
    Sqlite,
    Duckdb,
}

impl FileDriver {
    fn id(self) -> &'static str {
        match self {
            Self::Sqlite => "sqlite",
            Self::Duckdb => "duckdb",
        }
    }
}

#[derive(Default)]
pub struct NetworkCredentials {
    pub(crate) database: Zeroizing<String>,
    pub(crate) ssh: Zeroizing<String>,
}

impl NetworkCredentials {
    pub fn from_password(password: &str) -> Self {
        Self {
            database: Zeroizing::new(password.to_owned()),
            ssh: Zeroizing::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub path: String,
    pub read_only: bool,
    pub group_id: Option<String>,
    pub network: Option<NetworkTarget>,
    pub meilisearch: Option<meilisearch::Target>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_revision: Option<String>,
    pub redis: Option<redis_store::Target>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redis_revision: Option<String>,
    pub file_driver: FileDriver,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sql_revision: Option<String>,
    #[serde(skip)]
    credential: Option<String>,
    #[serde(skip)]
    ssh_credential: Option<String>,
    #[serde(skip)]
    pub(crate) workspace: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileInput {
    pub name: String,
    pub path: String,
    pub read_only: bool,
    #[serde(default)]
    pub file_driver: FileDriver,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkInput {
    pub name: String,
    pub read_only: bool,
    pub target: NetworkTarget,
    pub password: Option<String>,
    pub ssh_secret: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchInput {
    pub name: String,
    pub read_only: bool,
    pub target: meilisearch::Target,
    pub api_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedisInput {
    pub name: String,
    pub read_only: bool,
    pub target: redis_store::Target,
    pub password: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGroup {
    pub id: String,
    pub name: String,
    pub revision: i64,
    pub connections: i64,
}

impl Profile {
    pub fn sqlite(id: String, name: String, path: String, read_only: bool) -> Self {
        Self {
            id,
            name,
            path,
            read_only,
            group_id: None,
            network: None,
            meilisearch: None,
            search_revision: None,
            redis: None,
            redis_revision: None,
            file_driver: FileDriver::Sqlite,
            sql_revision: None,
            credential: None,
            ssh_credential: None,
            workspace: None,
        }
    }

    pub fn password(&self) -> Result<Zeroizing<String>> {
        read_credential(self.credential.as_deref())
    }

    pub fn network_credentials(&self) -> Result<NetworkCredentials> {
        Ok(NetworkCredentials {
            database: self.password()?,
            ssh: read_credential(self.ssh_credential.as_deref())?,
        })
    }

    pub fn revision(&self) -> Option<&str> {
        self.sql_revision
            .as_deref()
            .or(self.search_revision.as_deref())
            .or(self.redis_revision.as_deref())
    }

    pub(crate) fn same_agent_target(&self, other: &Self) -> bool {
        self.path == other.path
            && self.file_driver == other.file_driver
            && self.network == other.network
            && self.meilisearch == other.meilisearch
            && self.redis == other.redis
            && self.credential == other.credential
            && self.ssh_credential == other.ssh_credential
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileSave {
    pub id: String,
    #[serde(skip)]
    isolated: bool,
    previous: Option<ProfileSnapshot>,
    group_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileSnapshot {
    revision: String,
    name: String,
    group_id: Option<String>,
}

impl ProfileSave {
    pub fn editing(&self) -> bool {
        self.previous.is_some()
    }

    fn existing_id(&self) -> Option<&str> {
        self.previous.as_ref().map(|_| self.id.as_str())
    }

    // 连接测试前拒绝旧表单和已完成的创建。测试可能耗时，写事务内必须再次核对。
    fn check(&self, db: &Connection) -> Result<()> {
        if let Some(previous) = &self.previous {
            let current = get_profile(db, &self.id)?;
            if current.revision() != Some(previous.revision.as_str())
                || current.group_id != previous.group_id
                || current.name != previous.name
            {
                return Err(Error::Invalid("连接已更改，请重新加载".into()));
            }
        } else {
            // 新建表单的 UUID 同时用作连接主键，重试不得把已提交的创建变成编辑。
            if uuid::Uuid::parse_str(&self.id).is_err() {
                return Err(Error::Invalid("连接标识无效".into()));
            }
            if db.query_row(
                "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=?1) OR EXISTS(SELECT 1 FROM agent_intents WHERE id='retired:'||?1)",
                [&self.id],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(Error::Invalid("连接已保存，请核对连接列表".into()));
            }
        }
        if let Some(group) = &self.group_id
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_groups WHERE id=?)",
                [group],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(Error::Invalid("分组已删除，请重新选择".into()));
        }
        Ok(())
    }

    fn finish(self, tx: rusqlite::Transaction<'_>) -> Result<Profile> {
        if self.editing() || self.group_id.is_some() {
            Store::assign_group_in_tx(&tx, &self.id, self.group_id.as_deref())?;
        }
        if self.isolated {
            tx.execute(
                "UPDATE agent_targets SET blocked=1 WHERE connection=?",
                [&self.id],
            )?;
        }
        let saved = get_profile(&tx, &self.id)?;
        tx.commit()?;
        Ok(saved)
    }
}

#[derive(Clone)]
pub struct Store(PathBuf);

// 仅用于打开工作区时的提示。底层错误可能带有本机路径、表名等内容。
pub fn workspace_open_error(error: &Error) -> &'static str {
    use rusqlite::ErrorCode;
    if let Error::Invalid(_) = error {
        return "无法识别此工作区。请保留原文件，检查工作区路径和 DBSpoke 版本。";
    }
    if let Error::Sqlite(error) = error {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => {
                return "工作区正被占用。请等待其他窗口完成操作，再重新打开 DBSpoke。";
            }
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => {
                return "工作区文件格式不正确或已损坏。请保留原文件，核对文件来源和可用备份。";
            }
            Some(ErrorCode::DiskFull) => {
                return "磁盘空间不足。请释放空间后重新打开 DBSpoke。";
            }
            _ => {}
        }
    }
    "无法读写工作区。请检查应用数据目录的读写权限和可用空间，再重新打开 DBSpoke。"
}

impl Store {
    // 切换端口时保留管理锁。端口锁从绑定后持有到监听任务退出。
    pub fn try_http_lock(&self, port: Option<u16>) -> Result<Option<File>> {
        let path = self.0.canonicalize()?;
        let key = format!("{}:{port:?}", path.display());
        try_workspace_lock(&path, "http-locks", &key)
    }

    pub fn agent_groups(&self) -> Result<Vec<AgentGroup>> {
        let db = self.db()?;
        let mut stmt = db.prepare("SELECT g.id,g.name,g.revision,count(p.id) FROM agent_groups g LEFT JOIN profiles p ON p.group_id=g.id GROUP BY g.id ORDER BY g.name COLLATE NOCASE,g.id")?;
        Ok(stmt
            .query_map([], |row| {
                Ok(AgentGroup {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    revision: row.get(2)?,
                    connections: row.get(3)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn create_agent_group(&self, name: &str) -> Result<AgentGroup> {
        let name = name.trim();
        if name.is_empty() || name == "未分组" || name.chars().count() > 100 {
            return Err(Error::Invalid(
                "分组名称须为 1 至 100 个字符，不能使用「未分组」".into(),
            ));
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO agent_groups(id,name) VALUES(?,?)",
            rusqlite::params![id, name],
        )?;
        tx.execute("UPDATE agent_policy SET revision=revision+1", [])?;
        tx.commit()?;
        self.agent_groups()?
            .into_iter()
            .find(|group| group.id == id)
            .ok_or_else(|| Error::Invalid("分组创建后无法读取".into()))
    }

    pub fn rename_agent_group(&self, id: &str, name: &str, revision: i64) -> Result<()> {
        let name = name.trim();
        if name.is_empty() || name == "未分组" || name.chars().count() > 100 {
            return Err(Error::Invalid(
                "分组名称须为 1 至 100 个字符，不能使用「未分组」".into(),
            ));
        }
        let mut db = self.db()?;
        let db = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if db.execute(
            "UPDATE agent_groups SET name=?,revision=revision+1 WHERE id=? AND revision=?",
            rusqlite::params![name, id, revision],
        )? != 1
        {
            return Err(Error::Invalid("分组已变更，请刷新后重试".into()));
        }
        db.execute("UPDATE agent_policy SET revision=revision+1", [])?;
        db.commit()?;
        Ok(())
    }

    pub fn delete_agent_group(&self, id: &str, revision: i64) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let connections = Self::detach_group_scopes_in_tx(&tx, id)?;
        if tx.execute(
            "DELETE FROM agent_groups WHERE id=? AND revision=?",
            rusqlite::params![id, revision],
        )? != 1
        {
            return Err(Error::Invalid("分组已变更，请刷新后重试".into()));
        }
        for connection in connections {
            Self::profile_group_changed_in_tx(&tx, &connection)?;
        }
        tx.execute("UPDATE agent_policy SET revision=revision+1,policy_revision=policy_revision+1 WHERE id=1", [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn assign_profile_group(&self, connection: &str, group: Option<&str>) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        Self::assign_group_in_tx(&tx, connection, group)?;
        tx.commit()?;
        Ok(())
    }

    fn assign_group_in_tx(
        tx: &rusqlite::Transaction<'_>,
        connection: &str,
        group: Option<&str>,
    ) -> Result<()> {
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM profiles WHERE id=?)",
            [connection],
            |r| r.get(0),
        )?;
        if !exists {
            return Err(Error::Invalid("连接不存在或已删除".into()));
        }
        if let Some(group) = group {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM agent_groups WHERE id=?)",
                [group],
                |r| r.get(0),
            )?;
            if !exists {
                return Err(Error::Invalid("分组不存在或已删除".into()));
            }
        }
        let previous_group: Option<String> = tx.query_row(
            "SELECT group_id FROM profiles WHERE id=?",
            [connection],
            |row| row.get(0),
        )?;
        if previous_group.as_deref() == group {
            return Ok(());
        }
        tx.execute(
            "UPDATE profiles SET group_id=? WHERE id=?",
            rusqlite::params![group, connection],
        )?;
        // 成员数量相同也可能已换过成员，两个分组的旧确认都要失效。
        tx.execute(
            "UPDATE agent_groups SET revision=revision+1 WHERE id IN (?,?)",
            rusqlite::params![previous_group, group],
        )?;
        Self::profile_group_changed_in_tx(tx, connection)?;
        tx.execute("UPDATE agent_policy SET revision=revision+1,policy_revision=policy_revision+1 WHERE id=1", [])?;
        Ok(())
    }

    pub fn open(path: PathBuf) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut db = Connection::open(&path)?;
        db.pragma_update(None, "foreign_keys", true)?;
        // 仅桌面允许初始化。两个进程同时首次打开时，在写事务内复查空库。
        if !Self::initialized(&db)? {
            let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if !Self::initialized(&tx)? {
                let empty: bool = tx.query_row(
                    "SELECT NOT EXISTS (SELECT 1 FROM sqlite_schema) AND
                     (SELECT application_id FROM pragma_application_id) = 0 AND
                     (SELECT user_version FROM pragma_user_version) = 0",
                    [],
                    |r| r.get(0),
                )?;
                if !empty {
                    return Err(Self::unknown_workspace());
                }
                tx.execute_batch(include_str!("workspace.sql"))?;
                tx.execute_batch(include_str!("agent.sql"))?;
                tx.execute_batch(include_str!("desktop.sql"))?;
                Self::check_workspace(&tx)?;
            }
            tx.commit()?;
        }
        Self::check_workspace(&db)?;
        let store = Self(path);
        store.clean_retired_credentials();
        Ok(store)
    }

    fn unknown_workspace() -> Error {
        Error::Invalid("无法识别此工作区，已停止打开。请保留原文件并检查工作区路径和版本。".into())
    }

    fn initialized(db: &Connection) -> Result<bool> {
        Ok(db.query_row(
            "SELECT application_id = 0x44425350 AND user_version = 3
            FROM pragma_application_id, pragma_user_version",
            [],
            |row| row.get(0),
        )?)
    }

    fn check_workspace(db: &Connection) -> Result<()> {
        let valid = Self::initialized(db)? && db.query_row(
            "SELECT count(*) = 1 FROM workspace_settings w, agent_policy p, agent_http h
              WHERE w.id=1 AND p.id=1 AND h.id=1 AND json_valid(w.preferences) AND json_valid(p.settings)
                AND w.revision>=0 AND p.revision>=0 AND p.policy_revision>=0 AND w.query_history_enabled IN (0,1)
                AND (SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name IN
                  ('grant_added','grant_changed','grant_removed','reset_profile_policy',
                   'log_grant_add','log_grant_change','log_grant_remove','trim_agent_changes',
                   'remove_profile_scope_policy','remove_group_scope_policy','profile_created','profile_replaced','revoked_exact','restored_exact','deleted_profile_requests','deleted_client_requests','deleted_group_rules','profile_access_changed'))=18",
            [], |row| row.get::<_, bool>(0)).unwrap_or(false)
            // 只编译查询，检查授权与写入依赖的列，不读取凭据、请求内容或记录。
            && db.prepare("SELECT a.id,a.name,a.paused,a.generation,c.client,c.token_hash,c.expires_at,
                   g.id,g.scope,g.connection,g.client,i.id,p.id,p.name,p.path,p.read_only,p.file_driver,
                   p.credential,p.ssh_credential,p.network,p.meilisearch,p.redis,p.group_id,r.handle,
                   h.target,u.grant_id,b.id,b.name,b.revision,s.client,s.scope_type,s.scope_id,
                   s.settings,s.follows_parent,s.parent_revision,s.revision,
                   w.id,w.client,w.connection,w.session,w.request_hash,w.target,w.generation,
                   w.policy_revision,w.scope_hash,w.payload,w.state,w.created_at,w.expires_at,
                   w.affected,w.execution_started_at,w.permit,w.lease_id,t.connection,t.epoch,t.blocked,t.file_identity,
                   d.issued,d.connection,d.instance,d.session,d.pid,d.process_start,d.boot,d.last_sleep,d.last_wake,
                   d.checked,d.epoch,d.revision,d.database_id,d.failed,rules.client,rules.kind,rules.resource,rules.rule,
                   ab.client,ab.connection,ab.epoch,ab.object,ab.fields,ar.client,ar.connection,l.id,l.client,l.request_id,l.connection,
                   l.scope_hash,l.generation,l.policy_revision,l.session,l.expires_at
                 FROM agent_clients a,agent_credentials c,agent_grants g,agent_intents i,profiles p,
                   retired_credentials r,query_history h,agent_audit u,agent_groups b,
                   agent_scope_policies s,agent_write_requests w,agent_write_leases l,agent_targets t,desktop_leases d,agent_rules rules,agent_bindings ab,agent_revocations ar LIMIT 0").is_ok();
        if !valid {
            return Err(Self::unknown_workspace());
        }
        Ok(())
    }

    pub fn open_for_agent(path: PathBuf) -> Result<Self> {
        let store = Self(path);
        Self::check_workspace(&store.db()?)?;
        Ok(store)
    }

    pub(crate) fn agent_credential_scope(&self) -> Result<String> {
        Ok(revision_digest(
            self.0.canonicalize()?.as_os_str().as_encoded_bytes(),
        ))
    }

    pub(crate) fn db(&self) -> Result<Connection> {
        let db = Connection::open_with_flags(&self.0, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        db.pragma_update(None, "foreign_keys", true)?;
        Ok(db)
    }

    pub fn list(&self) -> Result<Vec<Profile>> {
        let db = self.db()?;
        let mut stmt = db.prepare(
            "SELECT id, name, path, read_only, network, credential, ssh_credential, file_driver, meilisearch, redis, group_id FROM profiles ORDER BY name",
        )?;
        Ok(stmt
            .query_map([], |row| profile(row, &db))?
            .collect::<rusqlite::Result<_>>()?)
    }

    pub fn get(&self, id: &str) -> Result<Profile> {
        get_profile(&self.db()?, id)
    }

    pub fn write_profile_export(&self, id: &str, writer: impl Write) -> Result<()> {
        let profile = self.get(id)?;
        let settings = if let Some(target) = &profile.redis {
            json!({
                "host": target.host, "port": target.port, "database": target.database,
                "user": target.user, "tls": target.tls, "caFile": target.ca_file,
            })
        } else if let Some(target) = &profile.meilisearch {
            let mut settings = json!({ "endpoint": target.endpoint, "caFile": target.ca_file });
            // RocketMQ uses the shared user field for its access key.
            if target.engine != meilisearch::SearchEngine::Rocketmq && !target.user.is_empty() {
                settings["user"] = json!(target.user);
            }
            if !target.namespace.is_empty() {
                settings["namespace"] = json!(target.namespace);
            }
            if !target.database.is_empty() {
                settings["database"] = json!(target.database);
            }
            settings
        } else if let Some(target) = &profile.network {
            let ssh = target.ssh.as_ref().map(|ssh| {
                json!({
                    "host": ssh.host, "port": ssh.port, "user": ssh.user,
                    "hostFingerprint": ssh.host_fingerprint,
                    "authMethod": match ssh.auth {
                        crate::SshAuth::Password => "password",
                        crate::SshAuth::KeyFile { .. } => "keyFile",
                    },
                })
            });
            let mut settings = json!({
                "host": target.host, "port": target.port, "database": target.database,
                "user": target.user, "tls": target.tls, "caFile": target.ca_file, "ssh": ssh,
            });
            if let Some(influx) = &target.influx {
                settings["influx"] = json!(influx);
            }
            if let Some(server_name) = &target.server_name {
                settings["serverName"] = json!(server_name);
            }
            if let Some(transport) = target.hive_transport {
                settings["hiveTransport"] = json!(transport);
            }
            if let Some(path) = &target.hive_http_path {
                settings["hiveHttpPath"] = json!(path);
            }
            settings
        } else {
            json!({ "path": profile.path })
        };
        serde_json::to_writer_pretty(
            writer,
            &json!({
                "version": 1,
                "adapter": profile.adapter().id,
                "name": profile.name,
                "readOnly": profile.read_only,
                "settings": settings,
            }),
        )?;
        Ok(())
    }

    pub async fn duplicate(&self, id: &str) -> Result<Profile> {
        let source = self.get(id)?;
        let mut save = self.profile_save(None)?;
        save.isolated = true;
        let name = format!("{} 副本", source.name);
        if let Some(target) = source.redis.clone() {
            return self
                .save_redis_with(
                    save,
                    RedisInput {
                        name,
                        read_only: source.read_only,
                        target,
                        password: Some(source.password()?.to_string()),
                    },
                )
                .await;
        }
        if let Some(target) = source.meilisearch.clone() {
            return self
                .save_search_with(
                    save,
                    SearchInput {
                        name,
                        read_only: source.read_only,
                        target,
                        api_key: Some(source.password()?.to_string()),
                    },
                )
                .await;
        }
        if let Some(target) = source.network.clone() {
            let credentials = source.network_credentials()?;
            return self
                .save_network_with(
                    save,
                    NetworkInput {
                        name,
                        read_only: source.read_only,
                        target,
                        password: Some(credentials.database.to_string()),
                        ssh_secret: Some(credentials.ssh.to_string()),
                    },
                )
                .await;
        }
        self.save_with(
            save,
            ProfileInput {
                name,
                path: source.path,
                read_only: source.read_only,
                file_driver: source.file_driver,
            },
        )
    }

    pub fn test(&self, input: &ProfileInput) -> Result<()> {
        let path = Path::new(input.path.trim()).canonicalize()?;
        if path == self.0.canonicalize()? {
            return Err(Error::Invalid("请选择业务数据库".into()));
        }
        match input.file_driver {
            FileDriver::Sqlite => {
                sqlite::open(&path, input.read_only)?.query_row(
                    "SELECT count(*) FROM main.sqlite_schema",
                    [],
                    |_| Ok(()),
                )?;
            }
            FileDriver::Duckdb => duck::test(&path, input.read_only)?,
        }
        Ok(())
    }

    fn profile_save(&self, id: Option<String>) -> Result<ProfileSave> {
        let current = id.as_deref().map(|id| self.get(id)).transpose()?;
        Ok(ProfileSave {
            isolated: false,
            id: id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()),
            group_id: current.as_ref().and_then(|p| p.group_id.clone()),
            previous: current.map(|p| ProfileSnapshot {
                revision: p.revision().unwrap_or_default().to_owned(),
                name: p.name,
                group_id: p.group_id,
            }),
        })
    }

    pub fn save(&self, id: Option<String>, input: ProfileInput) -> Result<Profile> {
        self.save_with(self.profile_save(id)?, input)
    }

    pub fn save_with(&self, save: ProfileSave, input: ProfileInput) -> Result<Profile> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("请输入连接名称".into()));
        }
        save.check(&self.db()?)?;
        self.test(&input)?;
        let path = Path::new(input.path.trim()).canonicalize()?;
        let path = path
            .to_str()
            .ok_or_else(|| Error::Invalid("数据库文件路径无法表示为文本".into()))?;
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        save.check(&tx)?;
        let id = &save.id;
        if save.editing() {
            tx.execute(
                "DELETE FROM agent_grants WHERE connection = ?1 AND EXISTS
                        (SELECT 1 FROM profiles WHERE id = ?1 AND path != ?2)",
                params![id, path],
            )?;
            if tx.execute(
                "UPDATE profiles SET name = ?, path = ?, read_only = ?
                 WHERE id = ? AND network IS NULL AND meilisearch IS NULL AND redis IS NULL AND file_driver = ?",
                params![name, path, input.read_only, id, input.file_driver.id()],
            )? == 0
            {
                return Err(Error::Invalid("连接不存在或已删除".into()));
            }
        } else {
            tx.execute(
                "INSERT INTO profiles (id, name, path, read_only, file_driver) VALUES (?, ?, ?, ?, ?)",
                params![id, name, path, input.read_only, input.file_driver.id()],
            )?;
        }
        // 同一路径重新保存已经替换的文件也属于换目标。旧精确清单和字段基线不能沿用。
        let file = crate::duck_file::CheckedFile::open(Path::new(path))?;
        let identity = serde_json::to_string(&file.identity)?;
        if tx.execute(
            "UPDATE agent_targets SET epoch=epoch+1,blocked=1,file_identity=?
            WHERE connection=? AND file_identity IS NOT NULL AND file_identity<>?",
            params![identity, id, identity],
        )? != 0
        {
            tx.execute("DELETE FROM agent_bindings WHERE connection=?", [id])?;
            tx.execute("DELETE FROM agent_grants WHERE connection=?", [id])?;
            tx.execute("UPDATE agent_policy SET revision=revision+1", [])?;
        }
        tx.execute(
            "UPDATE agent_targets SET file_identity=? WHERE connection=? AND file_identity IS NULL",
            params![identity, id],
        )?;
        save.finish(tx)
    }

    pub async fn test_network(&self, id: Option<&str>, input: NetworkInput) -> Result<()> {
        let existing = self.network_profile(id)?;
        let credentials = input.credentials(existing.as_ref())?;
        input.target.test(&credentials).await
    }

    pub async fn save_network(&self, id: Option<String>, input: NetworkInput) -> Result<Profile> {
        self.save_network_with(self.profile_save(id)?, input).await
    }

    pub async fn save_network_with(
        &self,
        save: ProfileSave,
        input: NetworkInput,
    ) -> Result<Profile> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("请输入连接名称".into()));
        }
        save.check(&self.db()?)?;
        let existing = self.network_profile(save.existing_id())?;
        let credentials = input.credentials(existing.as_ref())?;
        input.target.test(&credentials).await?;
        let config = serde_json::to_string(&input.target)?;
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        save.check(&tx)?;
        let profile_id = &save.id;
        if let Some(existing) = &existing {
            let current = get_profile(&tx, profile_id)?;
            if !existing.same_agent_target(&current) {
                return Err(Error::Invalid("连接已更改，请重新打开连接设置".into()));
            }
        }
        let old_database = existing
            .as_ref()
            .and_then(|profile| profile.credential.as_deref());
        let old_ssh = existing
            .as_ref()
            .and_then(|profile| profile.ssh_credential.as_deref());
        let mut database = CredentialUpdate::new(
            old_database,
            input.password.is_some(),
            &credentials.database,
        )?;
        let mut ssh = CredentialUpdate::new(
            old_ssh,
            input.ssh_secret.is_some() || !input.retains_ssh(existing.as_ref()),
            &credentials.ssh,
        )?;
        let rows = if save.editing() {
            tx.execute(
                "UPDATE profiles SET name = ?, read_only = ?, network = ?, credential = ?, ssh_credential = ?
                        WHERE id = ? AND network IS NOT NULL AND credential IS ? AND ssh_credential IS ?",
                params![
                    name,
                    input.read_only,
                    config,
                    database.handle(),
                    ssh.handle(),
                    profile_id,
                    old_database,
                    old_ssh
                ],
            )
        } else {
            tx.execute(
                "INSERT INTO profiles (id, name, path, read_only, network, credential, ssh_credential)
                        VALUES (?, ?, '', ?, ?, ?, ?)",
                params![profile_id, name, input.read_only, config, database.handle(), ssh.handle()],
            )
        }?;
        if rows == 0 {
            return Err(Error::Invalid("连接已更改，请重新打开连接设置".into()));
        }
        database.retire_old(&tx)?;
        ssh.retire_old(&tx)?;
        if let Some(existing) = &existing {
            let current = get_profile(&tx, profile_id)?;
            if !existing.same_agent_target(&current) {
                tx.execute(
                    "DELETE FROM agent_grants WHERE connection = ?",
                    [profile_id],
                )?;
            }
        }
        let saved = save.finish(tx)?;
        database.pending = false;
        ssh.pending = false;
        self.clean_retired_credentials();
        Ok(saved)
    }

    fn network_profile(&self, id: Option<&str>) -> Result<Option<Profile>> {
        let Some(id) = id else {
            return Ok(None);
        };
        let existing = self.get(id)?;
        if existing.network.is_none() {
            return Err(Error::Invalid("现有连接使用其他数据源".into()));
        }
        Ok(Some(existing))
    }

    async fn search_input(
        &self,
        id: Option<&str>,
        input: &SearchInput,
    ) -> Result<(Option<Profile>, Zeroizing<String>)> {
        let existing = id.map(|id| self.get(id)).transpose()?;
        if existing.as_ref().is_some_and(|profile| {
            profile
                .meilisearch
                .as_ref()
                .is_none_or(|target| target.engine != input.target.engine)
        }) {
            return Err(Error::Invalid("现有连接使用其他数据源".into()));
        }
        let key = match &input.api_key {
            Some(key) => Zeroizing::new(key.clone()),
            None => match &existing {
                Some(profile) if profile.meilisearch.as_ref() == Some(&input.target) => {
                    profile.password()?
                }
                Some(profile) if profile.credential.is_some() => {
                    let message = if profile
                        .meilisearch
                        .as_ref()
                        .is_some_and(|target| target.endpoint == input.target.endpoint)
                    {
                        "CA 证书设置已更改，请重新输入 API 密钥"
                    } else {
                        "服务地址已更改，请重新输入 API 密钥"
                    };
                    return Err(Error::Invalid(message.into()));
                }
                _ => Zeroizing::default(),
            },
        };
        meilisearch::SearchClient::new(&input.target, key.clone(), input.read_only)?
            .test()
            .await?;
        Ok((existing, key))
    }

    pub async fn test_search(&self, id: Option<&str>, input: SearchInput) -> Result<()> {
        self.search_input(id, &input).await.map(|_| ())
    }

    pub async fn save_search(&self, id: Option<String>, input: SearchInput) -> Result<Profile> {
        self.save_search_with(self.profile_save(id)?, input).await
    }

    pub async fn save_search_with(&self, save: ProfileSave, input: SearchInput) -> Result<Profile> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("请输入连接名称".into()));
        }
        save.check(&self.db()?)?;
        let (existing, key) = self.search_input(save.existing_id(), &input).await?;
        let config = serde_json::to_string(&input.target)?;
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        save.check(&tx)?;
        let profile_id = &save.id;
        if let Some(existing) = &existing {
            let current = get_profile(&tx, profile_id)?;
            if !existing.same_agent_target(&current) || existing.read_only != current.read_only {
                return Err(Error::Invalid("连接已更改，请重新打开连接设置".into()));
            }
        }
        let old = existing
            .as_ref()
            .and_then(|profile| profile.credential.as_deref());
        let mut credential = CredentialUpdate::new(old, input.api_key.is_some(), &key)?;
        if existing.is_some() {
            tx.execute("UPDATE profiles SET name = ?, read_only = ?, meilisearch = ?, credential = ? WHERE id = ?",
                params![name, input.read_only, config, credential.handle(), profile_id])?;
        } else {
            tx.execute("INSERT INTO profiles (id, name, path, read_only, meilisearch, credential) VALUES (?, ?, '', ?, ?, ?)",
                params![profile_id, name, input.read_only, config, credential.handle()])?;
        }
        credential.retire_old(&tx)?;
        if let Some(existing) = &existing {
            let current = get_profile(&tx, profile_id)?;
            if !existing.same_agent_target(&current) {
                tx.execute(
                    "DELETE FROM agent_grants WHERE connection = ?",
                    [profile_id],
                )?;
            }
        }
        let saved = save.finish(tx)?;
        credential.pending = false;
        self.clean_retired_credentials();
        Ok(saved)
    }

    async fn redis_input(&self, id: Option<&str>, input: &RedisInput) -> Result<Option<Profile>> {
        let existing = id.map(|id| self.get(id)).transpose()?;
        let password = match (&input.password, &existing) {
            (_, Some(profile)) if profile.redis.is_none() => {
                return Err(Error::Invalid("现有连接使用其他数据源".into()));
            }
            (Some(password), _) => Zeroizing::new(password.clone()),
            (None, Some(profile)) if profile.redis.as_ref() == Some(&input.target) => {
                profile.password()?
            }
            (None, Some(profile)) if profile.credential.is_some() => {
                return Err(Error::Invalid("Redis 目标已更改，请重新输入密码".into()));
            }
            _ => Zeroizing::default(),
        };
        redis_store::Client::open(&input.target, password, input.read_only)
            .await?
            .test()
            .await?;
        Ok(existing)
    }

    pub async fn test_redis(&self, id: Option<&str>, input: RedisInput) -> Result<()> {
        self.redis_input(id, &input).await.map(|_| ())
    }

    pub async fn save_redis(&self, id: Option<String>, input: RedisInput) -> Result<Profile> {
        self.save_redis_with(self.profile_save(id)?, input).await
    }

    pub async fn save_redis_with(
        &self,
        save: ProfileSave,
        mut input: RedisInput,
    ) -> Result<Profile> {
        let name = input.name.trim();
        if name.is_empty() {
            return Err(Error::Invalid("请输入连接名称".into()));
        }
        save.check(&self.db()?)?;
        let existing = self.redis_input(save.existing_id(), &input).await?;
        let config = serde_json::to_string(&input.target)?;
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        save.check(&tx)?;
        let profile_id = &save.id;
        if let Some(existing) = &existing {
            let current = get_profile(&tx, profile_id)?;
            if !existing.same_agent_target(&current) || existing.read_only != current.read_only {
                return Err(Error::Invalid("连接已更改，请重新打开连接设置".into()));
            }
        }
        let old = existing
            .as_ref()
            .and_then(|profile| profile.credential.as_deref());
        let secret = input.password.take().map(Zeroizing::new);
        let mut credential = CredentialUpdate::new(
            old,
            secret.is_some(),
            secret.as_deref().map(String::as_str).unwrap_or_default(),
        )?;
        if existing.is_some() {
            tx.execute("UPDATE profiles SET name = ?, read_only = ?, redis = ?, credential = ? WHERE id = ?",
                params![name, input.read_only, config, credential.handle(), profile_id])?;
        } else {
            tx.execute("INSERT INTO profiles (id, name, path, read_only, redis, credential) VALUES (?, ?, '', ?, ?, ?)",
                params![profile_id, name, input.read_only, config, credential.handle()])?;
        }
        credential.retire_old(&tx)?;
        if let Some(existing) = &existing {
            let current = get_profile(&tx, profile_id)?;
            if !existing.same_agent_target(&current) {
                tx.execute(
                    "DELETE FROM agent_grants WHERE connection = ?",
                    [profile_id],
                )?;
            }
        }
        let saved = save.finish(tx)?;
        credential.pending = false;
        self.clean_retired_credentials();
        Ok(saved)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM agent_grants WHERE connection = ?", [id])?;
        tx.execute(
            "UPDATE agent_groups SET revision=revision+1 WHERE id=(SELECT group_id FROM profiles WHERE id=?)",
            [id],
        )?;
        let credentials: Option<(Option<String>, Option<String>)> = tx
            .query_row(
                "DELETE FROM profiles WHERE id = ? RETURNING credential, ssh_credential",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((database, ssh)) = credentials {
            for handle in [database, ssh].into_iter().flatten() {
                tx.execute("INSERT INTO retired_credentials VALUES (?)", [handle])?;
            }
        }
        tx.commit()?;
        self.clean_retired_credentials();
        Ok(())
    }

    fn clean_retired_credentials(&self) {
        let _ = (|| -> Result<()> {
            let db = self.db()?;
            let mut query = db.prepare("SELECT handle FROM retired_credentials")?;
            let handles = query
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            for handle in handles {
                if remove_credential(&handle).is_ok() {
                    db.execute(
                        "DELETE FROM retired_credentials WHERE handle = ?",
                        [&handle],
                    )?;
                }
            }
            Ok(())
        })();
    }
}

pub(crate) fn get_profile(db: &Connection, id: &str) -> Result<Profile> {
    db.query_row(
        "SELECT id, name, path, read_only, network, credential, ssh_credential, file_driver, meilisearch, redis, group_id FROM profiles WHERE id = ?",
        [id], |row| profile(row, db),
    ).optional()?.ok_or_else(|| Error::Invalid("连接不存在或已删除".into()))
}

fn profile(row: &rusqlite::Row<'_>, db: &Connection) -> rusqlite::Result<Profile> {
    let file_driver = match row.get::<_, String>(7)?.as_str() {
        "sqlite" => FileDriver::Sqlite,
        "duckdb" => FileDriver::Duckdb,
        _ => return Err(rusqlite::Error::InvalidQuery),
    };
    let meilisearch: Option<meilisearch::Target> = profile_config(row, 8)?;
    let credential: Option<String> = row.get(5)?;
    let read_only: bool = row.get(3)?;
    let redis: Option<redis_store::Target> = profile_config(row, 9)?;
    let search_revision = meilisearch
        .as_ref()
        .map(|target| service_revision(target, &credential, read_only))
        .transpose()?;
    let redis_revision = redis
        .as_ref()
        .map(|target| service_revision(target, &credential, read_only))
        .transpose()?;
    let path: String = row.get(2)?;
    let network: Option<NetworkTarget> = profile_config(row, 4)?;
    let ssh_credential: Option<String> = row.get(6)?;
    let sql_revision = if meilisearch.is_none() && redis.is_none() {
        Some(service_revision(
            &(&path, file_driver, &network, &ssh_credential),
            &credential,
            read_only,
        )?)
    } else {
        None
    };
    Ok(Profile {
        id: row.get(0)?,
        name: row.get(1)?,
        path,
        read_only,
        group_id: row.get(10)?,
        file_driver,
        network,
        meilisearch,
        search_revision,
        redis,
        redis_revision,
        credential,
        ssh_credential,
        sql_revision,
        workspace: db.path().map(PathBuf::from),
    })
}

fn service_revision(
    target: &impl Serialize,
    credential: &Option<String>,
    read_only: bool,
) -> rusqlite::Result<String> {
    let config = serde_json::to_vec(&(target, credential, read_only))
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    Ok(revision_digest(&config))
}

pub(crate) fn revision_digest(config: &[u8]) -> String {
    use std::fmt::Write;
    let mut revision = String::with_capacity(64);
    for byte in Sha256::digest(config) {
        let _ = write!(revision, "{byte:02x}");
    }
    revision
}

fn profile_config<T: serde::de::DeserializeOwned>(
    row: &rusqlite::Row<'_>,
    index: usize,
) -> rusqlite::Result<Option<T>> {
    row.get::<_, Option<String>>(index)?
        .map(|config| serde_json::from_str(&config))
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                index,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })
}

impl NetworkInput {
    fn retains_ssh(&self, existing: Option<&Profile>) -> bool {
        self.target.ssh.is_some()
            && self.target.ssh.as_ref()
                == existing
                    .and_then(|profile| profile.network.as_ref())
                    .and_then(|target| target.ssh.as_ref())
    }

    fn credentials(&self, existing: Option<&Profile>) -> Result<NetworkCredentials> {
        let database = match self.password.as_deref() {
            Some(value) => Zeroizing::new(value.to_owned()),
            None => read_credential(existing.and_then(|profile| profile.credential.as_deref()))?,
        };
        let ssh = match (self.target.ssh.is_some(), self.ssh_secret.as_deref()) {
            (true, Some(value)) => Zeroizing::new(value.to_owned()),
            (true, None) if self.retains_ssh(existing) => {
                read_credential(existing.and_then(|profile| profile.ssh_credential.as_deref()))?
            }
            _ => Zeroizing::default(),
        };
        Ok(NetworkCredentials { database, ssh })
    }
}

struct CredentialUpdate<'a> {
    old: Option<&'a str>,
    replacement: Option<String>,
    changed: bool,
    pending: bool,
}

impl<'a> CredentialUpdate<'a> {
    fn new(old: Option<&'a str>, changed: bool, secret: &str) -> Result<Self> {
        let replacement = if changed && !secret.is_empty() {
            let handle = uuid::Uuid::new_v4().to_string();
            with_credential(&handle, |entry| {
                entry.set_password(secret).map_err(credential_error)?;
                #[cfg(windows)]
                {
                    // 仅在系统已能读回新条目时，才允许配置事务替换旧引用。
                    let stored = entry.get_password().map(Zeroizing::new);
                    if !matches!(&stored, Ok(value) if value.as_str() == secret) {
                        let _ = entry.delete_credential();
                        return Err(Error::Invalid(
                            "无法确认系统凭据已保存，请重新保存连接".into(),
                        ));
                    }
                }
                Ok(())
            })?;
            Some(handle)
        } else {
            None
        };
        Ok(Self {
            old,
            replacement,
            changed,
            pending: true,
        })
    }

    fn handle(&self) -> Option<&str> {
        if self.changed {
            self.replacement.as_deref()
        } else {
            self.old
        }
    }

    fn retire_old(&self, tx: &rusqlite::Transaction<'_>) -> Result<()> {
        if self.changed
            && let Some(handle) = self.old
        {
            tx.execute("INSERT INTO retired_credentials VALUES (?)", [handle])?;
        }
        Ok(())
    }
}

impl Drop for CredentialUpdate<'_> {
    fn drop(&mut self) {
        if self.pending
            && let Some(handle) = self.replacement.as_deref()
        {
            let _ = remove_credential(handle);
        }
    }
}

fn read_credential(handle: Option<&str>) -> Result<Zeroizing<String>> {
    match handle {
        Some(handle) => with_credential(handle, |entry| {
            entry
                .get_password()
                .map(Zeroizing::new)
                .map_err(credential_error)
        }),
        None => Ok(Zeroizing::default()),
    }
}

fn with_credential<T>(
    handle: &str,
    operation: impl FnOnce(&keyring::Entry) -> Result<T>,
) -> Result<T> {
    #[cfg(windows)]
    let _guard = credential_lock::acquire()?;
    let entry =
        keyring::Entry::new("com.dbspoke.desktop.v1.database", handle).map_err(credential_error)?;
    operation(&entry)
}

// Agent 与数据库凭据使用不同的服务名，共用 Windows 会话锁。账号由 Rust 按
// 工作区和当前密钥身份派生，不接受前端或工作区指定的凭据库目标。
pub(crate) fn with_agent_credential<T>(
    account: &str,
    operation: impl FnOnce(&keyring::Entry) -> keyring::Result<T>,
) -> Result<T> {
    #[cfg(windows)]
    let _guard = credential_lock::acquire()?;
    keyring::Entry::new("com.dbspoke.desktop.v1.agent", account)
        .and_then(|entry| operation(&entry))
        .map_err(|_| Error::Invalid("无法访问此密钥的系统凭据，请检查凭据库或重置密钥".into()))
}

// 同一 Windows 会话内，多个工作区并发写不同条目时也会丢失变更。
// 仅在同步凭据操作期间持锁，避免在持锁期间执行网络请求或数据库操作。
#[cfg(windows)]
mod credential_lock {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::{
        Win32::{
            Foundation::{WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT},
            System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
        },
        core::w,
    };

    use crate::{Error, Result};

    pub(super) fn acquire() -> Result<impl Drop> {
        // Win32 要求由获取互斥体的线程释放。守卫仅在本次同步调用中使用。
        struct Guard(OwnedHandle, std::marker::PhantomData<*mut ()>);
        impl Drop for Guard {
            fn drop(&mut self) {
                // SAFETY: 守卫只在成功取得所有权后创建，句柄在释放后自动关闭。
                unsafe { ReleaseMutex(self.0.as_raw_handle()) };
            }
        }

        // SAFETY: 使用默认安全描述符及静态、以零结尾的宽字符串。
        let raw = unsafe {
            CreateMutexW(
                std::ptr::null(),
                0,
                w!(r"Local\com.dbspoke.desktop.v1.database"),
            )
        };
        if raw.is_null() {
            return Err(Error::Invalid("无法创建系统凭据访问锁".into()));
        }
        // SAFETY: CreateMutexW 返回了新的有效句柄，由 OwnedHandle 唯一持有。
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        // SAFETY: 等待期间句柄保持打开。前一进程终止时系统也会转交所有权。
        match unsafe { WaitForSingleObject(handle.as_raw_handle(), 5_000) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Guard(handle, std::marker::PhantomData)),
            WAIT_TIMEOUT => Err(Error::Invalid("系统凭据库忙，请稍后重试".into())),
            _ => Err(Error::Invalid("无法获取系统凭据访问锁".into())),
        }
    }
}

fn remove_credential(handle: &str) -> Result<()> {
    with_credential(handle, |entry| match entry.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(error) => Err(credential_error(error)),
    })
}

fn credential_error(error: keyring::Error) -> Error {
    match error {
        keyring::Error::NoEntry => {
            Error::Invalid("找不到此连接的系统凭据，请在连接设置中重新输入".into())
        }
        _ => Error::Invalid("无法访问系统凭据库".into()),
    }
}

#[cfg(test)]
mod agent_group_tests {
    use super::*;

    #[test]
    fn profile_save_is_atomic_and_rejects_duplicate_and_stale_requests() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data.sqlite");
        Connection::open(&data)
            .unwrap()
            .execute_batch("CREATE TABLE t(id INTEGER PRIMARY KEY)")
            .unwrap();
        let input = |name: &str| ProfileInput {
            name: name.into(),
            path: data.to_string_lossy().into_owned(),
            read_only: true,
            file_driver: FileDriver::Sqlite,
        };
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("team").unwrap();
        let key = store
            .issue_agent_key("local", None, &uuid::Uuid::new_v4().to_string())
            .unwrap();
        let id = uuid::Uuid::new_v4().to_string();
        let create = |group: &str| ProfileSave {
            isolated: false,
            id: id.clone(),
            previous: None,
            group_id: Some(group.into()),
        };
        assert!(store.save_with(create("deleted"), input("bad")).is_err());
        let db = store.db().unwrap();
        db.execute_batch("CREATE TRIGGER fail_scope BEFORE INSERT ON agent_targets BEGIN SELECT RAISE(ABORT,'scope'); END;").unwrap();
        assert!(
            store
                .save_with(create(&group.id), input("rollback"))
                .is_err()
        );
        assert!(store.list().unwrap().is_empty());
        assert_eq!(store.agent_groups().unwrap()[0].revision, group.revision);
        db.execute_batch("DROP TRIGGER fail_scope").unwrap();
        let created = store
            .save_with(create(&group.id), input("original"))
            .unwrap();
        assert_eq!(created.group_id.as_ref(), Some(&group.id));
        assert!(
            store
                .agent_scope_policy(&key.id, "connection", &id)
                .unwrap()
                .follows_parent
        );
        assert!(
            store
                .save_with(create(&group.id), input("duplicate"))
                .is_err()
        );
        assert_eq!(store.list().unwrap().len(), 1);
        let stale = store.profile_save(Some(id.clone())).unwrap();
        let revision = store.agent_groups().unwrap()[0].revision;
        let renamed = store.save(Some(id.clone()), input("renamed")).unwrap();
        assert_eq!(renamed.group_id, created.group_id);
        assert_eq!(store.agent_groups().unwrap()[0].revision, revision);
        assert!(store.save_with(stale, input("old")).is_err());
        let stale = store.profile_save(Some(id.clone())).unwrap();
        let mut edit = store.profile_save(Some(id.clone())).unwrap();
        edit.group_id = None;
        assert!(
            store
                .save_with(edit, input("renamed"))
                .unwrap()
                .group_id
                .is_none()
        );
        assert!(store.save_with(stale, input("old")).is_err());
        assert_eq!(store.get(&id).unwrap().name, "renamed");
    }

    #[test]
    fn group_delete_requires_the_reviewed_membership() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workspace.sqlite");
        let store = Store::open(path.clone()).unwrap();
        let peer = Store::open(path).unwrap();
        let first = store.create_agent_group("First").unwrap();
        let second = store.create_agent_group("Second").unwrap();
        store.db().unwrap().execute_batch(
            "INSERT INTO profiles(id,name,path,read_only) VALUES ('a','A','a.db',1),('b','B','b.db',1)",
        ).unwrap();
        let assign = |id: &str, group: &str| peer.assign_profile_group(id, Some(group)).unwrap();
        assign("a", &first.id);
        assign("b", &second.id);
        let reviewed = store.agent_groups().unwrap();
        assign("a", &first.id);
        assert_eq!(
            store.agent_groups().unwrap()[0].revision,
            reviewed[0].revision
        );
        assign("a", &second.id);
        assign("b", &first.id);
        for group in &reviewed {
            assert!(store.delete_agent_group(&group.id, group.revision).is_err());
        }
        let current = store.agent_groups().unwrap();
        assert_eq!(current.len(), 2);
        assert!(current.iter().all(|group| group.connections == 1));
        assert_eq!(store.get("b").unwrap().group_id, Some(first.id.clone()));
        peer.delete("b").unwrap();
        assert!(
            store
                .delete_agent_group(&first.id, current[0].revision)
                .is_err()
        );
        let latest = store.agent_groups().unwrap();
        store
            .delete_agent_group(&first.id, latest[0].revision)
            .unwrap();
        assert_eq!(store.get("a").unwrap().group_id, Some(second.id));
    }

    #[test]
    fn group_lifecycle_is_revisioned_and_has_no_access_side_effects() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let group = store.create_agent_group("  Analytics  ").unwrap();
        assert_eq!(group.name, "Analytics");
        assert_eq!(group.connections, 0);
        store
            .rename_agent_group(&group.id, "Warehouse", group.revision)
            .unwrap();
        let renamed = store.agent_groups().unwrap().remove(0);
        assert_eq!(renamed.name, "Warehouse");
        assert_eq!(renamed.revision, 1);
        assert!(
            store
                .rename_agent_group(&group.id, "Stale", group.revision)
                .is_err()
        );
        store
            .delete_agent_group(&group.id, renamed.revision)
            .unwrap();
        assert!(store.agent_groups().unwrap().is_empty());
    }

    #[test]
    fn invalid_and_duplicate_group_names_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        assert!(store.create_agent_group(" ").is_err());
        store.create_agent_group("Analytics").unwrap();
        assert!(store.create_agent_group("Analytics").is_err());
        assert!(store.delete_agent_group("missing", 0).is_err());
    }
}
