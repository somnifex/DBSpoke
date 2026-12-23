//! Dameng (DM8) driver for [SQLx](https://github.com/transact-rs/sqlx) **0.9.x**.
//!
//! # Status
//!
//! **实验性（0.1.x）**：纯 Rust wire protocol、SQLx 执行/事务与 DM Spatial
//! 已通过真实 DM8 集成测试。TLS、游标分页和编译期 `query!` 尚未实现。
//!
//! - **M0:** protocol + async frame stream + STARTUP/LOGIN
//! - **M1:** `Database` / `Connection` / `Executor` / `Transaction` / 基础类型
//! - **M2:** 参数化查询、事务/保存点、标量类型、DM Spatial WKB/WKT/SRID
//!
//! 路线图见仓库 `docs/dameng.md`；工程与安全约定见 `docs/engineering.md`。
//!
//! # Tracing
//!
//! 驱动使用 [`tracing`] 发事件与 span，**不**内置 subscriber。
//! 应用需自行安装 `tracing-subscriber`（或兼容层）。常用 target：
//!
//! | target | 含义 |
//! |--------|------|
//! | `sqlx_dameng::connection` | 建连 / 握手 / close / ping |
//! | `sqlx_dameng::protocol` | 帧收发（trace 级别） |
//! | `sqlx_dameng::query` | 查询分发与完成 |
//!
//! Span 名：`dameng.handshake`、`dameng.query`。密码与绑定值不会写入字段。

#![deny(rust_2018_idioms)]
// missing_docs 待公共 API rustdoc 补齐后改为 warn/deny（见 docs/engineering.md）。

#[macro_use]
extern crate sqlx_core;

pub(crate) use sqlx_core::driver_prelude::*;
use sqlx_core::executor::Executor;

mod arguments;
mod column;
mod connection;
mod database;
mod error;
mod options;
mod query_result;
mod row;
mod statement;
mod transaction;
mod type_checking;
mod type_info;
/// Encode / Decode 实现（由 sqlx `Type`/`Encode`/`Decode` 消费）。
pub mod types;
mod value;

pub use arguments::DmArguments;
pub use column::DmColumn;
pub use connection::DmConnection;
pub use database::Dameng;
pub use options::DmConnectOptions;
pub use query_result::DmQueryResult;
pub use row::DmRow;
pub use statement::DmStatement;
pub use transaction::DmTransactionManager;
pub use type_info::DmTypeInfo;
pub use types::DmGeometry;
pub use value::{DmValue, DmValueRef};

/// [`sqlx_core::pool::Pool`] 特化到 Dameng。
pub type DmPool = sqlx_core::pool::Pool<Dameng>;

/// [`sqlx_core::pool::PoolOptions`] 特化到 Dameng。
pub type DmPoolOptions = sqlx_core::pool::PoolOptions<Dameng>;

/// [`Executor<'_, Database = Dameng>`] 别名。
pub trait DmExecutor<'c>: Executor<'c, Database = Dameng> {}
impl<'c, T: Executor<'c, Database = Dameng>> DmExecutor<'c> for T {}

/// [`sqlx_core::transaction::Transaction`] 特化到 Dameng。
pub type DmTransaction<'c> = sqlx_core::transaction::Transaction<'c, Dameng>;

/// 本驱动锁定的 sqlx-core 主版本要求。
pub const SQLX_CORE_VERSION_REQ: &str = "0.9";

impl_into_arguments_for_arguments!(DmArguments);
impl_acquire!(Dameng, DmConnection);
impl_column_index_for_row!(DmRow);
impl_column_index_for_statement!(DmStatement);
impl_encode_for_option!(Dameng);
