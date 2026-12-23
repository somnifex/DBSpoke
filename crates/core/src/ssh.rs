use std::{net::Ipv4Addr, path::PathBuf, sync::Arc, time::Duration};

use russh::{
    client,
    keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key},
};
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Notify,
    task::JoinHandle,
};

use crate::{Error, Result};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", tag = "method")]
pub enum SshAuth {
    Password,
    KeyFile { path: PathBuf },
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SshTarget {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub host_fingerprint: String,
    pub auth: SshAuth,
}

impl SshTarget {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.host.trim().is_empty() || self.port == 0 || self.user.trim().is_empty() {
            return Err(invalid("请输入 SSH 主机、端口和用户名"));
        }
        let fingerprint = self.host_fingerprint.strip_prefix("SHA256:");
        if !fingerprint.is_some_and(|value| {
            value.len() == 43
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
        }) {
            return Err(invalid("请输入由 SSH 管理员提供的 SHA256 主机指纹"));
        }
        if let SshAuth::KeyFile { path } = &self.auth
            && !path.is_file()
        {
            return Err(invalid("找不到 SSH 私钥文件"));
        }
        Ok(())
    }

    pub(crate) async fn forward(
        &self,
        secret: &str,
        host: &str,
        port: u16,
        allow_cancel: bool,
    ) -> Result<Forward> {
        self.validate()?;
        tokio::time::timeout(
            Duration::from_secs(10),
            self.open(secret, host, port, allow_cancel),
        )
        .await
        .map_err(|_| invalid("SSH 连接或打开转发通道超时"))?
    }

    async fn open(
        &self,
        secret: &str,
        host: &str,
        port: u16,
        allow_cancel: bool,
    ) -> Result<Forward> {
        let config = Arc::new(client::Config {
            nodelay: true,
            keepalive_interval: Some(Duration::from_secs(20)),
            keepalive_max: 3,
            ..Default::default()
        });
        let mut session = client::connect(
            config,
            (self.host.as_str(), self.port),
            HostKey(self.host_fingerprint.clone()),
        )
        .await
        .map_err(|error| match error {
            russh::Error::UnknownKey => invalid("SSH 主机指纹不匹配"),
            _ => invalid("无法建立 SSH 连接，请核对主机和端口"),
        })?;
        let auth = match &self.auth {
            SshAuth::Password => session.authenticate_password(&self.user, secret).await,
            SshAuth::KeyFile { path } => {
                let path = path.clone();
                let secret = zeroize::Zeroizing::new(secret.to_owned());
                let key = tokio::task::spawn_blocking(move || {
                    load_secret_key(path, (!secret.is_empty()).then_some(secret.as_str()))
                })
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .ok_or_else(|| invalid("无法读取 SSH 私钥，请核对文件与口令"))?;
                let hash = session
                    .best_supported_rsa_hash()
                    .await
                    .map_err(|_| invalid("无法协商 SSH 私钥签名方式"))?
                    .flatten();
                session
                    .authenticate_publickey(
                        &self.user,
                        PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                    )
                    .await
            }
        }
        .map_err(|_| invalid("SSH 认证失败，请核对认证方式和凭据"))?;
        if !auth.success() {
            return Err(invalid("SSH 认证失败，请核对认证方式和凭据"));
        }

        let channel = session
            .channel_open_direct_tcpip(host, port.into(), "127.0.0.1", 0)
            .await
            .map_err(|_| invalid("SSH 服务器拒绝数据库转发或无法连接数据库目标"))?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(|_| invalid("无法绑定 SSH 本机转发端口"))?;
        let local = listener.local_addr()?.port();
        let cancellation = allow_cancel.then(|| Arc::new(Notify::new()));
        let signal = cancellation.clone();
        let host = host.to_owned();
        let task = tokio::spawn(async move {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let mut stream = channel.into_stream();
            let primary = tokio::io::copy_bidirectional(&mut socket, &mut stream);
            if let Some(signal) = signal {
                // gaussdb-go 取消时会再次拨入原端口。复用已核验的 SSH 会话，
                // 每次取消只转发一个固定长度的 CancelRequest。
                tokio::select! {
                    _ = primary => {},
                    _ = forward_cancellations(&listener, &session, &host, port, &signal) => {},
                }
            } else {
                drop(listener);
                let _ = primary.await;
            }
            // 保证 SSH 会话驻留至转发结束。
            drop(session);
        });
        Ok(Forward {
            port: local,
            task,
            cancellation,
        })
    }
}

async fn forward_cancellations(
    listener: &TcpListener,
    session: &client::Handle<HostKey>,
    host: &str,
    port: u16,
    signal: &Notify,
) {
    const CANCEL_REQUEST: u32 = 80877102;
    loop {
        signal.notified().await;
        let request = async {
            let (mut client, _) = listener.accept().await.ok()?;
            let mut packet = zeroize::Zeroizing::new([0u8; 16]);
            client.read_exact(&mut *packet).await.ok()?;
            if packet[..4] != 16u32.to_be_bytes() || packet[4..8] != CANCEL_REQUEST.to_be_bytes() {
                return None;
            }
            let channel = session
                .channel_open_direct_tcpip(host, port.into(), "127.0.0.1", 0)
                .await
                .ok()?;
            let mut control = channel.into_stream();
            control.write_all(&*packet).await.ok()?;
            // 服务端关闭控制通道时才释放本机连接。最终结果仍由主连接确认。
            control.read_u8().await.ok()
        };
        let _ = tokio::time::timeout(Duration::from_secs(3), request).await;
    }
}

struct HostKey(String);

impl client::Handler for HostKey {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        Ok(
            matches!(key, PublicKeyOrCertificate::PublicKey { key, .. } if key.fingerprint(HashAlg::Sha256).to_string() == self.0),
        )
    }
}

pub(crate) struct Forward {
    pub(crate) port: u16,
    task: JoinHandle<()>,
    cancellation: Option<Arc<Notify>>,
}

impl Forward {
    pub(crate) fn expect_cancel(&self) {
        if let Some(signal) = &self.cancellation {
            signal.notify_one();
        }
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
