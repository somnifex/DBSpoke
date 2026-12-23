use std::{path::Path, time::SystemTime};

use serde::{Deserialize, Serialize};

use crate::{Result, agent::invalid};

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
pub(crate) struct Identity {
    volume: u64,
    id: [u8; 16],
    created: Option<SystemTime>,
}

pub(crate) struct CheckedFile {
    #[cfg(windows)]
    _file: std::fs::File,
    #[cfg(unix)]
    change_time: (i64, i64),
    pub(crate) identity: Identity,
}

impl CheckedFile {
    #[cfg(windows)]
    pub(crate) fn open(path: &Path) -> Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};

        // 持有句柄时允许 DuckDB 打开文件，并阻止 Windows 替换文件。
        let file = std::fs::File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .open(path)
            .map_err(|_| unavailable())?;
        let metadata = file.metadata().map_err(|_| unavailable())?;
        if !metadata.is_file() {
            return Err(unavailable());
        }
        let (volume, id) = file_id(&file).map_err(|_| unavailable())?;
        let identity = Identity {
            volume,
            id,
            created: metadata.created().ok(),
        };
        Ok(Self {
            _file: file,
            identity,
        })
    }

    #[cfg(unix)]
    pub(crate) fn open(path: &Path) -> Result<Self> {
        use std::os::unix::fs::MetadataExt;

        // 只用 stat。关闭同一进程额外打开的文件描述符会释放 DuckDB 的 POSIX 记录锁。
        let metadata = std::fs::metadata(path).map_err(|_| unavailable())?;
        if !metadata.is_file() {
            return Err(unavailable());
        }
        Ok(Self {
            identity: Identity {
                volume: metadata.dev(),
                id: u128::from(metadata.ino()).to_le_bytes(),
                created: metadata.created().ok(),
            },
            change_time: (metadata.ctime(), metadata.ctime_nsec()),
        })
    }

    pub(crate) fn verify(&self, path: &Path) -> Result<()> {
        let current = Self::open(path)?;
        if current.identity != self.identity {
            return Err(changed());
        }
        #[cfg(unix)]
        if current.change_time != self.change_time {
            return Err(invalid("DuckDB 文件在读取期间发生变化，请重试"));
        }
        Ok(())
    }

    /// 写入允许文件内容变化，但路径必须仍指向同一个文件。
    pub(crate) fn verify_identity(&self, path: &Path) -> Result<()> {
        if Self::open(path)?.identity != self.identity {
            return Err(invalid("数据库文件已被替换，请重新确认目标"));
        }
        Ok(())
    }
}

pub(crate) fn changed() -> crate::Error {
    invalid("DuckDB 授权的数据库文件已变更或尚未绑定，请在桌面重新配对")
}

fn unavailable() -> crate::Error {
    invalid("无法核对 DuckDB 授权文件，请确认文件可访问")
}

#[cfg(windows)]
fn file_id(file: &std::fs::File) -> std::io::Result<(u64, [u8; 16])> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let mut info = FILE_ID_INFO::default();
    // 文件句柄在调用期间有效，缓冲区与 FileIdInfo 所需结构一致。
    let success = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            std::mem::size_of_val(&info) as u32,
        )
    };
    if success == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}
