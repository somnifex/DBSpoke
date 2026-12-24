//! UI-05：同一工作区的所有窗口持有 running，只有隐藏窗口等待 wake。
//! 两个事件都在当前 Windows 会话内，最后一个句柄关闭时由系统回收。
use std::{
    hash::{DefaultHasher, Hash, Hasher},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    ptr::null,
    sync::{Arc, Mutex},
    thread,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, SetLastError, WAIT_OBJECT_0,
    },
    System::Threading::{
        CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent, WaitForMultipleObjects,
    },
};

const FAILED: &str = "无法检查同一工作区的后台窗口。";
type Restore = Arc<dyn Fn() + Send + Sync>;

pub struct Wake {
    _running: OwnedHandle,
    name: String,
    restore: Restore,
    listener: Mutex<Option<Listener>>,
}

pub fn join(
    directory: &Path,
    automatic: bool,
    app: &tauri::AppHandle,
) -> Result<Option<Wake>, String> {
    let app = app.clone();
    register(
        directory,
        automatic,
        Arc::new(move || crate::tray::restore(&app)),
    )
}

fn register(directory: &Path, automatic: bool, restore: Restore) -> Result<Option<Wake>, String> {
    // Store::open 已创建目录。按规范路径区分工作区，名称不暴露目录且不受路径长度影响。
    let mut hash = DefaultHasher::new();
    directory
        .canonicalize()
        .map_err(|_| FAILED)?
        .hash(&mut hash);
    let prefix = format!("Local\\DBSpoke.{:016x}", hash.finish());
    // 创建与检查是一次系统调用，并发登录启动也只有第一个进程继续。
    let (running, exists) = event(Some(&format!("{prefix}.running")))?;
    let name = format!("{prefix}.wake");
    if exists && (automatic || notify(&name)?) {
        return Ok(None);
    }
    Ok(Some(Wake {
        _running: running,
        name,
        restore,
        listener: Mutex::new(None),
    }))
}

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}

fn event(name: Option<&str>) -> Result<(OwnedHandle, bool), String> {
    let name = name.map(wide);
    let ptr = name.as_ref().map_or(null(), |text| text.as_ptr());
    // SAFETY: 名称为 NUL 结尾的 UTF-16 或空指针（匿名停止事件），非空句柄仅接管一次。
    unsafe {
        SetLastError(0);
        let raw = CreateEventW(null(), 0, 0, ptr);
        if raw.is_null() {
            return Err(FAILED.into());
        }
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        Ok((OwnedHandle::from_raw_handle(raw), exists))
    }
}

fn notify(name: &str) -> Result<bool, String> {
    // 只打开，不创建：没有隐藏窗口时不能留下信号影响以后隐藏的窗口。
    let name = wide(name);
    unsafe {
        let raw = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
        if raw.is_null() {
            return if GetLastError() == ERROR_FILE_NOT_FOUND {
                Ok(false)
            } else {
                Err(FAILED.into())
            };
        }
        let wake = OwnedHandle::from_raw_handle(raw);
        // 自动重置事件每次只释放一个等待者。
        if SetEvent(wake.as_raw_handle()) == 0 {
            return Err(FAILED.into());
        }
        Ok(true)
    }
}

impl Wake {
    pub fn set_hidden(&self, hidden: bool) {
        let mut listener = self.listener.lock().unwrap_or_else(|e| e.into_inner());
        if !hidden {
            *listener = None;
        } else if listener.is_none() {
            match Listener::start(&self.name, self.restore.clone()) {
                Ok(worker) => *listener = Some(worker),
                Err(_) => {
                    // 主线程上的恢复会再次调用 set_hidden(false)。
                    drop(listener);
                    (self.restore)();
                }
            }
        }
    }
}

struct Listener {
    stop: Arc<OwnedHandle>,
    worker: Option<thread::JoinHandle<()>>,
}

impl Listener {
    fn start(name: &str, restore: Restore) -> Result<Self, String> {
        let (stop, _) = event(None)?;
        let stop = Arc::new(stop);
        let cancel = stop.clone();
        let (wake, _) = event(Some(name))?;
        let worker = thread::Builder::new()
            .name("workspace-wake".into())
            .spawn(move || {
                let handles = [cancel.as_raw_handle(), wake.as_raw_handle()];
                // 两个句柄在等待期间均由线程持有。恢复只向 Tauri 主线程投递任务。
                loop {
                    let result =
                        unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                    if result == WAIT_OBJECT_0 {
                        break;
                    }
                    restore();
                    if result != WAIT_OBJECT_0 + 1 {
                        break;
                    }
                }
            })
            .map_err(|_| FAILED)?;
        Ok(Self {
            stop,
            worker: Some(worker),
        })
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        // 返回前让等待线程关闭 wake，避免前台窗口继续截获下一次启动。
        unsafe { SetEvent(self.stop.as_raw_handle()) };
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, time::Duration};

    fn launch(path: &Path, automatic: bool) -> Option<Wake> {
        register(path, automatic, Arc::new(|| {})).unwrap()
    }

    #[test]
    fn automatic_is_unique_until_the_last_window_leaves_its_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let first = launch(path, true).unwrap();
        let second = launch(path, false).unwrap();
        drop(first);
        assert!(launch(&path.join("."), true).is_none());
        let other = tempfile::tempdir().unwrap();
        assert!(launch(other.path(), true).is_some());
        drop(second);
        assert!(launch(path, true).is_some());
    }

    #[test]
    fn concurrent_automatic_launches_choose_one_owner() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let start = std::sync::Barrier::new(2);
        let launch_once = || {
            start.wait();
            launch(path, true)
        };
        thread::scope(|scope| {
            let other = scope.spawn(launch_once);
            let here = launch_once();
            assert_ne!(here.is_some(), other.join().unwrap().is_some());
        });
    }

    #[test]
    fn manual_launch_restores_one_hidden_window_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let (tx, rx) = mpsc::channel();
        let windows = [0usize, 1].map(|id| {
            let tx = tx.clone();
            register(path, false, Arc::new(move || tx.send(id).unwrap()))
                .unwrap()
                .unwrap()
        });
        for window in &windows {
            window.set_hidden(true);
        }
        assert!(launch(path, true).is_none());
        let other = tempfile::tempdir().unwrap();
        assert!(launch(other.path(), false).is_some());
        for _ in 0..2 {
            assert!(launch(path, false).is_none());
            let id = rx.recv_timeout(Duration::from_secs(5)).unwrap();
            windows[id].set_hidden(false);
        }
        assert!(launch(path, false).is_some());
        assert!(rx.try_recv().is_err());
    }
}
