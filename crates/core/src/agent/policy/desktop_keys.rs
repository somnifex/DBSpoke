use super::{
    ClientAction, ClientInfo, Store, invalid, policy, validate_client_name, validate_client_note,
    validate_expiry,
};
use crate::{
    Result,
    store::{revision_digest, with_agent_credential},
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Serialize)]
pub struct DesktopKey {
    pub id: String,
}

// 列表只读工作区，既不解锁凭据库也不为旧密钥补造原文。
pub(super) fn load_notes(db: &Connection, clients: &mut [ClientInfo]) -> Result<()> {
    if !db.table_exists(None, "agent_key_notes")? {
        return Ok(());
    }
    let mut notes = db.prepare("SELECT note FROM agent_key_notes WHERE client=?")?;
    for client in clients {
        client.note = notes
            .query_row([&client.id], |r| r.get(0))
            .optional()?
            .unwrap_or_default();
    }
    Ok(())
}

fn save_note(tx: &Connection, id: &str, note: &str) -> Result<()> {
    tx.execute_batch("CREATE TABLE IF NOT EXISTS agent_key_notes (
        client TEXT PRIMARY KEY REFERENCES agent_clients(id) ON DELETE CASCADE, note TEXT NOT NULL)")?;
    tx.execute(
        "INSERT INTO agent_key_notes(client,note) VALUES(?,?)
        ON CONFLICT(client) DO UPDATE SET note=excluded.note",
        params![id, note],
    )?;
    Ok(())
}

trait Vault {
    fn write(&self, account: &str, token: &str) -> Result<()>;
    fn read(&self, account: &str) -> Result<Zeroizing<String>>;
    fn remove(&self, account: &str) -> Result<()>;
}

struct SystemVault;

impl Vault for SystemVault {
    fn write(&self, account: &str, token: &str) -> Result<()> {
        with_agent_credential(account, |entry| entry.set_password(token))
    }

    fn read(&self, account: &str) -> Result<Zeroizing<String>> {
        with_agent_credential(account, |entry| entry.get_password().map(Zeroizing::new))
    }

    fn remove(&self, account: &str) -> Result<()> {
        with_agent_credential(account, |entry| match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(error),
        })
    }
}

pub struct DesktopKeys<'a> {
    store: &'a Store,
    vault: &'a dyn Vault,
}

impl Store {
    pub fn desktop_keys(&self) -> DesktopKeys<'_> {
        DesktopKeys {
            store: self,
            vault: &SystemVault,
        }
    }

    pub fn update_agent_key(
        &self,
        id: &str,
        generation: i64,
        name: &str,
        note: &str,
        expires: Option<i64>,
    ) -> Result<()> {
        let name = validate_client_name(name)?;
        validate_client_note(note)?;
        let mut db = self.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        validate_expiry(&tx, expires)?;
        if tx.execute(
            "UPDATE agent_clients SET name=?,generation=generation+1 WHERE id=? AND generation=?",
            params![name, id, generation],
        )? != 1
            || tx.execute(
                "UPDATE agent_credentials SET expires_at=? WHERE client=?",
                params![expires, id],
            )? != 1
        {
            return Err(stale());
        }
        save_note(&tx, id, note)?;
        tx.execute("UPDATE agent_policy SET revision=revision+1 WHERE id=1", [])?;
        tx.execute(
            "INSERT INTO agent_changes(client,operation) VALUES(?,'编辑密钥')",
            [id],
        )?;
        tx.commit()?;
        Ok(())
    }
}

fn stale() -> crate::Error {
    invalid("密钥已变更或已撤销，请刷新后重试")
}

fn current_hash(tx: &Connection, id: &str, generation: i64) -> Result<[u8; 32]> {
    tx.query_row(
        "SELECT k.token_hash FROM agent_credentials k JOIN agent_clients c ON k.client=c.id
        WHERE c.id=? AND c.generation=?",
        params![id, generation],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(stale)
}

// generation 也会因授权或元数据变更而增长，不能用作凭据库的持久引用。
// 只用当前工作区、规范的客户标识和摘要派生账号，每次重置都是独立的新条目。
fn account(store: &Store, id: &str, hash: &[u8; 32]) -> Result<String> {
    let client = Uuid::parse_str(id).map_err(|_| stale())?;
    if client.to_string() != id {
        return Err(stale());
    }
    let scope = store.agent_credential_scope()?;
    Ok(revision_digest(
        &[scope.as_bytes(), client.as_bytes(), hash].concat(),
    ))
}

fn retire(tx: &Connection, id: &str, hash: &[u8; 32]) -> Result<()> {
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS retired_agent_keys (
        client TEXT NOT NULL, token_hash BLOB NOT NULL, PRIMARY KEY(client,token_hash))",
    )?;
    tx.execute(
        "INSERT OR IGNORE INTO retired_agent_keys(client,token_hash) VALUES(?,?)",
        params![id, hash],
    )?;
    Ok(())
}

