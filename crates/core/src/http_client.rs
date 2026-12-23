use std::{io::Read, path::Path, time::Duration};

use reqwest::{Certificate, Client, Response, redirect::Policy};

use crate::{Error, Result};

pub(crate) fn direct_client(ca_file: Option<&Path>, timeout: Duration) -> Result<Client> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        // reqwest 未内置 TLS 提供程序。沿用项目启用的 ring，rustls 0.23.48 已将其默认提供程序标为弃用。
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(timeout)
        .redirect(Policy::none())
        .no_proxy()
        .retry(reqwest::retry::never());
    if let Some(path) = ca_file {
        const MAX_CA_BYTES: u64 = 1024 * 1024;
        let mut pem = Vec::new();
        std::fs::File::open(path)
            .and_then(|file| file.take(MAX_CA_BYTES + 1).read_to_end(&mut pem))
            .map_err(|_| Error::Invalid("无法读取 HTTP CA 证书文件".into()))?;
        if pem.len() as u64 > MAX_CA_BYTES {
            return Err(Error::Invalid("CA 证书文件超过 1 MiB".into()));
        }
        let roots = Certificate::from_pem_bundle(&pem)
            .map_err(|_| Error::Invalid("请输入 PEM 格式的 CA 证书".into()))?;
        if roots.is_empty() {
            return Err(Error::Invalid("CA 证书文件未包含证书".into()));
        }
        builder = builder.tls_certs_only(roots);
    }
    builder
        .build()
        .map_err(|_| Error::Invalid("无法初始化 HTTP 客户端".into()))
}

pub(crate) async fn bounded_body(mut response: Response, limit: usize) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Error::ConnectionLost)? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(Error::Invalid("HTTP 响应超过大小上限".into()));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
