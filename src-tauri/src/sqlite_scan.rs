use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use dbspoke_core::{ObjectColumn, SqliteCatalog, Store};
use tokio::task::AbortHandle;
use uuid::Uuid;

use super::message;

// 主窗口只打开一个授权页。只暂存最近一次检索的空闲连接，单批请求不占用此位置。
#[derive(Default, Clone)]
pub(super) struct Scans(Arc<Mutex<Option<Scan>>>);

struct Scan {
    id: Uuid,
    reader: Option<SqliteCatalog>,
    idle: Option<AbortHandle>,
}

impl Drop for Scan {
    fn drop(&mut self) {
        if let Some(timer) = self.idle.take() {
            timer.abort();
        }
    }
}

const IDLE: Duration = Duration::from_secs(5);

impl Scans {
    pub(super) async fn read(
        &self,
        store: Store,
        id: String,
        revision: String,
        tables: Vec<String>,
        scan_id: Option<Uuid>,
    ) -> Result<Vec<Vec<ObjectColumn>>, String> {
        let reader = if let Some(key) = scan_id {
            let mut slot = self.0.lock().map_err(message)?;
            match slot.as_mut() {
                Some(scan) if scan.id == key => {
                    if let Some(timer) = scan.idle.take() {
                        timer.abort();
                    }
                    Some(scan.reader.take().ok_or("正在读取这批字段")?)
                }
                _ => {
                    *slot = Some(Scan {
                        id: key,
                        reader: None,
                        idle: None,
                    });
                    None
                }
            }
        } else {
            None
        };

        // 文件访问和目录读取都在锁外。重用句柄时仍逐批从工作区核对目标。
        let result = tauri::async_runtime::spawn_blocking(move || {
            let profile = store.get(&id).map_err(message)?;
            profile.check_pairing_revision(&revision).map_err(message)?;
            let mut reader = match reader {
                Some(reader) => reader,
                None => SqliteCatalog::open(&profile).map_err(message)?,
            };
            let fields = reader.describe(&profile, &tables).map_err(message)?;
            store
                .get(&id)
                .map_err(message)?
                .check_pairing_revision(&revision)
                .map_err(message)?;
            Ok((reader, fields))
        })
        .await
        .map_err(message)
        .and_then(|r| r);
        let (reader, fields) = match result {
            Ok(value) => value,
            Err(error) => {
                if let Some(key) = scan_id {
                    self.close(key)?;
                }
                return Err(error);
            }
        };
        if let Some(key) = scan_id {
            let mut slot = self.0.lock().map_err(message)?;
            let scan = slot
                .as_mut()
                .filter(|s| s.id == key)
                .ok_or("已停止检索字段")?;
            scan.reader = Some(reader);
            // 页面正常结束会主动关闭。刷新丢失最后一条消息时，空闲句柄也会释放。
            let weak = Arc::downgrade(&self.0);
            scan.idle = Some(
                tokio::spawn(async move {
                    tokio::time::sleep(IDLE).await;
                    if let Some(scans) = weak.upgrade()
                        && let Ok(mut slot) = scans.lock()
                    {
                        let timer = tokio::task::id();
                        slot.take_if(|s| {
                            s.idle.as_ref().is_some_and(|handle| handle.id() == timer)
                        });
                    }
                })
                .abort_handle(),
            );
        }
        Ok(fields)
    }

    pub(super) fn close(&self, id: Uuid) -> Result<(), String> {
        self.0.lock().map_err(message)?.take_if(|s| s.id == id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dbspoke_core::{FileDriver, ProfileInput};

    #[tokio::test]
    async fn stops_on_failure_and_target_change_and_ignores_late_close() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path().join("workspace.db")).unwrap();
        let save = |id, name: &str| {
            let path = folder.path().join(name);
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch(&format!("CREATE TABLE t({name} INTEGER)"))
                .unwrap();
            store
                .save(
                    id,
                    ProfileInput {
                        name: "本地测试".into(),
                        path: path.to_string_lossy().into_owned(),
                        file_driver: FileDriver::Sqlite,
                        read_only: true,
                    },
                )
                .unwrap()
        };
        let a = save(None, "original");
        let scans = Scans::default();
        let read = |key, rev, table: &str| {
            scans.read(store.clone(), a.id.clone(), rev, vec![table.into()], key)
        };
        let rev = a.pairing_revision().unwrap();
        let first = Uuid::new_v4();
        let second = Uuid::new_v4();
        read(None, rev.clone(), "t").await.unwrap();
        assert!(scans.0.lock().unwrap().is_none());
        read(Some(first), rev.clone(), "t").await.unwrap();
        read(Some(second), rev.clone(), "t").await.unwrap();
        scans.close(first).unwrap();
        assert_eq!(scans.0.lock().unwrap().as_ref().unwrap().id, second);
        assert!(read(Some(second), rev.clone(), "missing").await.is_err());
        assert!(scans.0.lock().unwrap().is_none());
        let fields = read(Some(first), rev.clone(), "t").await.unwrap();
        assert_eq!(fields[0][0].name, "original");
        let b = save(Some(a.id.clone()), "replacement");
        assert!(read(Some(first), rev, "t").await.is_err());
        assert!(scans.0.lock().unwrap().is_none());
        let fields = read(Some(second), b.pairing_revision().unwrap(), "t")
            .await
            .unwrap();
        assert_eq!(fields[0][0].name, "replacement");
        scans.close(second).unwrap();
        assert!(scans.0.lock().unwrap().is_none());
        read(Some(first), b.pairing_revision().unwrap(), "t")
            .await
            .unwrap();
        tokio::time::timeout(IDLE + Duration::from_secs(2), async {
            while scans.0.lock().unwrap().is_some() {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("空闲连接未自动释放");
    }
}
