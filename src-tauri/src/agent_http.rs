//! 仅桌面进程提供本机接口。传输无会话，分页按密钥代次与读取许可复用。
use crate::ToolState;
use dbspoke_core::{Store, agent::Session};
use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::{
    Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use rmcp::transport::streamable_http_server::{
    StreamableHttpServerConfig, StreamableHttpService, session::never::NeverSessionManager,
};
use std::{convert::Infallible, fs::File, net::Ipv4Addr, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tower_service::Service;
use zeroize::Zeroizing;

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub external: bool,
    pub enabled: bool,
    pub running: bool,
    pub port: u16,
    pub endpoint: Option<String>,
    pub error: Option<String>,
    pub checked: bool,
}

pub struct LocalHttp {
    store: Store,
    config: (bool, u16),
    failure: Option<String>,
    task: Option<Listener>,
}

struct Listener {
    owner: Arc<File>,
    stop: tokio::sync::oneshot::Sender<()>,
    handle: JoinHandle<()>,
}

impl Drop for LocalHttp {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            let _ = task.stop.send(());
        }
    }
}

impl LocalHttp {
    pub async fn restore(store: Store) -> dbspoke_core::Result<Self> {
        let config = store.agent_http_config()?;
        let mut service = Self {
            store,
            config,
            failure: None,
            task: None,
        };
        if config.0
            && let Err(error) = service.configure(true, config.1).await
        {
            service.failure = Some(error);
        }
        Ok(service)
    }

    fn running(&self) -> bool {
        self.task
            .as_ref()
            .is_some_and(|task| !task.handle.is_finished())
    }

    pub async fn configure(&mut self, enabled: bool, port: u16) -> Result<Status, String> {
        if port != 0 && port < 1024 {
            return Err("请输入 1024 至 65535 的端口，或留空自动选择。".into());
        }
        let owner = match &self.task {
            Some(task) => task.owner.clone(),
            None => Arc::new(
                self.store
                    .try_http_lock(None)
                    .map_err(|_| "无法锁定本机服务")?
                    .ok_or("其他窗口正在管理本机服务")?,
            ),
        };
        let latest = self
            .store
            .agent_http_config()
            .map_err(|_| "无法读取接口设置")?;
        if self.config != latest {
            return Err("接口设置已更改，请刷新后重试".into());
        }
        if self.config == (enabled, port) && enabled == self.running() && self.failure.is_none() {
            drop(owner);
            return Ok(self.status(false).await);
        }
        // 先占用新端口，只有持久化成功才释放现有服务。首次自动选择后保留地址。
        let listener = if enabled {
            Some(
                TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                    .await
                    .map_err(|e| {
                        match e.kind() {
                            std::io::ErrorKind::AddrInUse => "端口已被占用，请更换端口或自动选择。",
                            _ => "本机接口无法启动，请检查端口权限或更换端口。",
                        }
                        .to_owned()
                    })?,
            )
        } else {
            None
        };
        let port = match &listener {
            Some(listener) => listener
                .local_addr()
                .map_err(|_| "无法读取本机端口")?
                .port(),
            None => port,
        };
        let ready = if enabled {
            Some(
                self.store
                    .try_http_lock(Some(port))
                    .map_err(|_| "无法锁定本机端口")?
                    .ok_or("其他窗口正在使用本机端口")?,
            )
        } else {
            None
        };
        if self.config != (enabled, port) {
            self.store
                .save_agent_http(enabled, port, self.config)
                .map_err(|_| "无法保存接口设置，请重新打开应用核对。")?;
        }
        if let Some(task) = self.task.take() {
            let _ = task.stop.send(());
            task.handle
                .await
                .map_err(|_| "监听任务异常结束，请核对接口状态")?;
        }
        self.config = (enabled, port);
        self.failure = None;
        if let (Some(socket), Some(ready)) = (listener, ready) {
            let (stop, shutdown) = tokio::sync::oneshot::channel();
            let store = self.store.clone();
            let guard = owner.clone();
            let handle = tokio::spawn(async move {
                listen(socket, store, port, shutdown).await;
                drop(ready);
                drop(guard);
            });
            self.task = Some(Listener {
                owner,
                stop,
                handle,
            });
        } else {
            drop(owner);
        }
        Ok(self.status(enabled).await)
    }

    pub async fn status(&mut self, check: bool) -> Status {
        match self.read_status(check).await {
            Ok(status) => status,
            Err(_) => Status {
                external: false,
                enabled: self.config.0,
                running: false,
                port: self.config.1,
                endpoint: None,
                checked: false,
                error: Some("无法读取接口状态".into()),
            },
        }
    }

