use std::path::PathBuf;

// 仅从 spawn_blocking 调用。保存文件名由命令提供，路径始终由用户选择。
pub(crate) fn choose(
    app: &tauri::AppHandle,
    filter: &'static str,
    extensions: &'static [&'static str],
    save_as: Option<String>,
) -> Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    {
        use tauri::Manager;
        app.state::<Picker>().run(move || {
            let dialog = rfd::FileDialog::new()
                .add_filter(filter, extensions)
                .set_can_create_directories(true);
            match save_as {
                Some(name) => dialog.set_file_name(name).save_file(),
                None => dialog.pick_file(),
            }
        })
    }
    #[cfg(not(windows))]
    {
        use tauri_plugin_dialog::DialogExt;
        let dialog = app.dialog().file().add_filter(filter, extensions);
        let selected = match save_as {
            Some(name) => dialog.set_file_name(name).blocking_save_file(),
            None => dialog.blocking_pick_file(),
        };
        selected
            .map(|file| file.into_path().map_err(super::message))
            .transpose()
    }
}

#[cfg(windows)]
pub(crate) use sta::Picker;

#[cfg(windows)]
mod sta {
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        sync::{Arc, Mutex, mpsc},
        thread,
    };
    use windows_sys::Win32::System::{
        Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COWAIT_DISPATCH_CALLS,
            COWAIT_DISPATCH_WINDOW_MESSAGES, CoInitializeEx, CoUninitialize,
            CoWaitForMultipleHandles,
        },
        Threading::{CreateEventW, INFINITE, SetEvent},
    };

    type Job = Box<dyn FnOnce() + Send>;
    const FAILED: &str = "无法启动文件选择器，请重试。";

    #[derive(Default)]
    pub(crate) struct Picker(Mutex<Option<Worker>>);

    impl Picker {
        pub(super) fn run<T: Send + 'static>(
            &self,
            task: impl FnOnce() -> T + Send + 'static,
        ) -> Result<T, String> {
            // 每次仅打开一个系统窗口，避免多个请求混用同一个唤醒事件。
            let mut slot = self.0.lock().map_err(|_| FAILED)?;
            if slot.is_none() {
                *slot = Some(Worker::start()?);
            }
            let worker = slot.as_ref().ok_or(FAILED)?;
            let (reply, result) = mpsc::channel();
            let job = Box::new(move || {
                let _ = reply.send(task());
            });
            if worker.sender.send(job).is_ok()
                && worker.wake()
                && let Ok(value) = result.recv()
            {
                return Ok(value);
            }
            *slot = None;
            Err(FAILED.into())
        }
    }

    struct Worker {
        sender: mpsc::Sender<Job>,
        event: Arc<OwnedHandle>,
    }

    impl Worker {
        fn start() -> Result<Self, String> {
            // 匿名自动重置事件。两端共享所有权，最后一端退出时关闭。
            let raw = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
            if raw.is_null() {
                return Err(FAILED.into());
            }
            // SAFETY: CreateEventW 已返回非空句柄，只在此处接管一次，两个线程共享同一个 OwnedHandle。
            let event = Arc::new(unsafe { OwnedHandle::from_raw_handle(raw) });
            let wake = event.clone();
            let (sender, jobs) = mpsc::channel::<Job>();
            thread::Builder::new()
                .name("file-picker".into())
                .spawn(move || {
                    let flags = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
                    if unsafe { CoInitializeEx(std::ptr::null(), flags) } < 0 {
                        return;
                    }
                    // rfd 在每次选择时嵌套初始化 COM，保持外层 STA 可避免逐次销毁。
                    let _sta = Apartment;
                    let handle = wake.as_raw_handle();
                    let mut index = 0;
                    // 等待期间由 COM 分派窗口消息。句柄在工作线程退出前始终有效。
                    while unsafe {
                        CoWaitForMultipleHandles(
                            (COWAIT_DISPATCH_CALLS | COWAIT_DISPATCH_WINDOW_MESSAGES) as u32,
                            INFINITE,
                            1,
                            &handle,
                            &mut index,
                        )
                    } == 0
                    {
                        let Ok(job) = jobs.try_recv() else { break };
                        job();
                    }
                })
                .map_err(|_| FAILED)?;
            Ok(Self { sender, event })
        }

        fn wake(&self) -> bool {
            unsafe { SetEvent(self.event.as_raw_handle()) != 0 }
        }
    }

    impl Drop for Worker {
        fn drop(&mut self) {
            self.wake();
        }
    }

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: 仅在 CoInitializeEx 成功后创建 Apartment，并在同一工作线程退出时释放。
            unsafe { CoUninitialize() };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn concurrent_requests_keep_their_results_on_one_worker() {
            let picker = Picker::default();
            let worker = picker.run(|| thread::current().id()).unwrap();
            assert_ne!(worker, thread::current().id());
            thread::scope(|scope| {
                for i in 0..16 {
                    let picker = &picker;
                    scope.spawn(move || {
                        let result = picker.run(move || (thread::current().id(), i)).unwrap();
                        assert_eq!(result, (worker, i));
                    });
                }
            });
            assert_eq!(picker.run(|| None::<String>), Ok(None));
            assert_eq!(picker.run(|| thread::current().id()), Ok(worker));
        }

        #[test]
        fn terminated_worker_returns_error_and_next_request_recovers() {
            let picker = Picker::default();
            let first = picker.run(|| thread::current().id()).unwrap();
            assert!(picker.run::<()>(|| panic!("模拟选择器异常退出")).is_err());
            assert_ne!(picker.run(|| thread::current().id()).unwrap(), first);
        }
    }
}
