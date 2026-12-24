use dbspoke::ToolState;
use dbspoke_core::{Store, agent::Session};
use rmcp::ServiceExt;
use serde_json::Value;
use std::{path::PathBuf, sync::Arc};
use zeroize::Zeroizing;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_stack_size(8 * 1024 * 1024)
        .enable_all()
        .build()?
        .block_on(run())
}

fn default_workspace() -> Result<PathBuf, &'static str> {
    #[cfg(debug_assertions)]
    if let Some(directory) = std::env::var_os("DBSPOKE_TEST_WORKSPACE_DIR") {
        return Ok(PathBuf::from(directory).join("workspace.sqlite3"));
    }
    // 与桌面端 app_local_data_dir 和打包标识一致。只打开已初始化的工作区。
    let directory = dirs::data_local_dir().ok_or("无法定位本机应用数据目录")?;
    let config: Value = serde_json::from_str(include_str!("../../tauri.conf.json"))
        .map_err(|_| "无法读取应用配置")?;
    Ok(directory
        .join(config["identifier"].as_str().ok_or("缺少应用标识")?)
        .join("v1/workspace.sqlite3"))
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let (workspace, client) = match (args.next(), args.next(), args.next()) {
        (None, None, None) => (default_workspace()?, None),
        (Some(path), Some(client), None) => (
            PathBuf::from(path),
            Some(client.into_string().map_err(|_| "无效的客户端标识")?),
        ),
        _ => return Err("本机接入无需参数，指定工作区时请同时提供客户端标识".into()),
    };
    if !workspace.is_absolute() || !workspace.is_file() {
        return Err("未找到本机工作区，请先启动 DBSpoke".into());
    }
    let token = Zeroizing::new(std::env::var("DBSPOKE_AGENT_TOKEN").map_err(|_| "缺少配对令牌")?);
    let store = Store::open_for_agent(workspace)
        .map_err(|error| dbspoke_core::workspace_open_error(&error))?;
    let id = match client {
        Some(id) => {
            store.authenticate_agent_key_only(&id, &token)?;
            id
        }
        None => store.agent_client_for_key(&token)?,
    };
    let session = Arc::new(Session::stdio(store, id.clone(), token));
    let service = ToolState::default()
        .server(id, session)?
        .serve(rmcp::transport::stdio())
        .await?;
    service.waiting().await?;
    Ok(())
}
