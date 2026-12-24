//! SET-02：只管理当前用户的 Run 值，Windows 的 StartupApproved 始终只读。
use std::io;
use winreg::{
    HKCU, RegValue,
    enums::{KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY},
    types::ToRegValue,
};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "DBSpoke";
const CONFLICT: &str = "同名启动项不属于当前安装，未修改。请先核对 Windows 启动项。";
const DISABLED: &str =
    "Windows 已禁用 DBSpoke。可在系统设置的“应用 → 启动”中启用，或恢复默认值移除启动项。";
const UNKNOWN: &str = "无法确认 Windows 是否允许自启动，请在系统设置中核对。";

#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartupStatus {
    pub enabled: bool,
    pub registered: bool,
    pub notice: Option<&'static str>,
}

#[tauri::command]
pub fn startup_status() -> Result<StartupStatus, String> {
    startup(None)
}

#[tauri::command]
pub fn set_startup(enabled: bool) -> Result<StartupStatus, String> {
    startup(Some(enabled))
}

fn startup_command(path: &str) -> String {
    format!(r#""{path}" --autostart"#)
}

fn startup(change: Option<bool>) -> Result<StartupStatus, String> {
    let exe = std::env::current_exe().map_err(|_| "无法定位当前应用程序。")?;
    let command = startup_command(exe.to_str().ok_or("应用程序路径无法用于自启动。")?);
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("DBSPOKE_TEST_WORKSPACE_DIR") {
        let dir = std::path::PathBuf::from(dir);
        if !dir.is_absolute() {
            return Err("DBSPOKE_TEST_WORKSPACE_DIR 须为绝对路径".into());
        }
        return Backend::Isolated(dir).apply(&command, change);
    }
    Backend::Registry.apply(&command, change)
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

// Explorer 未公开此二进制格式。缺少记录表示未限制；未知格式不能当作已开启。
fn approval_notice(value: Option<RegValue<'_>>) -> Option<&'static str> {
    let value = value?;
    if value.vtype != REG_BINARY || value.bytes.len() != 12 {
        return Some(UNKNOWN);
    }
    match value.bytes[..4] {
        [0 | 2 | 6, 0, 0, 0] => None,
        [3 | 7, 0, 0, 0] => Some(DISABLED),
        _ => Some(UNKNOWN),
    }
}

#[derive(PartialEq)]
enum Entry {
    Missing,
    Owned,
    Other,
}

fn classify(value: Option<RegValue<'_>>, command: &str) -> Entry {
    match value {
        None => Entry::Missing,
        Some(value) if value == command.to_reg_value() => Entry::Owned,
        Some(_) => Entry::Other,
    }
}

enum Backend {
    Registry,
    #[cfg(any(debug_assertions, test))]
    Isolated(std::path::PathBuf),
}

impl Backend {
    fn entry(&self, command: &str) -> io::Result<Entry> {
        match self {
            Self::Registry => {
                let value = optional(
                    HKCU.open_subkey_with_flags(RUN, KEY_QUERY_VALUE)
                        .and_then(|key| key.get_raw_value(NAME)),
                )?;
                Ok(classify(value, command))
            }
            #[cfg(any(debug_assertions, test))]
            Self::Isolated(dir) => Ok(match optional(std::fs::read(dir.join("startup.run")))? {
                None => Entry::Missing,
                Some(bytes) if bytes == command.as_bytes() => Entry::Owned,
                Some(_) => Entry::Other,
            }),
        }
    }

    fn notice(&self) -> io::Result<Option<&'static str>> {
        match self {
            Self::Registry => Ok(approval_notice(optional(
                HKCU.open_subkey_with_flags(APPROVED, KEY_QUERY_VALUE)
                    .and_then(|key| key.get_raw_value(NAME)),
            )?)),
            #[cfg(any(debug_assertions, test))]
            Self::Isolated(dir) => Ok(dir
                .join("startup.disabled")
                .try_exists()?
                .then_some(DISABLED)),
        }
    }

    fn change(&self, command: &str, enabled: bool) -> io::Result<()> {
        match self {
            Self::Registry => {
                let flags = KEY_QUERY_VALUE | KEY_SET_VALUE;
                let key = if enabled {
                    HKCU.create_subkey_with_flags(RUN, flags)?.0
                } else {
                    HKCU.open_subkey_with_flags(RUN, flags)?
                };
                // 获取写句柄期间可能有其他进程更改该值，再核对一次归属。
                match (
                    classify(optional(key.get_raw_value(NAME))?, command),
                    enabled,
                ) {
                    (Entry::Missing, true) => key.set_value(NAME, &command),
                    (Entry::Owned, false) => key.delete_value(NAME),
                    (Entry::Other, _) => Err(io::Error::other(CONFLICT)),
                    _ => Ok(()),
                }
            }
            #[cfg(any(debug_assertions, test))]
            Self::Isolated(dir) => {
                use std::io::Write;
                let path = dir.join("startup.run");
                if enabled {
                    let mut file = tempfile::NamedTempFile::new_in(dir)?;
                    file.write_all(command.as_bytes())?;
                    file.persist_noclobber(path)?;
                } else {
                    std::fs::remove_file(path)?;
                }
                Ok(())
            }
        }
    }

    fn apply(&self, command: &str, change: Option<bool>) -> Result<StartupStatus, String> {
        let read = || {
            self.entry(command)
                .map_err(|_| "无法读取当前用户的启动项，请检查权限后重试。")
        };
        let mut entry = read()?;
        if let Some(enabled) = change {
            if entry == Entry::Other {
                return Err(CONFLICT.into());
            }
            if enabled != (entry == Entry::Owned) {
                // Windows Run 命令行上限为 260 个字符，含引号和参数。
                if enabled && command.encode_utf16().count() > 260 {
                    return Err("应用程序路径过长，无法设置 Windows 自启动。".into());
                }
                self.change(command, enabled)
                    .map_err(|_| "无法修改启动项，请检查权限并刷新状态后重试。")?;
                entry = read()?;
                if entry == Entry::Other || enabled != (entry == Entry::Owned) {
                    return Err("启动项已被其他程序更改，请刷新状态后重试。".into());
                }
            }
        }
        let registered = entry == Entry::Owned;
        let notice = match entry {
            Entry::Missing => None,
            Entry::Other => Some(CONFLICT),
            Entry::Owned => self.notice().unwrap_or(Some(UNKNOWN)),
        };
        Ok(StartupStatus {
            enabled: registered && notice.is_none(),
            registered,
            notice,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use winreg::enums::REG_EXPAND_SZ;

    const COMMAND: &str = r#""C:\测试 目录\dbspoke.exe" --autostart"#;

    #[test]
    fn isolated_registration_survives_reopening_and_preserves_windows_disable() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::Isolated(dir.path().to_owned());
        let run = dir.path().join("startup.run");
        let disabled = dir.path().join("startup.disabled");
        assert_eq!(startup_command(r"C:\测试 目录\dbspoke.exe"), COMMAND);
        let initial = backend.apply(COMMAND, None).unwrap();
        assert!(!initial.registered && !initial.enabled && initial.notice.is_none());
        assert!(!run.exists());
        assert!(backend.apply(COMMAND, Some(true)).unwrap().enabled);
        assert_eq!(fs::read_to_string(&run).unwrap(), COMMAND);
        let reopened = Backend::Isolated(dir.path().to_owned());
        assert!(reopened.apply(COMMAND, None).unwrap().enabled);

        fs::write(&disabled, []).unwrap();
        for change in [None, Some(true)] {
            let status = reopened.apply(COMMAND, change).unwrap();
            assert!(status.registered && !status.enabled);
            assert_eq!(status.notice, Some(DISABLED));
        }
        let reset = reopened.apply(COMMAND, Some(false)).unwrap();
        assert!(!reset.registered && !reset.enabled);
        assert!(!run.exists() && disabled.exists());
        assert!(!reopened.apply(COMMAND, Some(true)).unwrap().enabled);
        fs::remove_file(disabled).unwrap();
        assert!(reopened.apply(COMMAND, None).unwrap().enabled);
    }

    #[test]
    fn foreign_installation_and_modified_arguments_are_not_overwritten_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::Isolated(dir.path().to_owned());
        let run = dir.path().join("startup.run");
        for other in [
            r#""D:\dbspoke.exe" --autostart"#,
            &format!("{COMMAND} --other"),
        ] {
            fs::write(&run, other).unwrap();
            let status = backend.apply(COMMAND, None).unwrap();
            assert!(!status.registered && !status.enabled && status.notice == Some(CONFLICT));
            for enabled in [true, false] {
                assert_eq!(backend.apply(COMMAND, Some(enabled)).unwrap_err(), CONFLICT);
                assert_eq!(fs::read_to_string(&run).unwrap(), other);
            }
        }
        let mut value = COMMAND.to_reg_value();
        assert!(classify(Some(COMMAND.to_reg_value()), COMMAND) == Entry::Owned);
        value.vtype = REG_EXPAND_SZ;
        assert!(classify(Some(value), COMMAND) == Entry::Other);
    }

    #[test]
    fn read_failures_and_long_commands_do_not_create_or_replace_entries() {
        let dir = tempfile::tempdir().unwrap();
        let backend = Backend::Isolated(dir.path().to_owned());
        let run = dir.path().join("startup.run");
        assert!(backend.apply(&"字".repeat(261), Some(true)).is_err());
        assert!(!run.exists());
        fs::create_dir(&run).unwrap();
        assert!(backend.apply(COMMAND, None).is_err());
        assert!(backend.apply(COMMAND, Some(true)).is_err());
        fs::remove_dir(&run).unwrap();
        assert!(backend.apply(COMMAND, Some(true)).unwrap().enabled);
    }

    #[test]
    fn failed_write_is_not_reported_as_registered_and_can_be_retried() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("missing");
        let backend = Backend::Isolated(workspace.clone());
        assert!(backend.apply(COMMAND, Some(true)).is_err());
        assert!(!backend.apply(COMMAND, None).unwrap().registered);
        fs::create_dir(workspace).unwrap();
        assert!(backend.apply(COMMAND, Some(true)).unwrap().enabled);
    }

    #[test]
    fn unknown_approval_is_never_reported_as_enabled() {
        let notice = |code| {
            let mut bytes = vec![0; 12];
            bytes[0] = code;
            approval_notice(Some(RegValue {
                vtype: REG_BINARY,
                bytes: bytes.into(),
            }))
        };
        assert_eq!(approval_notice(None), None);
        for code in [0, 2, 6] {
            assert_eq!(notice(code), None);
        }
        for code in [3, 7] {
            assert_eq!(notice(code), Some(DISABLED));
        }
        assert_eq!(notice(99), Some(UNKNOWN));
        assert_eq!(approval_notice(Some(COMMAND.to_reg_value())), Some(UNKNOWN));
    }
}
