use rusqlite::params;
use serde::Serialize;

use crate::{Profile, QueryOutput, Result, Store};

pub enum QueryStatus {
    Completed,
    Failed,
    Cancelled,
    Unknown,
}

impl QueryStatus {
    pub fn from_result(result: &std::result::Result<QueryOutput, String>) -> Self {
        match result {
            Ok(output) if output.outcome_unknown => Self::Unknown,
            Ok(output) if output.cancelled => Self::Cancelled,
            Ok(output) if output.error.is_none() => Self::Completed,
            _ => Self::Failed,
        }
    }

    fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    id: i64,
    target: String,
    finished_at: i64,
    status: String,
    elapsed_ms: i64,
    returned_rows: i64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage<T> {
    pub entries: Vec<T>,
    pub has_more: bool,
}

impl<T> HistoryPage<T> {
    // 多取一条判定整页是否为末页。以最后一条可见记录的 ID 继续读取。
    pub(crate) const FETCH: i64 = 201;

    pub(crate) fn new(mut entries: Vec<T>) -> Self {
        let has_more = entries.len() == Self::FETCH as usize;
        if has_more {
            entries.pop();
        }
        Self { entries, has_more }
    }
}

fn history_target(name: &str, database: Option<&str>, detail: Option<&str>) -> String {
    [Some(name), database, detail]
        .into_iter()
        .flatten()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

impl Store {
    pub fn query_history_enabled(&self) -> Result<bool> {
        Ok(self.db()?.query_row(
            "SELECT query_history_enabled FROM workspace_settings WHERE id = 1",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn set_query_history_enabled(&self, enabled: bool) -> Result<()> {
        self.db()?.execute(
            "UPDATE workspace_settings SET query_history_enabled = ? WHERE id = 1",
            [enabled],
        )?;
        Ok(())
    }

    pub fn record_query(
        &self,
        profile: &Profile,
        target_detail: Option<&str>,
        status: QueryStatus,
        elapsed_ms: i64,
        returned_rows: i64,
    ) -> Result<bool> {
        let redis = profile.redis.as_ref().map(|r| format!("DB {}", r.database));
        let database = profile
            .network
            .as_ref()
            .map(|n| n.database.as_str())
            .or(redis.as_deref());
        let target = history_target(&profile.name, database, target_detail);
        let mut db = self.db()?;
        let tx = db.transaction()?;
        let inserted = tx.execute(
            "INSERT INTO query_history (connection, target, status, elapsed_ms, returned_rows)
             SELECT ?, ?, ?, ?, ? FROM workspace_settings WHERE id = 1 AND query_history_enabled = 1",
            params![
                profile.id,
                target,
                status.as_str(),
                elapsed_ms,
                returned_rows
            ],
        )?;
        if inserted == 0 {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM query_history WHERE id <= (SELECT max(id) - 10000 FROM query_history)",
            [],
        )?;
        tx.commit()?;
        Ok(true)
    }

    pub fn query_history(&self, search: &str) -> Result<Vec<HistoryEntry>> {
        Ok(self.query_history_page(search, None)?.entries)
    }

    pub fn query_history_page(
        &self,
        search: &str,
        before: Option<i64>,
    ) -> Result<HistoryPage<HistoryEntry>> {
        let db = self.db()?;
        let mut query = db.prepare(
            "SELECT id, target, finished_at, status, elapsed_ms, returned_rows
               FROM query_history
              WHERE id < ? AND instr(lower(target), lower(?)) > 0
              ORDER BY id DESC LIMIT ?",
        )?;
        Ok(HistoryPage::new(
            query
                .query_map(
                    params![
                        before.unwrap_or(i64::MAX),
                        search.trim(),
                        HistoryPage::<HistoryEntry>::FETCH
                    ],
                    |row| {
                        Ok(HistoryEntry {
                            id: row.get(0)?,
                            target: row.get(1)?,
                            finished_at: row.get(2)?,
                            status: row.get(3)?,
                            elapsed_ms: row.get(4)?,
                            returned_rows: row.get(5)?,
                        })
                    },
                )?
                .collect::<rusqlite::Result<_>>()?,
        ))
    }

    pub fn clear_query_history(&self) -> Result<()> {
        self.db()?.execute("DELETE FROM query_history", [])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_target_omits_empty_segments() {
        assert_eq!(history_target("MySQL", Some(""), None), "MySQL");
        assert_eq!(
            history_target("MySQL", Some(""), Some("orders")),
            "MySQL / orders"
        );
        assert_eq!(
            history_target("MySQL", Some("app"), Some(" ")),
            "MySQL / app"
        );
        assert_eq!(
            history_target("PG", Some("app"), Some("app")),
            "PG / app / app"
        );
        assert_eq!(history_target("Redis", Some("DB 0"), None), "Redis / DB 0");
    }

    #[test]
    fn page_cursors_do_not_repeat_rows_after_an_insert() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite3")).unwrap();
        let db = store.db().unwrap();
        db.execute_batch("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n < 205)
            INSERT INTO query_history(connection,target,status,elapsed_ms,returned_rows) SELECT 'db','report','completed',1,0 FROM ids;
            INSERT INTO agent_audit(grant_id,operation,succeeded) SELECT 'client','list_connections',1 FROM query_history;").unwrap();
        let first = store.query_history_page("report", None).unwrap();
        assert!(first.has_more);
        assert_eq!(first.entries.len(), 200);
        db.execute_batch("INSERT INTO query_history(connection,target,status,elapsed_ms,returned_rows) VALUES('db','report','completed',0,0)").unwrap();
        let next = store
            .query_history_page("report", Some(first.entries[199].id))
            .unwrap();
        assert!(!next.has_more);
        assert_eq!(next.entries.len(), 5);
        assert_eq!(next.entries[0].id, 5);
        assert_eq!(store.agent_audit().unwrap().len(), 200);
        assert!(store.agent_audit_page(None).unwrap().has_more);
        assert_eq!(store.agent_audit_page(Some(6)).unwrap().entries.len(), 5);
        let history = store.query_history_page("report", Some(201)).unwrap();
        let audit = store.agent_audit_page(Some(201)).unwrap();
        assert_eq!((history.entries.len(), history.has_more), (200, false));
        assert_eq!((audit.entries.len(), audit.has_more), (200, false));
    }

    #[test]
    fn reopens_with_only_searchable_query_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("workspace.sqlite3");
        let store = Store::open(path.clone()).unwrap();
        store
            .db()
            .unwrap()
            .execute_batch(
                "INSERT INTO profiles (id, name, path, read_only)
             VALUES ('existing', '旧连接', 'data.sqlite3', 0);",
            )
            .unwrap();
        let store = Store::open(path.clone()).unwrap();
        let existing = store.get("existing").unwrap();
        assert_eq!(existing.file_driver, crate::FileDriver::Sqlite);
        let mut renamed = existing.clone();
        renamed.name = "Report 旧连接".into();
        store
            .record_query(&existing, None, QueryStatus::Failed, 43, 0)
            .unwrap();
        store
            .record_query(&renamed, Some("分析"), QueryStatus::Completed, 17, 2)
            .unwrap();

        let entries = store.query_history(" 旧连接 ").unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].target, "Report 旧连接 / 分析");
        assert_eq!(entries[1].target, existing.name);
        assert_eq!(entries[0].status, "completed");
        assert!(entries[0].finished_at > 0);
        assert_eq!(entries[0].elapsed_ms, 17);
        assert_eq!(entries[0].returned_rows, 2);
        assert_eq!(entries[1].status, "failed");
        assert_eq!(store.query_history("report").unwrap().len(), 1);
        assert_eq!(store.query_history("分析").unwrap().len(), 1);
        assert!(store.query_history("%").unwrap().is_empty());
        assert!(store.query_history_enabled().unwrap());
        store.set_query_history_enabled(false).unwrap();
        let store = Store::open(path).unwrap();
        assert!(!store.query_history_enabled().unwrap());
        assert!(
            !store
                .record_query(&existing, None, QueryStatus::Completed, 10, 1)
                .unwrap()
        );
        assert_eq!(store.query_history("").unwrap().len(), 2);
        store.set_query_history_enabled(true).unwrap();
        assert!(
            store
                .record_query(&existing, None, QueryStatus::Completed, 20, 1)
                .unwrap()
        );

        let db = store.db().unwrap();
        let mut query = db
            .prepare("SELECT name FROM pragma_table_info('query_history')")
            .unwrap();
        let columns: Vec<String> = query
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            columns,
            [
                "id",
                "connection",
                "target",
                "finished_at",
                "status",
                "elapsed_ms",
                "returned_rows"
            ]
        );
        store.clear_query_history().unwrap();
        assert!(store.query_history("").unwrap().is_empty());
        assert_eq!(store.list().unwrap().len(), 1);
    }
}
