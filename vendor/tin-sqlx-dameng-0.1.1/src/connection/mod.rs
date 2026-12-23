//! Dameng 连接：握手、生命周期与 sqlx `Connection` 实现。
//!
//! 子模块：
//! - [`establish`]：STARTUP / LOGIN / 会话选项
//! - [`stream`]：帧读写（TCP / TLS）
//! - [`executor`]：`Executor` / prepare / 查询执行

mod establish;
mod executor;
mod result;
mod stream;

use std::fmt::{self, Debug, Formatter};
use std::future::Future;
use std::sync::Arc;

use dameng_types::encoding::ServerEncoding;
use sqlx_core::common::StatementCache;
use sqlx_core::connection::{Connection, LogSettings};
use sqlx_core::sql_str::SqlSafeStr;
use sqlx_core::transaction::Transaction;
use tracing::{debug, info};

pub(crate) use establish::handshake;
pub(crate) use stream::DmStream;

use crate::Dameng;
use crate::error::{Error, Result, map_err};
use crate::options::DmConnectOptions;
use crate::statement::DmStatementMetadata;
use crate::transaction::DmTransactionManager;

/// 一条到 Dameng 的物理连接。
///
/// 由 [`DmConnectOptions`] / `Pool` 创建；实现 sqlx [`Connection`]。
pub struct DmConnection {
    pub(crate) stream: DmStream,
    /// 服务端语句/会话句柄（部分路径会在 ROLLBACK 后清零）。
    pub(crate) handle: u32,
    /// 文本编解码使用的服务端字符集。
    pub(crate) server_encoding: ServerEncoding,
    /// 是否在无事务时自动 COMMIT。
    pub(crate) auto_commit: bool,
    /// 事务嵌套深度（0 = 无事务）。
    pub(crate) transaction_depth: usize,
    /// Drop 事务时若未完成 rollback，置位后在下次操作前补滚。
    pub(crate) needs_rollback: bool,
    result_row_limit: usize,
    /// FETCH / 行缓冲上限提示（来自连接选项；当前用于缓存配置）。
    #[allow(dead_code)]
    pub(crate) max_row_size: Option<i32>,
    /// 客户端 statement 元数据缓存（列信息等）。
    pub(crate) cache_statement: StatementCache<Arc<DmStatementMetadata>>,
    /// sqlx 慢查询 / 语句日志级别。
    #[allow(dead_code)]
    pub(crate) log_settings: LogSettings,
}

impl DmConnection {
    /// 按选项完成握手、下发会话选项并构造连接。
    pub(crate) async fn establish(options: &DmConnectOptions) -> Result<Self> {
        let (mut stream, info) = handshake(options).await.map_err(map_err)?;
        establish::apply_session_options(&mut stream, 0, options)
            .await
            .map_err(map_err)?;
        info!(
            target: "sqlx_dameng::connection",
            session_id = info.session_id,
            encoding = ?info.server_encoding,
            isolation = ?options.isolation_level,
            schema = ?options.schema,
            "connection established"
        );
        Ok(Self {
            stream,
            handle: 0,
            server_encoding: info.server_encoding,
            auto_commit: options.auto_commit,
            transaction_depth: 0,
            needs_rollback: false,
            result_row_limit: usize::MAX,
            max_row_size: options.max_row_size,
            cache_statement: StatementCache::new(options.statement_cache_capacity),
            log_settings: options.log_settings.clone(),
        })
    }

    /// Cap rows buffered for a result set on this connection.
    pub fn set_result_row_limit(&mut self, limit: usize) {
        self.result_row_limit = limit;
    }

    /// 清理挂起的 rollback 标记，保证连接可安全复用。
    pub(crate) async fn ensure_clean(&mut self) -> Result<()> {
        if self.needs_rollback {
            debug!(target: "sqlx_dameng::connection", "flushing deferred rollback");
            let _ = DmTransactionManager::rollback_now(self).await;
            self.needs_rollback = false;
        }
        Ok(())
    }
}

impl Debug for DmConnection {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_struct("DmConnection")
            .field("auto_commit", &self.auto_commit)
            .field("transaction_depth", &self.transaction_depth)
            .field("statement_cache", &self.cache_statement.len())
            .finish()
    }
}

impl Connection for DmConnection {
    type Database = Dameng;
    type Options = DmConnectOptions;

    async fn close(mut self) -> Result<()> {
        debug!(target: "sqlx_dameng::connection", "close");
        let _ = self.stream.shutdown().await;
        Ok(())
    }

    async fn close_hard(mut self) -> Result<()> {
        debug!(target: "sqlx_dameng::connection", "close_hard");
        let _ = self.stream.shutdown().await;
        Ok(())
    }

    async fn ping(&mut self) -> Result<()> {
        self.ensure_clean().await?;
        use dameng_protocol::frame::Frame;
        use dameng_protocol::message::{ACK, READY};
        let ready = Frame::new(READY, 0, 0);
        self.stream
            .write_all(&ready.encode())
            .await
            .map_err(map_err)?;
        let (frame, _) = self.stream.recv_message().await.map_err(map_err)?;
        if frame.msg_type != ACK && frame.response_code < 0 {
            return Err(Error::Protocol(format!(
                "ping failed: msg_type={} code={}",
                frame.msg_type, frame.response_code
            )));
        }
        Ok(())
    }

    fn begin(
        &mut self,
    ) -> impl Future<Output = Result<Transaction<'_, Self::Database>, Error>> + Send + '_ {
        Transaction::begin(self, None)
    }

    fn begin_with(
        &mut self,
        statement: impl SqlSafeStr,
    ) -> impl Future<Output = Result<Transaction<'_, Self::Database>, Error>> + Send + '_
    where
        Self: Sized,
    {
        Transaction::begin(self, Some(statement.into_sql_str()))
    }

    fn cached_statements_size(&self) -> usize {
        self.cache_statement.len()
    }

    async fn clear_cached_statements(&mut self) -> Result<()> {
        self.cache_statement.clear();
        Ok(())
    }

    fn shrink_buffers(&mut self) {}

    async fn flush(&mut self) -> Result<()> {
        Ok(())
    }

    fn should_flush(&self) -> bool {
        false
    }
}
