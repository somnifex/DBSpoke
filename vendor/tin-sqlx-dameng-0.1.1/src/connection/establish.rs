//! STARTUP / LOGIN 握手，以及会话选项下发。
//!
//! 协议顺序：
//! 1. TCP / TLS 建连（可选超时）
//! 2. `STARTUP(200)` → `STARTUP_RESPONSE(228)`（拿到 challenge / encoding）
//! 3. `LOGIN(1)` → `LOGIN_RESPONSE(163)`（XOR challenge 加密凭证）
//! 4. 会话选项：`SET_ISOLATION` / `SET SCHEMA` /（可选）时区

use dameng_protocol::message::isolation::SetIsolationMessage;
use dameng_protocol::message::{
    ACK, LOGIN, LOGIN_RESPONSE, LoginMessage, LoginResponse, STARTUP, STARTUP_RESPONSE,
    StartupMessage, StartupResponse,
};
use dameng_types::encoding::ServerEncoding;
use tracing::{debug, info, warn};

use crate::connection::stream::DmStream;
use crate::error::{DriverError, DriverResult};
use crate::options::DmConnectOptions;

/// 握手完成后的会话元数据（不含密码；不对外导出）。
#[derive(Debug, Clone)]
pub(crate) struct HandshakeInfo {
    pub(crate) session_id: u32,
    pub(crate) server_encoding: ServerEncoding,
}

/// 打开 TCP/TLS 并完成 STARTUP → LOGIN。
///
/// # 安全
/// - 密码仅用于构造 LOGIN payload，不会写入 tracing 字段。
#[tracing::instrument(
    name = "dameng.handshake",
    skip(options),
    fields(
        db.system = "dameng",
        net.peer.host = %options.host,
        net.peer.port = options.port,
        db.user = %options.username,
        db.ssl = options.ssl,
    )
)]
pub(crate) async fn handshake(
    options: &DmConnectOptions,
) -> DriverResult<(DmStream, HandshakeInfo)> {
    debug!(target: "sqlx_dameng::connection", ssl = options.ssl, "connecting");

    let connect_fut = async {
        if options.ssl {
            Err(DriverError::Config(
                "TLS is not implemented in the first pure-Rust release".into(),
            ))
        } else {
            DmStream::connect(&options.host, options.port).await
        }
    };

    let mut stream = if let Some(timeout) = options.connect_timeout {
        match tokio::time::timeout(timeout, connect_fut).await {
            Ok(r) => r?,
            Err(_) => {
                return Err(DriverError::Timeout(format!(
                    "connect timed out after {timeout:?}"
                )));
            }
        }
    } else {
        connect_fut.await?
    };

    // STARTUP
    let startup = StartupMessage::new();
    let payload = startup.encode_payload();
    stream.send_message(STARTUP, 0, &payload).await?;

    let (frame, body) = stream.recv_message().await?;
    if frame.msg_type != STARTUP_RESPONSE && frame.msg_type != ACK {
        return Err(DriverError::ConnectionFailed(format!(
            "expected STARTUP_RESPONSE, got msg_type={}",
            frame.msg_type
        )));
    }
    let startup_resp = StartupResponse::from_bytes(&body, frame.response_code)?;
    if frame.response_code < 0 {
        return Err(DriverError::ConnectionFailed(format!(
            "STARTUP rejected: code={} version={}",
            frame.response_code, startup_resp.server_version
        )));
    }
    debug!(
        target: "sqlx_dameng::connection",
        server_version = %startup_resp.server_version,
        "startup accepted"
    );

    // LOGIN
    let login = LoginMessage::new(&options.username, &options.password, &options.host);
    let login_payload = login.encode_payload(&startup_resp.challenge);
    stream.send_message(LOGIN, 0, &login_payload).await?;

    let (frame, body) = stream.recv_message().await?;
    if frame.msg_type != LOGIN_RESPONSE && frame.msg_type != ACK {
        return Err(DriverError::ConnectionFailed(format!(
            "expected LOGIN_RESPONSE, got msg_type={}",
            frame.msg_type
        )));
    }
    let login_resp = LoginResponse::from_bytes(&body)?;
    if login_resp.username.is_empty() && frame.response_code < 0 {
        return Err(DriverError::AuthFailed(format!(
            "login failed for user {}",
            options.username
        )));
    }

    // DM reports the session character set in the STARTUP_RESPONSE frame
    // header at offset 28. The matching byte in LOGIN_RESPONSE is not the
    // server encoding and caused UTF-8 databases to be treated as GB18030.
    let encoding = ServerEncoding::from_protocol_value(frame.server_encoding);
    if let Some(want) = options.charset.as_deref() {
        let got = match encoding {
            ServerEncoding::Utf8 => "utf8",
            ServerEncoding::Gb18030 => "gb18030",
        };
        let matches =
            want.eq_ignore_ascii_case(got) || (got == "utf8" && want.eq_ignore_ascii_case("utf-8"));
        if !matches {
            warn!(
                target: "sqlx_dameng::connection",
                requested = want,
                negotiated = got,
                "charset option differs from server-negotiated encoding; using server encoding"
            );
        }
    }

    info!(
        target: "sqlx_dameng::connection",
        user = %login_resp.username,
        server = %login_resp.server_name,
        ?encoding,
        session_id = login_resp.session_id,
        "handshake ok"
    );

    Ok((
        stream,
        HandshakeInfo {
            session_id: login_resp.session_id,
            server_encoding: encoding,
        },
    ))
}

