use super::*;
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
};

#[derive(Default)]
struct MemoryVault {
    entries: RefCell<HashMap<String, String>>,
    fail_write: Cell<bool>,
    wrong_read: Cell<bool>,
    fail_remove: Cell<bool>,
}

impl Vault for MemoryVault {
    fn write(&self, account: &str, token: &str) -> Result<()> {
        if self.fail_write.get() {
            return Err(invalid("模拟写入失败"));
        }
        self.entries
            .borrow_mut()
            .insert(account.into(), token.into());
        Ok(())
    }
    fn read(&self, account: &str) -> Result<Zeroizing<String>> {
        if self.wrong_read.get() {
            return Ok(Zeroizing::new("0".repeat(64)));
        }
        self.entries
            .borrow()
            .get(account)
            .cloned()
            .map(Zeroizing::new)
            .ok_or_else(|| invalid("无条目"))
    }
    fn remove(&self, account: &str) -> Result<()> {
        if self.fail_remove.get() {
            return Err(invalid("模拟删除失败"));
        }
        self.entries.borrow_mut().remove(account);
        Ok(())
    }
}

#[test]
fn local_copy_and_external_authentication_are_independent() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("workspace.db");
    let store = Store::open(path.clone())?;
    let vault = MemoryVault::default();
    let keys = DesktopKeys {
        store: &store,
        vault: &vault,
    };
    let intent = Uuid::new_v4().to_string();
    let issued = keys.issue(" A ", "备注", None, &intent)?;
    let id = &issued.id;
    assert_eq!(
        serde_json::to_value(&issued).unwrap(),
        serde_json::json!({"id": id})
    );
    assert!(keys.issue("A", "", None, &intent).is_err());
    let token = keys.reveal(id, 0)?;
    assert!(keys.reveal(id, 0)? == token);
    keys.check(id, 0)?;
    let clients = store.agent_clients()?;
    assert_eq!(clients.len(), 1);
    assert_eq!(clients[0].name, "A");
    assert_eq!(clients[0].note, "备注");
    assert_eq!(clients[0].generation, 0);
    assert!(clients[0].last_used.is_none());
    store.update_agent_key(id, 0, "B", "", None)?;
    assert!(store.update_agent_key(id, 0, "C", "", None).is_err());
    assert!(keys.reveal(id, 0).is_err());
    keys.manage(id, 1, ClientAction::Pause, None)?;
    assert!(keys.check(id, 2).is_err());
    assert!(keys.reveal(id, 2)? == token);
    keys.manage(id, 2, ClientAction::Resume, None)?;
    keys.check(id, 3)?;
    store
        .db()?
        .execute("UPDATE agent_credentials SET expires_at=unixepoch()-1", [])?;
    assert!(keys.check(id, 3).is_err());
    assert!(keys.reveal(id, 3)? == token);
    assert!(
        !std::fs::read(&path)?
            .windows(token.len())
            .any(|w| w == token.as_bytes())
    );
    let copy = dir.path().join("copy.db");
    std::fs::copy(path, &copy)?;
    let other = Store::open(copy)?;
    assert!(
        DesktopKeys {
            store: &other,
            vault: &vault
        }
        .reveal(id, 3)
        .is_err()
    );
    Ok(())
}

#[test]
fn failed_rotation_keeps_original_and_revocation_survives_vault_outage() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::open(dir.path().join("workspace.db"))?;
    let vault = MemoryVault::default();
    let keys = DesktopKeys {
        store: &store,
        vault: &vault,
    };
    let intent = Uuid::new_v4().to_string();
    vault.fail_write.set(true);
    assert!(keys.issue("A", "", None, &intent).is_err());
    assert!(store.agent_clients()?.is_empty());
    vault.fail_write.set(false);
    let id = keys.issue("A", "", None, &intent)?.id;
    let db = store.db()?;
    db.execute(
        "INSERT INTO profiles(id,name,path,read_only) VALUES('p','P','p',1)",
        [],
    )?;
    db.execute(
        "INSERT INTO agent_grants(id,client,connection,scope) VALUES('g',?,'p','{\"objects\":[]}')",
        [&id],
    )?;
    let generation = store.agent_clients()?[0].generation;
    let token = keys.reveal(&id, generation)?;
    vault.wrong_read.set(true);
    assert!(keys.reveal(&id, generation).is_err());
    assert!(
        keys.manage(&id, generation, ClientAction::Rotate, None)
            .is_err()
    );
    vault.wrong_read.set(false);
    assert!(keys.reveal(&id, generation)? == token);
    keys.check(&id, generation)?;
    assert_eq!(vault.entries.borrow().len(), 1);
    keys.manage(&id, generation, ClientAction::Rotate, None)?;
    assert!(Store::authenticate_agent_key(&db, &id, &token).is_err());
    assert!(
        keys.manage(&id, generation, ClientAction::Revoke, None)
            .is_err()
    );
    keys.check(&id, generation + 1)?;
    assert_eq!(
        db.query_row("SELECT id FROM agent_grants", [], |r| r.get::<_, String>(0))?,
        "g"
    );
    assert_eq!(vault.entries.borrow().len(), 1);
    vault.fail_remove.set(true);
    keys.manage(&id, generation + 1, ClientAction::Revoke, None)?;
    assert!(keys.reveal(&id, generation + 2).is_err());
    assert!(store.agent_clients()?.is_empty());
    assert!(store.agent_grants()?.is_empty());
    assert_eq!(vault.entries.borrow().len(), 1);
    vault.fail_remove.set(false);
    keys.try_clean_retired()?;
    assert!(vault.entries.borrow().is_empty());
    Ok(())
}

// 只操作本次临时工作区签发的密钥；不查找或枚举已有账号。
#[cfg(windows)]
#[test]
#[ignore = "需要当前用户的 Windows 凭据管理器"]
fn windows_vault_reopen_rotate_and_revoke() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("workspace.db");
    let store = Store::open(path.clone())?;
    let keys = store.desktop_keys();
    let id = keys
        .issue("测试", "", None, &Uuid::new_v4().to_string())?
        .id;
    let original = account(&store, &id, &current_hash(&store.db()?, &id, 0)?)?;
    let result = (|| -> Result<()> {
        let token = keys.reveal(&id, 0)?;
        let reopened = Store::open(path)?;
        let next = reopened.desktop_keys();
        if next.reveal(&id, 0)? != token || reopened.agent_client_for_key(&token)? != id {
            return Err(invalid("重开后密钥不一致"));
        }
        next.manage(&id, 0, ClientAction::Rotate, None)?;
        next.check(&id, 1)?;
        if reopened.agent_client_for_key(&token).is_ok() || SystemVault.read(&original).is_ok() {
            return Err(invalid("重置后旧密钥未失效"));
        }
        Ok(())
    })();
    let generation = store.agent_clients()?[0].generation;
    let active = account(&store, &id, &current_hash(&store.db()?, &id, generation)?)?;
    keys.manage(&id, generation, ClientAction::Revoke, None)?;
    keys.try_clean_retired()?;
    assert!(SystemVault.read(&active).is_err());
    assert_eq!(
        store
            .db()?
            .query_row("SELECT count(*) FROM retired_agent_keys", [], |r| r
                .get::<_, i64>(0))?,
        0
    );
    result
}
