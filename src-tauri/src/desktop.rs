//! MCP-10：原生窗口拥有独立会话。托盘隐藏不销毁窗口，续期不依赖前端计时器。
use crate::{AppState, message, reconnect_profile};
use dbspoke_core::{
    Store,
    agent::desktop::{self, Lease, Session},
};
use serde::Serialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tauri::{AppHandle, Manager, State, WebviewWindow, Window, WindowEvent};
use tokio::time::{Instant, sleep_until, timeout};
use uuid::Uuid;

const CANCELLED: &str = "本次桌面连接已取消";

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Connecting,
    Connected,
    Disconnected,
    Unknown,
    Unverified,
}

struct Entry {
    request: Uuid,
    state: Status,
    lease: Option<Lease>,
    worker: Option<tokio::task::JoinHandle<()>>,
}
impl Drop for Entry {
    fn drop(&mut self) {
        self.lease.take();
        if let Some(task) = self.worker.take() {
            task.abort();
        }
    }
}

struct WindowSessions {
    instance: String,
    connections: HashMap<String, Entry>,
}

#[derive(Default)]
struct Registry {
    windows: HashMap<String, WindowSessions>,
    exiting: bool,
}

#[derive(Clone)]
pub struct Sessions {
    store: Store,
    registry: Arc<Mutex<Registry>>,
}

impl Sessions {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            registry: Default::default(),
        }
    }
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn begin(&self, label: &str, id: &str) -> Result<Uuid, String> {
        let mut registry = self.lock();
        if registry.exiting {
            return Err(CANCELLED.into());
        }
        let window = registry
            .windows
            .entry(label.to_owned())
            .or_insert_with(|| WindowSessions {
                instance: Uuid::new_v4().to_string(),
                connections: HashMap::new(),
            });
        // 先撤销，再开始新握手。旧会话不能因为重连失败而恢复。
        window.connections.remove(id);
        desktop::disconnect(&self.store, &window.instance, Some(id)).map_err(message)?;
        let request = Uuid::new_v4();
        window.connections.insert(
            id.to_owned(),
            Entry {
                request,
                state: Status::Connecting,
                lease: None,
                worker: None,
            },
        );
        Ok(request)
    }

    fn finish(
        &self,
        label: String,
        id: String,
        request: Uuid,
        opened: Result<Option<Session>, String>,
    ) -> Result<Status, String> {
        let mut registry = self.lock();
        let window = registry.windows.get_mut(&label).ok_or(CANCELLED)?;
        let entry = window
            .connections
            .get_mut(&id)
            .filter(|entry| entry.request == request && entry.state == Status::Connecting)
            .ok_or(CANCELLED)?;
        entry.state = Status::Unknown;
        let Some(mut session) = opened? else {
            entry.state = Status::Unverified;
            return Ok(entry.state);
        };
        entry.lease = Some(
            session
                .activate(&self.store, &window.instance)
                .map_err(message)?,
        );
        entry.state = Status::Connected;
        let sessions = self.clone();
        entry.worker = Some(tokio::spawn(async move {
            let period = Duration::from_secs(10);
            let mut next = Instant::now() + period;
            loop {
                sleep_until(next).await;
                next += period;
                if !matches!(
                    timeout(Duration::from_secs(5), session.renew(&sessions.store)).await,
                    Ok(Ok(()))
                ) {
                    sessions.failed(&label, &id, request);
                    break;
                }
            }
        }));
        Ok(Status::Connected)
    }

    fn failed(&self, label: &str, id: &str, request: Uuid) {
        let lease = {
            let mut registry = self.lock();
            let Some(entry) = registry
                .windows
                .get_mut(label)
                .and_then(|window| window.connections.get_mut(id))
                .filter(|entry| entry.request == request)
            else {
                return;
            };
            entry.state = Status::Unknown;
            entry.lease.take()
        };
        if let Some(lease) = lease {
            let _ = lease.failed(&self.store);
        }
    }

    fn disconnect(&self, label: &str, id: &str) -> Result<(), String> {
        let mut registry = self.lock();
        if let Some(window) = registry.windows.get_mut(label) {
            window.connections.remove(id);
            desktop::disconnect(&self.store, &window.instance, Some(id)).map_err(message)?;
        }
        Ok(())
    }

    fn status(&self, label: &str, id: &str, revision: &str) -> Result<Status, String> {
        let registry = self.lock();
        let Some(window) = registry.windows.get(label) else {
            return Ok(Status::Disconnected);
        };
        let Some(entry) = window.connections.get(id) else {
            return Ok(Status::Disconnected);
        };
        if entry.state != Status::Connected {
            return Ok(entry.state);
        }
        let proof =
            desktop::status(&self.store, id, &window.instance, revision).map_err(message)?;
        Ok(if proof.session.is_some() {
            Status::Connected
        } else {
            Status::Unknown
        })
    }

    fn close(&self, label: Option<&str>) {
        let windows = {
            let mut registry = self.lock();
            if let Some(label) = label {
                registry
                    .windows
                    .remove(label)
                    .into_iter()
                    .collect::<Vec<_>>()
            } else {
                registry.exiting = true;
                registry.windows.drain().map(|(_, window)| window).collect()
            }
        };
        // 即使工作区被占用，也必须先撤销所有证明，再尽力清理数据库记录。
        let instances: Vec<_> = windows.into_iter().map(|window| window.instance).collect();
        for instance in instances {
            let _ = desktop::disconnect(&self.store, &instance, None);
        }
    }
}