/// 握手成功后下发会话级选项（隔离级别 / schema / 时区）。
pub(crate) async fn apply_session_options(
    stream: &mut DmStream,
    handle: u32,
    options: &DmConnectOptions,
) -> DriverResult<()> {
    // SET_ISOLATION（协议消息 52）
    let msg = SetIsolationMessage::new(options.isolation_level);
    let frame = msg.encode_frame(handle);
    stream.write_all(&frame).await?;
    let (frame, payload) = stream.recv_message().await?;
    if frame.response_code < 0 {
        return Err(DriverError::ConnectionFailed(format!(
            "SET_ISOLATION failed: code={} body={}",
            frame.response_code,
            String::from_utf8_lossy(&payload)
        )));
    }
    debug!(
        target: "sqlx_dameng::connection",
        level = ?options.isolation_level,
        "isolation applied"
    );

    if let Some(schema) = options.schema.as_deref() {
        let ident = validate_sql_ident(schema)?;
        // 达梦常用：SET SCHEMA <name>
        session_exec_sql(stream, handle, &format!("SET SCHEMA {ident}")).await?;
        debug!(target: "sqlx_dameng::connection", schema = ident, "schema applied");
    }

    if let Some(tz) = options.timezone {
        // 小时偏移；非法值拒绝，避免注入进 SQL。
        if !(-12..=14).contains(&tz) {
            return Err(DriverError::Config(format!(
                "invalid timezone offset: {tz}"
            )));
        }
        apply_timezone(stream, handle, tz).await?;
    }

    Ok(())
}

/// 按常见达梦 / Oracle 兼容写法依次尝试设置会话时区。
async fn apply_timezone(stream: &mut DmStream, handle: u32, tz_hours: i16) -> DriverResult<()> {
    let sign = if tz_hours >= 0 { '+' } else { '-' };
    let abs = tz_hours.unsigned_abs();
    let offset = format!("{sign}{abs:02}:00");
    let candidates = [
        format!("ALTER SESSION SET TIME_ZONE = '{offset}'"),
        format!("ALTER SESSION SET TIME_ZONE = '{abs}:00'"),
        format!("SET TIME ZONE '{offset}'"),
    ];
    let mut last_err = None;
    for sql in &candidates {
        match session_exec_sql(stream, handle, sql).await {
            Ok(()) => {
                debug!(
                    target: "sqlx_dameng::connection",
                    tz_hours,
                    sql,
                    "timezone applied"
                );
                return Ok(());
            }
            Err(e) => last_err = Some(e),
        }
    }
    warn!(
        target: "sqlx_dameng::connection",
        tz_hours,
        error = %last_err
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
        "timezone option could not be applied with known SQL dialects; connection continues"
    );
    Ok(())
}

async fn session_exec_sql(stream: &mut DmStream, handle: u32, sql: &str) -> DriverResult<()> {
    use dameng_protocol::frame::Frame;
    use dameng_protocol::message::{ACK, ExecMessage, OPTIMIZED_PREPARE_EXEC, READY};

    stream.write_all(&Frame::new(READY, 0, 0).encode()).await?;
    let _ = stream.recv_message().await?;

    let exec = ExecMessage::new(sql, 0);
    stream
        .send_message(OPTIMIZED_PREPARE_EXEC, handle, &exec.encode_payload())
        .await?;
    let (frame, payload) = stream.recv_message().await?;
    if frame.response_code < 0 {
        return Err(DriverError::ConnectionFailed(format!(
            "session SQL failed: sql={sql:?} code={} body={}",
            frame.response_code,
            String::from_utf8_lossy(&payload)
        )));
    }
    // 忽略 ACK / EXEC_RESPONSE 体（DDL/SET 通常无行）
    let _ = (frame.msg_type == ACK, payload);
    Ok(())
}

/// 仅允许安全标识符，防止选项拼进 SQL 时注入。
pub(crate) fn validate_sql_ident(name: &str) -> DriverResult<&str> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$' || c == '#')
    {
        return Err(DriverError::Config(format!(
            "invalid SQL identifier in connection options: {name:?}"
        )));
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_ident_ok() {
        assert_eq!(validate_sql_ident("HR").unwrap(), "HR");
        assert_eq!(validate_sql_ident("my_schema").unwrap(), "my_schema");
    }

    #[test]
    fn validate_ident_rejects_injection() {
        assert!(validate_sql_ident("a; drop table t").is_err());
        assert!(validate_sql_ident("").is_err());
    }
}
