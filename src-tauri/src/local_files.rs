use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};

use super::file_picker;
use serde::Serialize;

const MAX_SQL: u64 = 4 * 1024 * 1024;

#[derive(Serialize)]
pub(crate) struct Script {
    name: String,
    text: String,
}

fn script_name(path: &Path) -> Result<String, String> {
    if !path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("sql"))
    {
        return Err("请选择扩展名为 .sql 的文件。".into());
    }
    Ok(path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned())
}

fn validate_text(text: &str) -> Result<(), String> {
    if text.len() as u64 > MAX_SQL {
        return Err("SQL 文件超过 4 MiB，请分段处理。".into());
    }
    if text.contains('\0') {
        return Err("脚本含有空字节，请使用 UTF-8 纯文本文件。".into());
    }
    Ok(())
}

fn read_script(path: &Path) -> Result<Script, String> {
    let name = script_name(path)?;
    if !path.is_file() {
        return Err("请选择可读取的本地 SQL 文件。".into());
    }
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_SQL + 1).read_to_end(&mut bytes))
        .map_err(|_| "无法读取文件，请检查文件权限。")?;
    if bytes.len() as u64 > MAX_SQL {
        return Err("SQL 文件超过 4 MiB，请分段处理。".into());
    }
    let text = String::from_utf8(bytes).map_err(|_| "请将脚本转为 UTF-8 编码后重新打开。")?;
    validate_text(&text)?;
    Ok(Script {
        name,
        text: text
            .strip_prefix('\u{feff}')
            .unwrap_or(&text)
            .replace("\r\n", "\n")
            .replace('\r', "\n"),
    })
}

fn write_script(path: &Path, text: &str) -> Result<String, String> {
    let name = script_name(path)?;
    validate_text(text)?;
    let mut file = tempfile::NamedTempFile::new_in(path.parent().ok_or("无效目录")?)
        .map_err(|_| "无法创建临时文件，请检查目录权限。")?;
    file.write_all(text.as_bytes())
        .and_then(|()| file.as_file().sync_all())
        .map_err(|_| "无法写入脚本，请检查剩余磁盘空间。")?;
    file.persist(path)
        .map_err(|_| "保存失败，请关闭占用该文件的程序或另选位置。")?;
    Ok(name)
}

// 路径始终来自本次系统对话框，前端只能传入待保存的文本。
#[tauri::command]
pub(crate) async fn open_sql_file(app: tauri::AppHandle) -> Result<Option<Script>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(file) = file_picker::choose(&app, "SQL", &["sql"], None)? else {
            return Ok(None);
        };
        read_script(&file).map(Some)
    })
    .await
    .map_err(super::message)?
}

#[tauri::command]
pub(crate) async fn save_sql_file(
    app: tauri::AppHandle,
    text: String,
    name: Option<String>,
) -> Result<Option<String>, String> {
    validate_text(&text)?;
    tauri::async_runtime::spawn_blocking(move || {
        let name = name
            .filter(|s| !s.contains(['/', '\\', ':', '\0']) && script_name(Path::new(s)).is_ok())
            .unwrap_or_else(|| "query.sql".into());
        let Some(file) = file_picker::choose(&app, "SQL", &["sql"], Some(name))? else {
            return Ok(None);
        };
        write_script(&file, &text).map(Some)
    })
    .await
    .map_err(super::message)?
}

#[tauri::command]
pub(crate) async fn create_sample_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = file_picker::choose(
            &app,
            "SQLite",
            &["sqlite", "db"],
            Some("DBSpoke-demo.sqlite".into()),
        )?
        else {
            return Ok(None);
        };
        let name = path.to_str().ok_or("请选择可识别的文件名。")?;
        dbspoke_core::create_sample_file(&path)
            .map_err(|_| "示例创建失败。请选择可写目录和未使用的新文件名。")?;
        Ok(Some(name.to_owned()))
    })
    .await
    .map_err(super::message)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_require_utf8_and_valid_extension_and_preserve_original_on_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("报表.SQL");
        std::fs::write(&path, "\u{feff}SELECT '订单';\r\n").unwrap();
        let script = read_script(&path).unwrap();
        assert_eq!(script.text, "SELECT '订单';\n");
        assert_eq!(write_script(&path, "SELECT 2;").unwrap(), script.name);
        assert!(write_script(&path, "bad\0data").is_err());
        assert!(write_script(&path, &"x".repeat(MAX_SQL as usize + 1)).is_err());
        assert_eq!(read_script(&path).unwrap().text, "SELECT 2;");
        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert!(read_script(&path).is_err());
        assert!(write_script(&dir.path().join("orders.db"), "SELECT 1").is_err());
    }
}
