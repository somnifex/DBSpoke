//! MCP-10。仅显式连接创建有独立驱动句柄的会话；发现只读工作区、内核时钟和句柄。
use crate::{
    FileDriver, Profile, Result, Store, agent::invalid, duck_file::CheckedFile,
    network::DatabaseConnection, store::get_profile,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::Path;
use uuid::Uuid;

// Windows interrupt time 包含休眠，单位为 100 ns，不受墙钟调整影响。
const TTL: i64 = 15 * 10_000_000;
const EXPIRED: &str = "桌面连接已失效，请重新连接";
const UNVERIFIED: &str = "无法核实桌面连接状态，请重新连接";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopProof {
    pub session: Option<String>,
    pub unknown: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct Cycle {
    boot: String,
    sleep: i64,
    wake: i64,
}

struct Clock {
    cycle: Cycle,
    tick: i64,
}

impl Clock {
    fn fresh(&self, cycle: &Cycle, checked: i64) -> bool {
        self.cycle == *cycle && checked > 0 && checked <= self.tick && self.tick - checked < TTL
    }
}

#[cfg(windows)]
mod os {
    use super::{Clock, Cycle};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::{
        Wdk::System::SystemInformation::NtQuerySystemInformation,
        Win32::{
            Foundation::{
                ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, ERROR_INVALID_PARAMETER, FILETIME,
                GetLastError, SetLastError, WAIT_OBJECT_0, WAIT_TIMEOUT,
            },
            System::{
                Power::{CallNtPowerInformation, LastSleepTime, LastWakeTime},
                Threading::{
                    CreateEventW, GetProcessTimes, OpenEventW, OpenProcess,
                    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
                    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject,
                },
                WindowsProgramming::QueryInterruptTimePrecise,
            },
        },
    };

    pub fn clock() -> Option<Clock> {
        // SystemBootEnvironmentInformation 的首字段为 BootIdentifier (GUID)。
        // 只接受已知布局；不以墙钟减 uptime 估算重启时间。
        let mut info = [0u64; 4];
        let mut size = 0;
        let mut sleep = 0i64;
        let mut wake = 0i64;
        let mut tick = 0u64;
        // SAFETY: 输出长度与本地缓冲区一致，指针在调用期间有效。
        unsafe {
            if NtQuerySystemInformation(90, info.as_mut_ptr().cast(), 32, &mut size) != 0
                || size != 32
                || info[..2] == [0, 0]
                || CallNtPowerInformation(
                    LastSleepTime,
                    std::ptr::null(),
                    0,
                    (&raw mut sleep).cast(),
                    8,
                ) != 0
                || CallNtPowerInformation(
                    LastWakeTime,
                    std::ptr::null(),
                    0,
                    (&raw mut wake).cast(),
                    8,
                ) != 0
            {
                return None;
            }
            QueryInterruptTimePrecise(&mut tick);
        }
        Some(Clock {
            cycle: Cycle {
                boot: format!("{:016x}{:016x}", info[0], info[1]),
                sleep,
                wake,
            },
            tick: tick.try_into().ok()?,
        })
    }

    // None 为已退出；不能查询与进程退出不同。
    pub fn process(pid: u32) -> Result<Option<i64>, ()> {
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        // SAFETY: 只接管一次非空句柄；时间和退出状态取自同一进程对象，避免 PID 复用。
        unsafe {
            let handle = OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                0,
                pid,
            );
            if handle.is_null() {
                return if GetLastError() == ERROR_INVALID_PARAMETER {
                    Ok(None)
                } else {
                    Err(())
                };
            }
            let process = OwnedHandle::from_raw_handle(handle);
            if GetProcessTimes(
                process.as_raw_handle(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            ) == 0
            {
                return Err(());
            }
            match WaitForSingleObject(process.as_raw_handle(), 0) {
                WAIT_OBJECT_0 => Ok(None),
                WAIT_TIMEOUT => Ok(Some(
                    (i64::from(creation.dwHighDateTime) << 32) | i64::from(creation.dwLowDateTime),
                )),
                _ => Err(()),
            }
        }
    }

    fn name(session: &str) -> Vec<u16> {
        format!("Local\\DBSpoke.desktop.{session}")
            .encode_utf16()
            .chain([0])
            .collect()
    }

    // SQLite 的旧快照或写锁不能阻止断开。只有窗口持有未触发的手动重置事件；
    // 失效时先发信号，即使别的进程尚持有临时核对句柄，旧快照也不能再放行。
    pub struct Owner(OwnedHandle);
    impl Owner {
        pub fn new(session: &str) -> Option<Self> {
            let name = name(session);
            // SAFETY: 名称以 NUL 结尾，成功时只接管一次句柄，不复用同名对象。
            unsafe {
                SetLastError(0);
                let raw = CreateEventW(std::ptr::null(), 1, 0, name.as_ptr());
                if raw.is_null() {
                    return None;
                }
                let exists = GetLastError() == ERROR_ALREADY_EXISTS;
                let event = OwnedHandle::from_raw_handle(raw);
                (!exists).then_some(Self(event))
            }
        }
    }
    impl Drop for Owner {
        fn drop(&mut self) {
            unsafe {
                SetEvent(self.0.as_raw_handle());
            }
        }
    }
    pub fn live(session: &str) -> Result<bool, ()> {
        let name = name(session);
        // SAFETY: 仅打开，不创建；检查不会清除手动事件状态。
        unsafe {
            let raw = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, 0, name.as_ptr());
            if raw.is_null() {
                return if GetLastError() == ERROR_FILE_NOT_FOUND {
                    Ok(false)
                } else {
                    Err(())
                };
            }
            let handle = OwnedHandle::from_raw_handle(raw);
            match WaitForSingleObject(handle.as_raw_handle(), 0) {
                WAIT_TIMEOUT => Ok(true),
                WAIT_OBJECT_0 => Ok(false),
                _ => Err(()),
            }
        }
    }
}

// 其他平台保留普通重连，不以无法跨进程复核的替代时钟或 PID 签发证明。
#[cfg(not(windows))]
mod os {
    pub struct Owner;
    impl Owner {
        pub fn new(_: &str) -> Option<Self> {
            None
        }
    }
    pub fn clock() -> Option<super::Clock> {
        None
    }
    pub fn process(_: u32) -> Result<Option<i64>, ()> {
        Err(())
    }
    pub fn live(_: &str) -> Result<bool, ()> {
        Err(())
    }
}

// 复制工作区文件或从快照恢复到其他目录，不应继承原窗口持有的活动句柄。
fn event_key(db: &Connection, session: &str) -> Result<String> {
    let path = Path::new(db.path().ok_or_else(|| invalid(UNVERIFIED))?).canonicalize()?;
    let workspace = crate::store::revision_digest(path.as_os_str().as_encoded_bytes());
    Ok(format!("{workspace}.{session}"))
}

pub fn proof(db: &Connection, connection: &str) -> Result<DesktopProof> {
    inspect(db, connection, None, None)
}

pub fn valid_session(db: &Connection, connection: &str, session: &str) -> Result<bool> {
    Ok(inspect(db, connection, Some(session), None)?
        .session
        .is_some())
}

fn database_matches(profile: &Profile, database: &str, file: Option<String>) -> bool {
    if let Some(target) = &profile.network {
        return !target.database.is_empty()
            && crate::store::revision_digest(target.database.as_bytes()) == database;
    }
    if let Some(target) = &profile.redis {
        return target.database.to_string() == database;
    }
    profile.meilisearch.is_none()
        && profile.file_driver == FileDriver::Sqlite
        && file
            .is_some_and(|identity| crate::store::revision_digest(identity.as_bytes()) == database)
}

fn inspect(
    db: &Connection,
    connection: &str,
    session: Option<&str>,
    instance: Option<&str>,
) -> Result<DesktopProof> {
    let mut stmt = db.prepare(
        "SELECT d.session,d.pid,d.process_start,d.boot,d.last_sleep,d.last_wake,d.checked,d.failed,d.revision,d.database_id,t.file_identity
           FROM desktop_leases d JOIN agent_targets t ON d.connection=t.connection AND d.epoch=t.epoch
          WHERE d.connection=?1 AND (?2 IS NULL OR d.session=?2) AND (?3 IS NULL OR d.instance=?3)
          ORDER BY d.issued")?;
    let mut rows = stmt.query(params![connection, session, instance])?;
    let mut unknown = false;
    while let Some(row) = rows.next()? {
        let Some(now) = os::clock() else {
            unknown = true;
            break;
        };
        let cycle = Cycle {
            boot: row.get(3)?,
            sleep: row.get(4)?,
            wake: row.get(5)?,
        };
        if !now.fresh(&cycle, row.get(6)?) {
            continue;
        }
        let id: String = row.get(0)?;
        let start: i64 = row.get(2)?;
        match os::process(row.get(1)?) {
            Ok(Some(actual)) if start == actual && start > 0 => (),
            Ok(_) => continue,
            Err(()) => {
                unknown = true;
                continue;
            }
        }
        let profile = get_profile(db, connection)?;
        if row.get::<_, bool>(7)?
            || Uuid::parse_str(&id).is_err()
            || !database_matches(&profile, &row.get::<_, String>(9)?, row.get(10)?)
        {
            unknown = true;
            continue;
        }
        let revision: String = row.get(8)?;
        if profile.revision() != Some(revision.as_str()) {
            continue;
        }
        let Ok(key) = event_key(db, &id) else {
            unknown = true;
            continue;
        };
        match os::live(&key) {
            Ok(true) => {
                return Ok(DesktopProof {
                    session: Some(id),
                    unknown: false,
                });
            }
            Ok(false) => (),
            Err(()) => unknown = true,
        }
    }
    Ok(DesktopProof {
        session: None,
        unknown,
    })
}

fn epoch(db: &Connection, connection: &str) -> Result<i64> {
    db.query_row(
        "SELECT epoch FROM agent_targets WHERE connection=?",
        [connection],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| invalid(EXPIRED))
}

pub fn status(
    store: &Store,
    connection: &str,
    instance: &str,
    revision: &str,
) -> Result<DesktopProof> {
    let db = store.db()?;
    if get_profile(&db, connection)?.revision() != Some(revision) {
        return Err(invalid(EXPIRED));
    }
    inspect(&db, connection, None, Some(instance))
}

pub fn disconnect(store: &Store, instance: &str, connection: Option<&str>) -> Result<()> {
    store.db()?.execute(
        "DELETE FROM desktop_leases WHERE instance=?1 AND (?2 IS NULL OR connection=?2)",
        params![instance, connection],
    )?;
    Ok(())
}

// 活跃连接绝不归还连接池。每次复核都在同一句柄上执行新的只读请求；
// 不支持可靠健康检查或没有明确目标库的路径只保留原有的普通重连。
enum Driver {
    Sqlite(Connection, CheckedFile),
    Postgres(DatabaseConnection<sqlx::PgConnection>),
    Mysql(DatabaseConnection<sqlx::MySqlConnection>),
    Redis(crate::redis_store::Client),
}

// 只根据已保存的驱动类型判断能否建立证明，不解析凭据或打开目标。
pub(super) fn can_verify(profile: &Profile) -> bool {
    if !cfg!(windows) {
        return false;
    }
    if let Some(t) = &profile.network {
        return !t.database.is_empty()
            && ((t.driver.uses_postgres() && t.driver != crate::Driver::Questdb)
                || (t.driver.uses_mysql() && t.driver != crate::Driver::Sphinx));
    }
    profile.redis.is_some()
        || (profile.meilisearch.is_none() && profile.file_driver == FileDriver::Sqlite)
}

impl Driver {
    async fn open(profile: &Profile) -> Result<Option<Self>> {
        if let Some(target) = &profile.network {
            target.validate()?;
            if target.driver.uses_postgres() {
                return Ok(Some(Self::Postgres(
                    target.postgres(&profile.network_credentials()?).await?,
                )));
            }
            if target.driver.uses_mysql() {
                return Ok(Some(Self::Mysql(
                    target.mysql(&profile.network_credentials()?).await?,
                )));
            }
        } else if profile.redis.is_some() {
            return Ok(Some(Self::Redis(
                crate::redis_store::Client::from_profile(profile).await?,
            )));
        } else if profile.meilisearch.is_none() && profile.file_driver == FileDriver::Sqlite {
            let path = Path::new(&profile.path).canonicalize()?;
            if profile
                .workspace
                .as_ref()
                .is_some_and(|workspace| workspace.canonicalize().ok().as_ref() == Some(&path))
            {
                return Err(invalid("请选择业务数据库"));
            }
            let file = CheckedFile::open(&path).map_err(|_| invalid("无法核实数据库文件身份"))?;
            return Ok(Some(Self::Sqlite(crate::sqlite::open(&path, true)?, file)));
        }
        Ok(None)
    }

    async fn check(&mut self, profile: &Profile) -> Result<String> {
        let database: String = match self {
            Self::Sqlite(db, file) => {
                db.query_row("SELECT count(*) FROM main.sqlite_schema", [], |_| Ok(()))?;
                file.verify_identity(Path::new(&profile.path))?;
                return Ok(crate::store::revision_digest(&serde_json::to_vec(
                    &file.identity,
                )?));
            }
            Self::Redis(client) => {
                // 既有 Redis 客户端在握手中选库，独占会话随后只发 PING，不接受切库命令。
                client.test().await?;
                return Ok(profile
                    .redis
                    .as_ref()
                    .ok_or_else(|| invalid(EXPIRED))?
                    .database
                    .to_string());
            }
            Self::Postgres(db) => sqlx::query_scalar("SELECT pg_catalog.current_database()::text")
                .fetch_one(&mut **db)
                .await
                .map_err(crate::network::database_error)?,
            Self::Mysql(db) => sqlx::query_scalar("SELECT DATABASE()")
                .fetch_one(&mut **db)
                .await
                .map_err(crate::network::database_error)?,
        };
        if database.is_empty()
            || profile
                .network
                .as_ref()
                .is_none_or(|target| target.database != database)
        {
            return Err(invalid("无法核实当前数据库"));
        }
        Ok(crate::store::revision_digest(database.as_bytes()))
    }
}

/// 待发布会话不产生证明；只有 Tauri 确认窗口请求仍为当前代次后才调用 activate。
pub struct Session {
    profile: Profile,
    epoch: i64,
    checked: Clock,
    database: String,
    driver: Driver,
    session: String,
    activated: bool,
}

fn now() -> Result<Clock> {
    os::clock().ok_or_else(|| invalid(UNVERIFIED))
}

impl Session {
    pub async fn open(store: &Store, connection: &str, revision: &str) -> Result<Option<Self>> {
        if !cfg!(windows) {
            return Ok(None);
        }
        let (profile, epoch) = {
            let mut db = store.db()?;
            let tx = db.transaction()?;
            (get_profile(&tx, connection)?, epoch(&tx, connection)?)
        };
        if profile.revision() != Some(revision) {
            return Err(invalid(EXPIRED));
        }
        if !can_verify(&profile) {
            return Ok(None);
        }
        let started = now()?;
        let Some(mut driver) = Driver::open(&profile).await? else {
            return Ok(None);
        };
        let checked = now()?;
        let database = driver.check(&profile).await?;
        if started.cycle != checked.cycle {
            return Err(invalid(EXPIRED));
        }
        Ok(Some(Self {
            profile,
            epoch,
            checked,
            database,
            driver,
            session: Uuid::new_v4().to_string(),
            activated: false,
        }))
    }

    pub fn activate(&mut self, store: &Store, instance: &str) -> Result<Lease> {
        if std::mem::replace(&mut self.activated, true) {
            return Err(invalid(EXPIRED));
        }
        let mut db = store.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let pid = std::process::id();
        let process_start = os::process(pid)
            .ok()
            .flatten()
            .filter(|time| *time > 0)
            .ok_or_else(|| invalid(UNVERIFIED))?;
        let owner =
            os::Owner::new(&event_key(&tx, &self.session)?).ok_or_else(|| invalid(UNVERIFIED))?;
        let cycle = &self.checked.cycle;
        let id = &self.profile.id;
        let file = tx.query_row(
            "SELECT file_identity FROM agent_targets WHERE connection=?",
            [id],
            |row| row.get(0),
        )?;
        if epoch(&tx, id)? != self.epoch
            || !database_matches(&self.profile, &self.database, file)
            || get_profile(&tx, id)?.revision() != self.profile.revision()
            || !now()?.fresh(cycle, self.checked.tick)
        {
            return Err(invalid(EXPIRED));
        }
        // 清除同一工作区中已过期的崩溃残留；不改其他有效窗口的会话。
        tx.execute(
            "DELETE FROM desktop_leases WHERE boot<>?1 OR checked<=?2",
            params![cycle.boot, self.checked.tick - TTL],
        )?;
        tx.execute("INSERT INTO desktop_leases(connection,instance,session,pid,process_start,boot,last_sleep,last_wake,checked,epoch,revision,database_id)
                    VALUES(?,?,?,?,?,?,?,?,?,?,?,?)", params![id,instance,self.session,pid,process_start,cycle.boot,cycle.sleep,cycle.wake,self.checked.tick,self.epoch,self.profile.revision(),self.database])?;
        tx.commit()?;
        Ok(Lease {
            _owner: owner,
            id: self.session.clone(),
        })
    }

    pub async fn renew(&mut self, store: &Store) -> Result<()> {
        let id = &self.profile.id;
        if !valid_session(&store.db()?, id, &self.session)? {
            return Err(invalid(EXPIRED));
        }
        let started = now()?;
        if !started.fresh(&self.checked.cycle, self.checked.tick)
            || self.driver.check(&self.profile).await? != self.database
        {
            return Err(invalid(EXPIRED));
        }
        let mut db = store.db()?;
        // 在回滚日志模式，IMMEDIATE 的提交还可能等待读者。先取得独占锁再核时，
        // 避免在旧租约过期后才发布一个早已完成的健康检查。
        let tx = db.transaction_with_behavior(TransactionBehavior::Exclusive)?;
        let current = now()?;
        if !current.fresh(&started.cycle, started.tick) || !valid_session(&tx, id, &self.session)? {
            return Err(invalid(EXPIRED));
        }
        let changed = tx.execute(
            "UPDATE desktop_leases SET checked=?1
               WHERE connection=?2 AND session=?3 AND checked=?4 AND epoch=?5 AND database_id=?6
                 AND failed=0 AND checked>?7 AND checked<?1",
            params![
                started.tick,
                id,
                self.session,
                self.checked.tick,
                self.epoch,
                self.database,
                current.tick - TTL
            ],
        )?;
        if changed != 1 {
            return Err(invalid(EXPIRED));
        }
        tx.commit()?;
        self.checked = started;
        Ok(())
    }
}

/// 持有窗口专属撤销句柄，不能交给后台任务或 MCP。
pub struct Lease {
    _owner: os::Owner,
    id: String,
}
impl Lease {
    pub fn failed(self, store: &Store) -> Result<()> {
        let Self { _owner, id } = self;
        #[cfg(windows)]
        drop(_owner);
        store
            .db()?
            .execute("UPDATE desktop_leases SET failed=1 WHERE session=?", [id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lease_expires_at_fifteen_seconds_even_across_clock_changes() {
        let cycle = Cycle {
            boot: "one".into(),
            sleep: 30,
            wake: 40,
        };
        let mut clock = Clock {
            cycle: cycle.clone(),
            tick: TTL + 100,
        };
        assert!(clock.fresh(&cycle, 101));
        assert!(!clock.fresh(&cycle, 100));
        assert!(!clock.fresh(&cycle, clock.tick + 1));
        clock.cycle.sleep += 1;
        assert!(!clock.fresh(&cycle, clock.tick - 1));
        clock.cycle = cycle.clone();
        clock.cycle.wake += 1;
        assert!(!clock.fresh(&cycle, clock.tick - 1));
        clock.cycle = cycle.clone();
        clock.cycle.boot = "two".into();
        assert!(!clock.fresh(&cycle, clock.tick - 1));
    }

    fn fixture() -> (tempfile::TempDir, Store, Profile) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite3")).unwrap();
        let path = dir.path().join("fixture.db");
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE example(id INTEGER PRIMARY KEY)")
            .unwrap();
        let input = crate::ProfileInput {
            name: "fixture".into(),
            path: path.to_string_lossy().into_owned(),
            read_only: true,
            file_driver: FileDriver::Sqlite,
        };
        store.test(&input).unwrap();
        let profile = store.save(None, input).unwrap();
        assert_eq!(
            proof(&store.db().unwrap(), &profile.id).unwrap(),
            DesktopProof::default()
        );
        (dir, store, profile)
    }

    #[tokio::test]
    async fn ordinary_checks_and_unpublished_handles_do_not_issue_proof() {
        let (_dir, store, profile) = fixture();
        let session = Session::open(&store, &profile.id, profile.revision().unwrap())
            .await
            .unwrap();
        assert_eq!(session.is_some(), cfg!(windows));
        assert_eq!(
            proof(&store.db().unwrap(), &profile.id).unwrap(),
            DesktopProof::default()
        );
    }

    #[cfg(windows)]
    async fn open(store: &Store, profile: &Profile) -> Session {
        Session::open(store, &profile.id, profile.revision().unwrap())
            .await
            .unwrap()
            .unwrap()
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_are_independent_and_reconnect_cannot_resume_a_previous_session() {
        let (dir, store, profile) = fixture();
        let db = store.db().unwrap();
        let id = &profile.id;
        let mut first = open(&store, &profile).await;
        let lease = first.activate(&store, "window-1").unwrap();
        let mut second = open(&store, &profile).await;
        let other = second.activate(&store, "window-2").unwrap();
        first.renew(&store).await.unwrap();
        second.renew(&store).await.unwrap();
        assert_eq!(proof(&db, id).unwrap().session.as_ref(), Some(&lease.id));
        assert!(valid_session(&db, id, &other.id).unwrap());
        // 旧数据库快照也必须立即看到原生句柄失效。
        db.execute_batch("BEGIN").unwrap();
        assert!(valid_session(&db, id, &lease.id).unwrap());
        drop(lease);
        assert!(!valid_session(&db, id, &first.session).unwrap());
        db.execute_batch("ROLLBACK").unwrap();
        disconnect(&store, "window-1", Some(id)).unwrap();
        assert!(first.activate(&store, "window-1").is_err());
        let mut replacement = open(&store, &profile).await;
        let latest = replacement.activate(&store, "window-1").unwrap();
        let snapshot = dir.path().join("snapshot.sqlite3");
        std::fs::copy(db.path().unwrap(), &snapshot).unwrap();
        let snapshot = Connection::open(snapshot).unwrap();
        assert!(proof(&snapshot, id).unwrap().session.is_none());
        assert_ne!(first.session, latest.id);
        assert!(first.renew(&store).await.is_err());
        assert_eq!(proof(&db, id).unwrap().session.as_ref(), Some(&other.id));
        other.failed(&store).unwrap();
        assert!(valid_session(&db, id, &latest.id).unwrap());
        latest.failed(&store).unwrap();
        assert!(proof(&db, id).unwrap().unknown);
        assert!(replacement.renew(&store).await.is_err());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn pid_reuse_stale_health_and_changed_target_do_not_authorize() {
        let (_dir, store, profile) = fixture();
        let db = store.db().unwrap();
        let id = &profile.id;
        let mut session = open(&store, &profile).await;
        let lease = session.activate(&store, "first").unwrap();
        for change in [
            "process_start=process_start+1",
            "boot='other'",
            "last_sleep=last_sleep+1",
            "last_wake=last_wake+1",
            "database_id='other'",
            "checked=checked-150000000",
        ] {
            db.execute_batch("SAVEPOINT change").unwrap();
            db.execute_batch(&format!("UPDATE desktop_leases SET {change}"))
                .unwrap();
            assert!(!valid_session(&db, id, &lease.id).unwrap(), "{change}");
            db.execute_batch("ROLLBACK TO change; RELEASE change")
                .unwrap();
        }
        db.execute("UPDATE desktop_leases SET checked=checked-1", [])
            .unwrap();
        assert!(session.renew(&store).await.is_err());
        db.execute("UPDATE desktop_leases SET checked=checked-?", [TTL])
            .unwrap();
        assert!(session.renew(&store).await.is_err());
        let mut pending = open(&store, &profile).await;
        db.execute("UPDATE profiles SET path='other' WHERE id=?", [id])
            .unwrap();
        db.execute(
            "UPDATE profiles SET path=? WHERE id=?",
            params![profile.path, id],
        )
        .unwrap();
        assert!(pending.activate(&store, "second").is_err());
        assert!(!valid_session(&db, id, &lease.id).unwrap());
    }
}
