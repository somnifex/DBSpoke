//! 基于 TCP 的 Dameng 64 字节帧异步读写。
//!
//! - 发送：`build_message` 组装 frame header + payload
//! - 接收：粘包缓冲，凑齐 header 后再读 `body_len` 字节
//! - 取消安全：未凑齐完整消息时字节保留在 `read_buf`

use bytes::BytesMut;
use dameng_protocol::frame::{FRAME_HEADER_SIZE, Frame};
use dameng_protocol::message::build_message;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tracing::trace;

use crate::error::{DriverError, DriverResult};

enum Inner {
    Tcp(TcpStream),
}

/// 会说 Dameng 帧协议的缓冲流。
pub(crate) struct DmStream {
    inner: Inner,
    read_buf: BytesMut,
}

impl DmStream {
    pub(crate) fn from_tcp(inner: TcpStream) -> Self {
        Self {
            inner: Inner::Tcp(inner),
            read_buf: BytesMut::with_capacity(FRAME_HEADER_SIZE + 4096),
        }
    }

    /// 明文 TCP 连接 `host:port`，并开启 TCP_NODELAY。
    pub(crate) async fn connect(host: &str, port: u16) -> DriverResult<Self> {
        let stream = TcpStream::connect((host, port)).await?;
        stream.set_nodelay(true)?;
        Ok(Self::from_tcp(stream))
    }

    pub(crate) async fn write_all(&mut self, data: &[u8]) -> DriverResult<()> {
        match &mut self.inner {
            Inner::Tcp(s) => s.write_all(data).await?,
        }
        Ok(())
    }

    pub(crate) async fn send_message(
        &mut self,
        msg_type: u8,
        handle: u32,
        payload: &[u8],
    ) -> DriverResult<()> {
        trace!(
            target: "sqlx_dameng::protocol",
            msg_type,
            handle,
            payload_len = payload.len(),
            "send frame"
        );
        let frame = build_message(msg_type, handle, payload);
        self.write_all(&frame).await
    }

    pub(crate) async fn recv_message(&mut self) -> DriverResult<(Frame, Vec<u8>)> {
        let (frame, _, payload) = self.recv_with_header().await?;
        Ok((frame, payload))
    }

    pub(crate) async fn recv_with_header(
        &mut self,
    ) -> DriverResult<(Frame, [u8; FRAME_HEADER_SIZE], Vec<u8>)> {
        loop {
            if self.read_buf.len() >= FRAME_HEADER_SIZE {
                let body_len = {
                    let mut peek = self.read_buf.clone();
                    match Frame::parse(&mut peek) {
                        Ok(frame) => frame.body_len.max(0) as usize,
                        Err(dameng_protocol::Error::Incomplete) => {
                            self.fill_more().await?;
                            continue;
                        }
                        Err(e) => return Err(e.into()),
                    }
                };

                if self.read_buf.len() >= FRAME_HEADER_SIZE + body_len {
                    let header = self.read_buf[..FRAME_HEADER_SIZE].try_into().unwrap();
                    let frame = Frame::parse(&mut self.read_buf)?;
                    let payload = self.read_buf.split_to(body_len).to_vec();
                    trace!(
                        target: "sqlx_dameng::protocol",
                        msg_type = frame.msg_type,
                        handle = frame.handle,
                        response_code = frame.response_code,
                        payload_len = payload.len(),
                        "recv frame"
                    );
                    return Ok((frame, header, payload));
                }
            }

            self.fill_more().await?;
        }
    }

    pub(crate) async fn shutdown(&mut self) -> DriverResult<()> {
        match &mut self.inner {
            Inner::Tcp(s) => s.shutdown().await?,
        }
        Ok(())
    }

    async fn fill_more(&mut self) -> DriverResult<()> {
        let n = match &mut self.inner {
            Inner::Tcp(s) => s.read_buf(&mut self.read_buf).await?,
        };
        if n == 0 {
            return Err(DriverError::ConnectionFailed(
                "connection closed by peer".into(),
            ));
        }
        Ok(())
    }
}
