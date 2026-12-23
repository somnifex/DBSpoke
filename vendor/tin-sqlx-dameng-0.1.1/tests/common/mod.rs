//! 集成测试公共辅助：读取 `DM_DATABASE_URL`，未设置时跳过。

use std::sync::Once;

static TRACING: Once = Once::new();

/// 初始化 tracing（幂等）。密码不会出现在默认字段中。
pub fn init_tracing() {
    TRACING.call_once(|| {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "sqlx_dameng=debug,info".into()),
            )
            .with_test_writer()
            .try_init();
    });
}

/// 返回 `DM_DATABASE_URL`；未设置或为空则返回 `None`（调用方应 skip）。
#[cfg(feature = "integration-dm8")]
pub fn database_url() -> Option<String> {
    std::env::var("DM_DATABASE_URL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
