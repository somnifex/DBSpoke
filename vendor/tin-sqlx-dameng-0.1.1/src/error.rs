//! 错误类型：对外对齐 `sqlx_core::Error`，对内使用 [`DriverError`]。
//!
//! - 握手 / 帧 IO / DSN：[`DriverError`]
//! - sqlx `Connection` / `Executor`：经 [`map_err`] 转为 [`Error`]
//! - 服务端业务错误：在 executor 中包装为 `Error::Database`

pub(crate) use sqlx_core::error::{Error, Result};

/// 驱动内部错误（建连、协议、配置），尚未进入 sqlx 错误模型前使用。
#[derive(Debug)]
pub enum DriverError {
    /// 协议解析 / 编解码失败。
    Protocol(dameng_protocol::Error),
    /// 底层 IO。
    Io(std::io::Error),
    /// TCP / 握手阶段失败。
    ConnectionFailed(String),
    /// 认证失败。
    AuthFailed(String),
    /// DSN / 选项非法。
    Config(String),
    /// 未处于已连接状态。
    NotConnected,
    /// 超时（如 connect_timeout）。
    Timeout(String),
}

impl std::fmt::Display for DriverError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DriverError::Protocol(e) => write!(f, "protocol error: {e}"),
            DriverError::Io(e) => write!(f, "io error: {e}"),
            DriverError::ConnectionFailed(s) => write!(f, "connection failed: {s}"),
            DriverError::AuthFailed(s) => write!(f, "authentication failed: {s}"),
            DriverError::Config(s) => write!(f, "config error: {s}"),
            DriverError::NotConnected => write!(f, "not connected"),
            DriverError::Timeout(s) => write!(f, "timeout: {s}"),
        }
    }
}

impl std::error::Error for DriverError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DriverError::Protocol(e) => Some(e),
            DriverError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<dameng_protocol::Error> for DriverError {
    fn from(value: dameng_protocol::Error) -> Self {
        DriverError::Protocol(value)
    }
}

impl From<std::io::Error> for DriverError {
    fn from(value: std::io::Error) -> Self {
        DriverError::Io(value)
    }
}

pub type DriverResult<T> = std::result::Result<T, DriverError>;

/// 将内部错误映射为 sqlx 错误。
pub(crate) fn map_err(err: DriverError) -> Error {
    match err {
        DriverError::Io(e) => Error::Io(e),
        DriverError::Protocol(e) => Error::Protocol(e.to_string()),
        DriverError::ConnectionFailed(s)
        | DriverError::AuthFailed(s)
        | DriverError::Config(s)
        | DriverError::Timeout(s) => Error::Configuration(s.into()),
        DriverError::NotConnected => Error::Protocol("not connected".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_auth_to_configuration() {
        let err = map_err(DriverError::AuthFailed("bad creds".into()));
        match err {
            Error::Configuration(msg) => assert!(msg.to_string().contains("bad creds")),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn map_io_preserves_kind() {
        let io = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
        match map_err(DriverError::Io(io)) {
            Error::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::ConnectionRefused),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn display_covers_variants() {
        let e = DriverError::Timeout("connect".into());
        assert!(e.to_string().contains("timeout"));
        assert!(
            DriverError::NotConnected
                .to_string()
                .contains("not connected")
        );
    }
}