    async fn read_status(&mut self, check: bool) -> dbspoke_core::Result<Status> {
        if !self.running() {
            self.task = None;
        }
        let external = self.task.is_none() && self.store.try_http_lock(None)?.is_none();
        let (enabled, port) = self.store.agent_http_config()?;
        if external || self.config != (enabled, port) {
            self.failure = None;
        }
        if self.running() && self.config != (enabled, port) {
            return Err(dbspoke_core::Error::Invalid("接口设置已更改".into()));
        }
        self.config = (enabled, port);
        let mut running = self.running();
        let mut error = self.failure.clone();
        // 其他本机服务也可能返回 401，因此探测后还要复核工作区端口锁和配置。
        if external && enabled && port != 0 {
            running = self.store.try_http_lock(Some(port))?.is_none();
        }
        let mut checked = false;
        if running && (check || external) {
            checked = matches!(
                timeout(Duration::from_secs(2), probe(port)).await,
                Ok(Ok(true))
            );
            if external {
                running = checked
                    && self.store.agent_http_config()? == (true, port)
                    && self.store.try_http_lock(Some(port))?.is_none();
                checked = running;
            }
            if !checked {
                error = Some("接口检测失败，请重试".into());
            }
        }
        if enabled && !running && error.is_none() {
            error = Some(
                if external {
                    "其他窗口正在切换接口"
                } else {
                    "本机服务已停止，请重试启动"
                }
                .into(),
            );
        }
        Ok(Status {
            external,
            enabled,
            running,
            port,
            checked,
            endpoint: (running && error.is_none()).then(|| format!("http://127.0.0.1:{port}/mcp")),
            error,
        })
    }
}

async fn probe(port: u16) -> std::io::Result<bool> {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
    stream.write_all(format!("POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await?;
    let mut reply = [0u8; 12];
    stream.read_exact(&mut reply).await?;
    Ok(&reply == b"HTTP/1.1 401")
}

async fn listen(
    socket: TcpListener,
    store: Store,
    port: u16,
    mut shutdown: tokio::sync::oneshot::Receiver<()>,
) {
    let tools = ToolState::default();
    let mut requests = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = &mut shutdown => break,
            Some(_) = requests.join_next(), if !requests.is_empty()=>{},
            client=socket.accept(), if requests.len()<32=>{
                let Ok((stream,_))=client else {break};
                let store=store.clone();let tools=tools.clone();
                requests.spawn(async move {
                    let service=service_fn(move |request| respond(request,store.clone(),tools.clone(),port));
                    let connection=http1::Builder::new().keep_alive(false).serve_connection(TokioIo::new(stream),service);
                    let _=timeout(Duration::from_secs(20),connection).await;
                });
            }
        }
    }
    drop(socket);
    requests.shutdown().await;
}

type Reply = Response<BoxBody<Bytes, Infallible>>;
fn reject(code: StatusCode) -> Reply {
    let mut reply = Response::new(Full::new(Bytes::new()).boxed());
    *reply.status_mut() = code;
    if code == StatusCode::UNAUTHORIZED {
        reply.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    reply
}

async fn respond(
    mut request: Request<Incoming>,
    store: Store,
    tools: ToolState,
    port: u16,
) -> Result<Reply, Infallible> {
    if request.uri().path() != "/mcp" || request.uri().query().is_some() {
        return Ok(reject(StatusCode::NOT_FOUND));
    }
    let host = format!("127.0.0.1:{port}");
    let headers = request.headers();
    if headers.get_all(header::HOST).iter().count() != 1
        || headers[header::HOST] != host
        || headers.contains_key(header::ORIGIN)
    {
        return Ok(reject(StatusCode::FORBIDDEN));
    }
    if headers.get_all(header::AUTHORIZATION).iter().count() != 1 {
        return Ok(reject(StatusCode::UNAUTHORIZED));
    }
    let Some(token) = request
        .headers_mut()
        .remove(header::AUTHORIZATION)
        .and_then(|value| {
            let (kind, key) = value.to_str().ok()?.split_once(' ')?;
            (kind.eq_ignore_ascii_case("bearer") && key.len() == 64)
                .then(|| Zeroizing::new(key.to_string()))
        })
    else {
        return Ok(reject(StatusCode::UNAUTHORIZED));
    };
    let Ok(Ok((id, session))) = tokio::task::spawn_blocking(move || {
        // 只校验密钥，不要求已有对象授权；空范围也允许发现工具和列出连接。
        let id = store.agent_client_for_key(&token)?;
        Ok::<_, dbspoke_core::Error>((id.clone(), Arc::new(Session::new(store, id, token))))
    })
    .await
    else {
        return Ok(reject(StatusCode::UNAUTHORIZED));
    };
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true)
        .with_max_request_body_bytes(1024 * 1024)
        .with_allowed_hosts([host])
        .enforce_origin_validation();
    let mut service = StreamableHttpService::new(
        move || tools.server(id.clone(), session.clone()),
        Arc::new(NeverSessionManager::default()),
        config,
    );
    let mut response = service.call(request).await?;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn http_owner_is_exclusive_and_can_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("ws.sqlite")).unwrap();
        let mut first = LocalHttp::restore(store.clone()).await.unwrap();
        let old = first.configure(true, 0).await.unwrap().port;
        let mut peer = LocalHttp::restore(store.clone()).await.unwrap();
        let status = peer.status(true).await;
        assert!(status.external && status.checked && status.running);
        assert!(peer.configure(true, 0).await.is_err());
        assert!(peer.configure(false, old).await.is_err());
        let new = first.configure(true, 0).await.unwrap().port;
        assert_ne!(new, old);
        assert!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, old))
                .await
                .is_err()
        );
        assert_eq!(peer.status(true).await.port, new);
        drop(first);
        timeout(Duration::from_secs(3), async {
            while peer.status(false).await.external {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(peer.configure(true, new).await.unwrap().running);
        assert!(!peer.configure(false, new).await.unwrap().running);
        assert!(
            TcpStream::connect((Ipv4Addr::LOCALHOST, new))
                .await
                .is_err()
        );
        assert_eq!(store.agent_http_config().unwrap(), (false, new));
    }
}
