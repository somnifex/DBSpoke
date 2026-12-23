use sqlx_core::database::Database;
use sqlx_core::sql_str::SqlStr;
use sqlx_core::transaction::{
    TransactionManager, begin_ansi_transaction_sql, commit_ansi_transaction_sql,
    rollback_ansi_transaction_sql,
};

use crate::error::Error;
use crate::executor::Executor;
use crate::{Dameng, DmConnection};

/// Transaction manager for Dameng.
pub struct DmTransactionManager;

impl DmTransactionManager {
    pub(crate) async fn rollback_now(conn: &mut DmConnection) -> Result<(), Error> {
        if !conn.needs_rollback {
            return Ok(());
        }
        conn.transaction_depth = conn.transaction_depth.max(1);
        conn.needs_rollback = false;
        Self::rollback(conn).await
    }
}

impl TransactionManager for DmTransactionManager {
    type Database = Dameng;

    async fn begin(conn: &mut DmConnection, statement: Option<SqlStr>) -> Result<(), Error> {
        let depth = conn.transaction_depth;
        match statement {
            Some(_) if depth > 0 => return Err(Error::InvalidSavePointStatement),
            Some(statement) => {
                conn.execute(statement).await?;
            }
            None if depth == 0 => {
                conn.auto_commit = false;
            }
            None => {
                conn.execute(begin_ansi_transaction_sql(depth)).await?;
            }
        }
        conn.transaction_depth += 1;
        Ok(())
    }

    async fn commit(conn: &mut DmConnection) -> Result<(), Error> {
        if conn.transaction_depth == 0 {
            return Ok(());
        }
        if conn.transaction_depth == 1 {
            use dameng_protocol::message::{COMMIT, CommitMessage};
            let payload = CommitMessage.encode_payload();
            conn.stream
                .send_message(COMMIT, conn.handle, &payload)
                .await
                .map_err(crate::error::map_err)?;
            let (frame, body) = conn
                .stream
                .recv_message()
                .await
                .map_err(crate::error::map_err)?;
            if frame.response_code < 0 {
                return Err(Error::Protocol(format!(
                    "COMMIT failed: code={} body={}",
                    frame.response_code,
                    String::from_utf8_lossy(&body)
                )));
            }
            conn.auto_commit = true;
            conn.handle = 0;
        } else {
            conn.execute(commit_ansi_transaction_sql(conn.transaction_depth))
                .await?;
        }
        conn.transaction_depth -= 1;
        Ok(())
    }

    async fn rollback(conn: &mut DmConnection) -> Result<(), Error> {
        if conn.transaction_depth == 0 {
            return Ok(());
        }
        if conn.transaction_depth == 1 {
            use dameng_protocol::message::{ROLLBACK, RollbackMessage};
            let payload = RollbackMessage.encode_payload();
            conn.stream
                .send_message(ROLLBACK, conn.handle, &payload)
                .await
                .map_err(crate::error::map_err)?;
            let (frame, body) = conn
                .stream
                .recv_message()
                .await
                .map_err(crate::error::map_err)?;
            if frame.response_code < 0 {
                return Err(Error::Protocol(format!(
                    "ROLLBACK failed: code={} body={}",
                    frame.response_code,
                    String::from_utf8_lossy(&body)
                )));
            }
            conn.auto_commit = true;
            conn.handle = 0;
        } else {
            conn.execute(rollback_ansi_transaction_sql(conn.transaction_depth))
                .await?;
        }
        conn.transaction_depth -= 1;
        Ok(())
    }

    fn start_rollback(conn: &mut DmConnection) {
        if conn.transaction_depth > 0 {
            conn.needs_rollback = true;
            conn.transaction_depth -= 1;
            if conn.transaction_depth == 0 {
                conn.auto_commit = true;
            }
        }
    }

    fn get_transaction_depth(conn: &<Self::Database as Database>::Connection) -> usize {
        conn.transaction_depth
    }
}