impl DesktopKeys<'_> {
    pub fn issue(
        &self,
        name: &str,
        note: &str,
        expires: Option<i64>,
        intent: &str,
    ) -> Result<DesktopKey> {
        validate_client_note(note)?;
        let mut db = self.store.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let issued = Store::issue_key_in_tx(&tx, name, expires, intent)?;
        let token = Zeroizing::new(issued.token);
        save_note(&tx, &issued.id, note)?;
        self.commit_new(tx, &issued.id, &token)?;
        Ok(DesktopKey { id: issued.id })
    }

    pub fn manage(
        &self,
        id: &str,
        generation: i64,
        action: ClientAction,
        expires: Option<i64>,
    ) -> Result<()> {
        let mut db = self.store.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let retiring = matches!(action, ClientAction::Rotate | ClientAction::Revoke);
        if retiring {
            retire(&tx, id, &current_hash(&tx, id, generation)?)?;
        }
        let token = Store::manage_client_in_tx(&tx, id, generation, action, expires)?;
        if let Some(token) = token {
            self.commit_new(tx, id, &Zeroizing::new(token))?;
        } else {
            tx.commit()?;
        }
        if retiring {
            self.clean_retired();
        }
        Ok(())
    }

    fn commit_new(&self, tx: Transaction<'_>, id: &str, token: &str) -> Result<()> {
        let hash = Sha256::digest(token.as_bytes()).into();
        let handle = account(self.store, id, &hash)?;
        // 写入后先回读。提交失败只能删本次新条目，旧条目仍对应已提交的摘要。
        let result = (|| {
            self.vault.write(&handle, token)?;
            let saved = self.vault.read(&handle)?;
            if !bool::from(saved.as_bytes().ct_eq(token.as_bytes())) {
                return Err(invalid("系统凭据库未能确认新密钥，未保存此次变更"));
            }
            tx.commit()?;
            Ok(())
        })();
        if result.is_err()
            && self.vault.remove(&handle).is_err()
            && let Ok(db) = self.store.db()
        {
            let _ = retire(&db, id, &hash);
        }
        result
    }

    // 已撤销的摘要立即失效，即使系统凭据库暂时不可用也不恢复授权。
    // 队列只保存身份和摘要，重试时重新派生账号并排除当前仍在使用的条目。
    pub fn clean_retired(&self) {
        let _ = self.try_clean_retired();
    }

    fn try_clean_retired(&self) -> Result<()> {
        let db = self.store.db()?;
        if !db.table_exists(None, "retired_agent_keys")? {
            return Ok(());
        }
        let rows = db.prepare("SELECT client,token_hash FROM retired_agent_keys r WHERE NOT EXISTS
            (SELECT 1 FROM agent_credentials k WHERE k.client=r.client AND k.token_hash=r.token_hash)")?
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, [u8;32]>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (id, hash) in rows {
            if let Ok(handle) = account(self.store, &id, &hash)
                && self.vault.remove(&handle).is_ok()
            {
                db.execute(
                    "DELETE FROM retired_agent_keys WHERE client=? AND token_hash=?",
                    params![id, hash],
                )?;
            }
        }
        Ok(())
    }

    fn read_current(
        &self,
        tx: &Connection,
        id: &str,
        generation: i64,
    ) -> Result<Zeroizing<String>> {
        let hash = current_hash(tx, id, generation)?;
        let token = self.vault.read(&account(self.store, id, &hash)?)?;
        if token.len() != 64
            || !bool::from(
                hash.as_slice()
                    .ct_eq(Sha256::digest(token.as_bytes()).as_slice()),
            )
        {
            return Err(invalid("无法确认此密钥，请重置后重试"));
        }
        Ok(token)
    }

    pub fn reveal(&self, id: &str, generation: i64) -> Result<Zeroizing<String>> {
        let mut db = self.store.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let token = self.read_current(&tx, id, generation)?;
        tx.execute(
            "INSERT INTO agent_changes(client,operation) VALUES(?,'读取密钥原文')",
            [id],
        )?;
        tx.commit()?;
        Ok(token)
    }

    // 仅校验身份和有效状态，不读取业务库、创建会话或冒充外部调用。
    pub fn check(&self, id: &str, generation: i64) -> Result<()> {
        let mut db = self.store.db()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let token = self.read_current(&tx, id, generation)?;
        let valid = !policy(&tx)?.settings.paused
            && Store::authenticate_agent_key(&tx, id, &token).ok() == Some(generation);
        let event = if valid {
            "密钥身份检查通过"
        } else {
            "密钥身份检查未通过"
        };
        tx.execute(
            "INSERT INTO agent_changes(client,operation) VALUES(?,?)",
            params![id, event],
        )?;
        tx.commit()?;
        if !valid {
            return Err(invalid("密钥检查未通过，请核对暂停状态和有效期"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