#[tauri::command]
pub async fn desktop_connect(
    window: WebviewWindow,
    sessions: State<'_, Sessions>,
    state: State<'_, AppState>,
    id: String,
    revision: String,
) -> Result<Status, String> {
    let label = window.label().to_owned();
    let request = sessions.begin(&label, &id)?;
    let opened = async {
        let session = Session::open(&sessions.store, &id, &revision)
            .await
            .map_err(message)?;
        if session.is_none() {
            reconnect_profile(state, id.clone(), revision).await?;
        }
        Ok(session)
    };
    let result = timeout(Duration::from_secs(30), opened)
        .await
        .unwrap_or_else(|_| Err("连接检查超时，请核对网络和服务状态".into()));
    sessions.finish(label, id, request, result)
}

#[tauri::command]
pub async fn desktop_disconnect(
    window: WebviewWindow,
    sessions: State<'_, Sessions>,
    id: String,
) -> Result<(), String> {
    sessions.disconnect(window.label(), &id)
}

#[tauri::command]
pub async fn desktop_status(
    window: WebviewWindow,
    sessions: State<'_, Sessions>,
    id: String,
    revision: String,
) -> Result<Status, String> {
    sessions.status(window.label(), &id, &revision)
}

pub fn window_event(window: &Window, event: &WindowEvent) {
    if matches!(event, WindowEvent::Destroyed)
        && let Some(sessions) = window.try_state::<Sessions>()
    {
        sessions.close(Some(window.label()));
    }
}

pub fn shutdown(app: &AppHandle) {
    if let Some(sessions) = app.try_state::<Sessions>() {
        sessions.close(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_and_exit_cancel_pending_connections_only_in_their_window() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = Sessions::new(Store::open(dir.path().join("workspace.sqlite")).unwrap());
        let first = sessions.begin("first", "db").unwrap();
        let other = sessions.begin("other", "db").unwrap();
        sessions.disconnect("first", "db").unwrap();
        let second = sessions.begin("first", "db").unwrap();
        assert!(
            sessions
                .finish("first".into(), "db".into(), first, Ok(None))
                .is_err()
        );
        sessions.close(Some("first"));
        assert!(
            sessions
                .finish("first".into(), "db".into(), second, Ok(None))
                .is_err()
        );
        assert!(matches!(
            sessions.finish("other".into(), "db".into(), other, Ok(None)),
            Ok(Status::Unverified)
        ));
        sessions.close(None);
        assert!(sessions.begin("other", "db").is_err());
    }
}
