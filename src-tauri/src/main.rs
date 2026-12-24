#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod desktop;
mod file_picker;
use dbspoke_core::agent::decision::{Rule, Snapshot};
mod local_files;
mod sqlite_scan;
#[cfg(windows)]
mod startup;
#[cfg(windows)]
mod tray;
#[cfg(windows)]
mod wake;
use dbspoke::agent_http::{LocalHttp, Status as HttpStatus};

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use dbspoke_core::agent::policy::{
    ClientAction, ClientInfo, ConnectionRule, DesktopKey, GroupSelection, Impact, MemberChange,
    PairOptions, Policy, PolicySnapshot, ScopePolicySnapshot, ScopePolicyUpdate,
};
use dbspoke_core::agent::{
    AgentAuditEntry, AuditFilter, GrantStatus, ObjectGrant,
    write::{PendingWrite, WriteDecision},
};
use dbspoke_core::meilisearch::{self, SearchClient};
use dbspoke_core::preferences::{Preferences, PreferencesSnapshot};
use dbspoke_core::{
    ADAPTERS, Adapter, Cell, Change, FileDriver, GridCommit, GridWriteMode, HistoryEntry,
    HistoryPage, NetworkInput, NetworkSession, ObjectColumn, ObjectIndex, Profile, ProfileInput,
    ProfileSave, QueryOutput, QueryStatus, ResultSet, SchemaObject, SearchInput, SqlCatalog,
    SqliteSession, Store, TableData,
};
use dbspoke_core::{RedisInput, redis_store};
use tauri::{Manager, State, ipc::Channel};
use tauri_plugin_dialog::DialogExt;

type ReadCancels = HashMap<String, Option<tokio::sync::oneshot::Sender<()>>>;

struct AppState {
    store: Store,
    http: tokio::sync::Mutex<LocalHttp>,
    running: Arc<Mutex<HashMap<String, Arc<AtomicBool>>>>,
    reads: Mutex<ReadCancels>,
    sqlite_scan: sqlite_scan::Scans,
    query_tabs: tokio::sync::Mutex<HashMap<String, QueryTab>>,
    saving_profiles: Mutex<HashSet<String>>,
    redis_delete: Arc<Mutex<Option<RedisDeleteDraft>>>,
}

#[tauri::command]
async fn agent_http_status(state: State<'_, AppState>, check: bool) -> Result<HttpStatus, String> {
    Ok(state.http.lock().await.status(check).await)
}

#[tauri::command]
async fn configure_agent_http(
    state: State<'_, AppState>,
    enabled: bool,
    port: u16,
) -> Result<HttpStatus, String> {
    state.http.lock().await.configure(enabled, port).await
}

// 仅保留目标标记，网络握手、凭据库和文件访问期间不持有会话表锁。
struct SavingProfile<'a>(&'a Mutex<HashSet<String>>, &'a str);

impl<'a> SavingProfile<'a> {
    fn reserve(state: &'a AppState, id: &'a str) -> Result<Self, String> {
        if !state
            .saving_profiles
            .lock()
            .map_err(message)?
            .insert(id.into())
        {
            return Err("此连接正在保存，请稍后再试".into());
        }
        Ok(Self(&state.saving_profiles, id))
    }
}

impl Drop for SavingProfile<'_> {
    fn drop(&mut self) {
        if let Ok(mut saving) = self.0.lock() {
            saving.remove(self.1);
        }
    }
}

struct QueryTab {
    connection: String,
    revision: String,
    schema: Option<String>,
    // 执行或关闭期间，会话由对应任务独占。
    session: Option<QuerySession>,
}

enum QuerySession {
    Sqlite(SqliteSession),
    Duckdb(dbspoke_core::duck::Session),
    Network(Box<NetworkSession>),
}

fn check_query_tabs(tabs: &HashMap<String, QueryTab>, connection: &str) -> Result<(), String> {
    if tabs.values().any(|tab| tab.connection == connection) {
        return Err("请先结束该连接上正在执行的查询或提交、回滚事务".into());
    }
    Ok(())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentProfile {
    id: String,
    name: String,
    group_id: Option<String>,
    adapter: Adapter,
    revision: String,
}

#[tauri::command]
fn list_agent_profiles(state: State<AppState>) -> Result<Vec<AgentProfile>, String> {
    state
        .store
        .list()
        .map_err(message)?
        .into_iter()
        .map(|profile| {
            let mut adapter = profile.adapter();
            if profile.meilisearch.as_ref().is_some_and(|target| {
                target.engine == meilisearch::SearchEngine::Pulsar && target.database.is_empty()
            }) {
                adapter.agent_structure = false;
            }
            Ok(AgentProfile {
                revision: profile.revision().ok_or("缺少连接版本")?.to_owned(),
                id: profile.id,
                name: profile.name,
                group_id: profile.group_id,
                adapter,
            })
        })
        .collect()
}

#[tauri::command]
fn list_agent_grants(state: State<AppState>) -> Result<Vec<GrantStatus>, String> {
    state.store.agent_grant_status().map_err(message)
}

#[tauri::command]
fn list_agent_groups(state: State<AppState>) -> Result<Vec<dbspoke_core::AgentGroup>, String> {
    state.store.agent_groups().map_err(message)
}

#[tauri::command]
fn create_agent_group(
    state: State<AppState>,
    name: String,
) -> Result<dbspoke_core::AgentGroup, String> {
    state.store.create_agent_group(&name).map_err(message)
}

#[tauri::command]
fn rename_agent_group(
    state: State<AppState>,
    id: String,
    name: String,
    revision: i64,
) -> Result<(), String> {
    state
        .store
        .rename_agent_group(&id, &name, revision)
        .map_err(message)
}

#[tauri::command]
fn delete_agent_group(state: State<AppState>, id: String, revision: i64) -> Result<(), String> {
    state
        .store
        .delete_agent_group(&id, revision)
        .map_err(message)
}

#[tauri::command]
async fn agent_rules(state: State<'_, AppState>) -> Result<Snapshot, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.agent_rules().map_err(message))
        .await
        .map_err(|_| "无法读取动态授权".to_string())?
}
#[tauri::command]
async fn change_agent_rule(
    state: State<'_, AppState>,
    rule: Rule,
    revision: i64,
    apply: bool,
) -> Result<Snapshot, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store
            .change_agent_rule(rule, revision, apply)
            .map_err(message)
    })
    .await
    .map_err(|_| "无法更新动态授权".to_string())?
}
#[tauri::command]
fn agent_policy(state: State<AppState>) -> Result<PolicySnapshot, String> {
    state.store.agent_policy().map_err(message)
}

#[tauri::command]
fn change_agent_policy(
    state: State<AppState>,
    settings: Policy,
    revision: i64,
    apply: bool,
) -> Result<Vec<Impact>, String> {
    state
        .store
        .change_agent_policy(&settings, revision, apply)
        .map_err(message)
}

#[tauri::command]
fn change_connection_rule(
    state: State<AppState>,
    connection: String,
    target: String,
    rule: ConnectionRule,
    apply: bool,
) -> Result<Vec<Impact>, String> {
    state
        .store
        .change_connection_rule(&connection, &target, &rule, apply)
        .map_err(message)
}

#[tauri::command]
fn agent_scope_policy(
    state: State<AppState>,
    client: String,
    scope_type: String,
    scope_id: String,
) -> Result<ScopePolicySnapshot, String> {
    state
        .store
        .agent_scope_policy(&client, &scope_type, &scope_id)
        .map_err(message)
}

#[tauri::command]
fn change_agent_scope_policy(
    state: State<AppState>,
    client: String,
    scope_type: String,
    scope_id: String,
    update: ScopePolicyUpdate,
) -> Result<i64, String> {
    state
        .store
        .change_agent_scope_policy(&client, &scope_type, &scope_id, &update)
        .map_err(message)
}

#[tauri::command]
fn change_group_members(
    state: State<AppState>,
    selection: GroupSelection,
    apply: bool,
) -> Result<Vec<MemberChange>, String> {
    state
        .store
        .change_group_members(&selection, apply)
        .map_err(message)
}

#[tauri::command]
fn list_agent_clients(state: State<AppState>) -> Result<Vec<ClientInfo>, String> {
    state.store.agent_clients().map_err(message)
}

async fn key_operation<T: Send + 'static>(
    state: State<'_, AppState>,
    operation: impl FnOnce(Store) -> dbspoke_core::Result<T> + Send + 'static,
) -> Result<T, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || operation(store))
        .await
        .map_err(|_| "无法确认密钥操作结果，请刷新后核对".to_owned())?
        .map_err(|error| match error {
            dbspoke_core::Error::Invalid(reason) => reason,
            _ => "无法完成密钥操作，请检查工作区后刷新".to_owned(),
        })
}

#[tauri::command]
async fn issue_agent_key(
    state: State<'_, AppState>,
    name: String,
    note: Option<String>,
    expires_at: Option<i64>,
    intent: String,
) -> Result<DesktopKey, String> {
    key_operation(state, move |store| {
        store.desktop_keys().issue(
            &name,
            note.as_deref().unwrap_or_default(),
            expires_at,
            &intent,
        )
    })
    .await
}

#[tauri::command]
async fn manage_agent_client(
    state: State<'_, AppState>,
    id: String,
    generation: i64,
    action: ClientAction,
    expires_at: Option<i64>,
) -> Result<(), String> {
    key_operation(state, move |store| {
        store
            .desktop_keys()
            .manage(&id, generation, action, expires_at)
    })
    .await
}

#[tauri::command]
async fn update_agent_key(
    state: State<'_, AppState>,
    id: String,
    generation: i64,
    name: String,
    note: String,
    expires_at: Option<i64>,
) -> Result<(), String> {
    key_operation(state, move |store| {
        store.update_agent_key(&id, generation, &name, &note, expires_at)
    })
    .await
}

#[tauri::command]
async fn reveal_agent_key(
    state: State<'_, AppState>,
    id: String,
    generation: i64,
) -> Result<String, String> {
    key_operation(state, move |store| {
        store.desktop_keys().reveal(&id, generation)
    })
    .await
    .map(|token| token.to_string())
}

#[tauri::command]
async fn check_agent_key(
    state: State<'_, AppState>,
    id: String,
    generation: i64,
) -> Result<(), String> {
    key_operation(state, move |store| {
        store.desktop_keys().check(&id, generation)
    })
    .await
}

#[tauri::command]
async fn pair_agent(
    state: State<'_, AppState>,
    name: String,
    connection: String,
    objects: Vec<ObjectGrant>,
    by_name: Option<bool>,
    revision: String,
    options: PairOptions,
) -> Result<(), String> {
    if options.client.is_none() || options.generation.is_none() {
        return Err("请选择已有密钥并重新确认授权".into());
    }
    state
        .store
        .create_pairing(
            name,
            connection,
            objects,
            by_name.unwrap_or(false),
            Some(&revision),
            options,
        )
        .await
        .map(|_| ())
        .map_err(message)
}

#[tauri::command]
fn revoke_agent(state: State<AppState>, id: String, revision: i64) -> Result<(), String> {
    state
        .store
        .revoke_agent_at_revision(&id, revision)
        .map_err(message)
}

#[tauri::command]
async fn pending_agent_writes(state: State<'_, AppState>) -> Result<Vec<PendingWrite>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.pending_agent_writes().map_err(message))
        .await
        .map_err(message)?
}

#[tauri::command]
async fn sqlite_agent_write_columns(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    table: String,
) -> Result<Vec<dbspoke_core::WriteColumnInfo>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let profile = store.get(&id).map_err(message)?;
        profile.check_pairing_revision(&revision).map_err(message)?;
        let columns = dbspoke_core::sqlite_write_columns(&profile, &table).map_err(message)?;
        store
            .get(&id)
            .map_err(message)?
            .check_pairing_revision(&revision)
            .map_err(message)?;
        Ok(columns)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn decide_agent_write(
    state: State<'_, AppState>,
    request_id: String,
    target: String,
    generation: i64,
    policy_revision: i64,
    decision: WriteDecision,
) -> Result<(), String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store
            .decide_agent_write(&request_id, &target, generation, policy_revision, decision)
            .map_err(message)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn list_agent_audit(
    state: State<'_, AppState>,
    before: Option<i64>,
    filter: Option<AuditFilter>,
) -> Result<HistoryPage<AgentAuditEntry>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store
            .filtered_agent_audit(before, filter.unwrap_or_default())
            .map_err(message)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn clear_agent_audit(state: State<'_, AppState>) -> Result<(), String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.clear_agent_audit().map_err(message))
        .await
        .map_err(message)?
}

#[tauri::command]
fn agent_endpoint() -> Result<String, String> {
    let desktop = std::env::current_exe().map_err(message)?;
    let binary = desktop.with_file_name(format!("dbspoke-mcp{}", std::env::consts::EXE_SUFFIX));
    if !binary.is_file() {
        return Err(
            "找不到 DBSpoke MCP 程序，请使用包含 MCP 组件的安装包或构建两个二进制程序".into(),
        );
    }
    binary
        .into_os_string()
        .into_string()
        .map_err(|_| "MCP 程序路径无法显示".to_owned())
}

#[tauri::command]
async fn export_agent_skill(app: tauri::AppHandle) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        use std::io::Write;

        let Some(path) = file_picker::choose(&app, "Markdown", &["md"], Some("SKILL.md".into()))?
        else {
            return Ok(false);
        };
        let parent = path.parent().ok_or("导出目录无效")?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(message)?;
        file.write_all(include_bytes!("../../skills/dbspoke-read/SKILL.md"))
            .map_err(message)?;
        file.persist(path).map_err(message)?;
        Ok(true)
    })
    .await
    .map_err(message)?
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[tauri::command]
fn list_adapters() -> &'static [Adapter] {
    ADAPTERS
}

#[tauri::command]
fn import_custom_uri(
    uri: String,
    file_driver: Option<dbspoke_core::FileDriver>,
) -> Result<dbspoke_core::ImportedCustom, String> {
    dbspoke_core::parse_custom(&zeroize::Zeroizing::new(uri), file_driver).map_err(message)
}

#[tauri::command]
fn import_network_uri(
    uri: String,
    driver: Option<dbspoke_core::Driver>,
) -> Result<dbspoke_core::ImportedConnection, String> {
    dbspoke_core::parse_network_dsn(&zeroize::Zeroizing::new(uri), driver).map_err(message)
}

#[tauri::command]
fn import_search_uri(
    uri: String,
    engine: meilisearch::SearchEngine,
) -> Result<meilisearch::ImportedSearch, String> {
    meilisearch::import_uri(&zeroize::Zeroizing::new(uri), engine).map_err(message)
}

#[tauri::command]
fn list_profiles(state: State<AppState>) -> Result<Vec<Profile>, String> {
    state.store.list().map_err(message)
}

#[tauri::command]
async fn reconnect_profile(
    state: State<'_, AppState>,
    id: String,
    revision: String,
) -> Result<(), String> {
    let check_revision = |profile: &Profile| {
        if profile.revision() != Some(&revision) {
            return Err("连接配置已更改，请重新连接".to_owned());
        }
        Ok(())
    };
    let profile = state.store.get(&id).map_err(message)?;
    check_revision(&profile)?;
    if let Some(target) = &profile.network {
        target
            .test(&profile.network_credentials().map_err(message)?)
            .await
            .map_err(message)?;
    } else if profile.meilisearch.is_some() {
        SearchClient::from_profile(&profile, true)
            .map_err(message)?
            .test()
            .await
            .map_err(message)?;
    } else if profile.redis.is_some() {
        redis_store::Client::from_profile(&profile)
            .await
            .map_err(message)?
            .test()
            .await
            .map_err(message)?;
    } else {
        test_profile(
            state.clone(),
            ProfileInput {
                name: profile.name,
                path: profile.path,
                read_only: profile.read_only,
                file_driver: profile.file_driver,
            },
        )
        .await?;
    }
    check_revision(&state.store.get(&id).map_err(message)?)
}

#[tauri::command]
async fn test_profile(state: State<'_, AppState>, input: ProfileInput) -> Result<(), String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.test(&input).map_err(message))
        .await
        .map_err(message)?
}

#[tauri::command]
async fn create_duckdb_file(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) =
            file_picker::choose(&app, "DuckDB", &["duckdb"], Some("database.duckdb".into()))?
        else {
            return Ok(None);
        };
        let parent = path.parent().ok_or("数据库目录无效")?;
        let staged = tempfile::tempdir_in(parent).map_err(message)?;
        let database = staged.path().join("database.duckdb");
        dbspoke_core::duck::initialize_file(&database).map_err(message)?;
        tempfile::TempPath::try_from_path(database)
            .map_err(message)?
            .persist_noclobber(&path)
            .map_err(message)?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn save_profile(
    state: State<'_, AppState>,
    save: ProfileSave,
    input: ProfileInput,
) -> Result<Profile, String> {
    let id = save.id.clone();
    let _saving = SavingProfile::reserve(&state, &id)?;
    if save.editing() {
        check_query_tabs(&*state.query_tabs.lock().await, &id)?;
    }
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.save_with(save, input).map_err(message))
        .await
        .map_err(message)?
}

#[tauri::command]
async fn delete_profile(state: State<'_, AppState>, id: String) -> Result<(), String> {
    let _saving = SavingProfile::reserve(&state, &id)?;
    check_query_tabs(&*state.query_tabs.lock().await, &id)?;
    state.store.delete(&id).map_err(message)
}

#[tauri::command]
async fn duplicate_profile(state: State<'_, AppState>, id: String) -> Result<Profile, String> {
    state.store.duplicate(&id).await.map_err(message)
}

#[tauri::command]
async fn export_profile(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    id: String,
) -> Result<bool, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = file_picker::choose(
            &app,
            "JSON",
            &["json"],
            Some("dbspoke-connection.json".into()),
        )?
        else {
            return Ok(false);
        };
        let parent = path.parent().ok_or("导出目录无效")?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(message)?;
        store
            .write_profile_export(&id, &mut file)
            .map_err(message)?;
        file.persist(path).map_err(message)?;
        Ok(true)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn test_network_profile(
    state: State<'_, AppState>,
    id: Option<String>,
    input: NetworkInput,
) -> Result<(), String> {
    state
        .store
        .test_network(id.as_deref(), input)
        .await
        .map_err(message)
}

#[tauri::command]
async fn save_network_profile(
    state: State<'_, AppState>,
    save: ProfileSave,
    input: NetworkInput,
) -> Result<Profile, String> {
    let id = save.id.clone();
    let _saving = SavingProfile::reserve(&state, &id)?;
    if save.editing() {
        check_query_tabs(&*state.query_tabs.lock().await, &id)?;
    }
    state
        .store
        .save_network_with(save, input)
        .await
        .map_err(message)
}

#[tauri::command]
async fn test_search_profile(
    state: State<'_, AppState>,
    id: Option<String>,
    input: SearchInput,
) -> Result<(), String> {
    state
        .store
        .test_search(id.as_deref(), input)
        .await
        .map_err(message)
}

#[tauri::command]
async fn save_search_profile(
    state: State<'_, AppState>,
    save: ProfileSave,
    input: SearchInput,
) -> Result<Profile, String> {
    let id = save.id.clone();
    let _saving = SavingProfile::reserve(&state, &id)?;
    state
        .store
        .save_search_with(save, input)
        .await
        .map_err(message)
}

fn scoped_search_profile(store: &Store, id: &str, revision: &str) -> Result<Profile, String> {
    let profile = store.get(id).map_err(message)?;
    if profile.search_revision.as_deref() != Some(revision) {
        return Err("连接配置已更改，请核对原服务中的操作结果".into());
    }
    Ok(profile)
}

fn scoped_search_client(store: &Store, id: &str, revision: &str) -> Result<SearchClient, String> {
    SearchClient::from_profile(&scoped_search_profile(store, id, revision)?, false).map_err(message)
}

#[tauri::command]
async fn search_indexes(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    offset: u32,
) -> Result<meilisearch::Page<meilisearch::Index>, String> {
    scoped_search_client(&state.store, &id, &revision)?
        .indexes(offset, 50)
        .await
        .map_err(message)
}

#[tauri::command]
async fn search_fields(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    index: String,
) -> Result<Vec<ObjectColumn>, String> {
    scoped_search_client(&state.store, &id, &revision)?
        .index_structure(&index)
        .await
        .map(|(_, fields)| fields)
        .map_err(message)
}

#[tauri::command]
async fn search_documents(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    index: String,
    offset: u32,
    query_id: String,
    registered: Channel<()>,
) -> Result<ReadRun<meilisearch::Page<String>>, String> {
    let profile = scoped_search_profile(&state.store, &id, &revision)?;
    let started = Instant::now();
    let result = run_read(&state, query_id, registered, async {
        let page = SearchClient::from_profile(&profile, false)?
            .documents(&index, offset, 50)
            .await?;
        Ok(meilisearch::Page {
            results: page
                .results
                .iter()
                .map(serde_json::Value::to_string)
                .collect(),
            offset: page.offset,
            limit: page.limit,
            total: page.total,
        })
    })
    .await?;
    Ok(finish_read(
        &state.store,
        profile,
        None,
        false,
        started,
        result,
        |page| page.results.len(),
    )
    .await)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchResults {
    hits: Vec<String>,
    offset: u32,
    limit: u32,
    estimated_total_hits: u64,
}

#[tauri::command]
async fn search_document(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    index: String,
    document_id: String,
    query_id: String,
    registered: Channel<()>,
) -> Result<ReadRun<String>, String> {
    let profile = scoped_search_profile(&state.store, &id, &revision)?;
    let is_meili = profile.adapter().id == dbspoke_core::AdapterId::Meilisearch;
    let document_id = if is_meili {
        document_id.trim()
    } else {
        document_id.as_str()
    };
    if is_meili
        && (document_id.is_empty()
            || !document_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')))
    {
        return Err("请输入有效的文档主键，仅支持字母、数字、连字符和下划线".into());
    }
    let started = Instant::now();
    let result = run_read(&state, query_id, registered, async {
        SearchClient::from_profile(&profile, false)?
            .document(&index, document_id)
            .await
            .map(|document| document.to_string())
    })
    .await?;
    Ok(finish_read(
        &state.store,
        profile,
        Some(index),
        true,
        started,
        result,
        |_| 1,
    )
    .await)
}

#[tauri::command]
async fn refresh_job_logs(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    job_id: String,
    query_id: String,
    registered: Channel<()>,
) -> Result<Option<SearchResults>, String> {
    let client = scoped_search_client(&state.store, &id, &revision)?;
    if client.engine() != meilisearch::SearchEngine::Xxljob || job_id.trim().is_empty() {
        return Err("请选择要复查日志的 XXL-JOB 任务".into());
    }
    let query = meilisearch::Search {
        text: job_id,
        fields: None,
        filter: None,
        offset: 0,
        limit: 50,
    };
    run_read(&state, query_id, registered, async {
        client
            .search("执行日志", query)
            .await
            .map(SearchResults::from)
    })
    .await?
    .transpose()
    .map_err(message)
}

impl From<meilisearch::SearchPage> for SearchResults {
    fn from(page: meilisearch::SearchPage) -> Self {
        Self {
            hits: page.hits.iter().map(serde_json::Value::to_string).collect(),
            offset: page.offset,
            limit: page.limit,
            estimated_total_hits: page.estimated_total_hits,
        }
    }
}

#[tauri::command]
async fn search_records(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    index: String,
    query: meilisearch::Search,
    query_id: String,
    registered: Channel<()>,
) -> Result<ReadRun<SearchResults>, String> {
    let profile = scoped_search_profile(&state.store, &id, &revision)?;
    let started = Instant::now();
    let result = run_read(&state, query_id, registered, async {
        let page = SearchClient::from_profile(&profile, false)?
            .search(&index, query)
            .await?;
        Ok(SearchResults::from(page))
    })
    .await?;
    Ok(finish_read(
        &state.store,
        profile,
        Some(index),
        true,
        started,
        result,
        |page| page.hits.len(),
    )
    .await)
}

async fn run_read<T>(
    state: &AppState,
    id: String,
    registered: Channel<()>,
    read: impl Future<Output = dbspoke_core::Result<T>>,
) -> Result<Option<dbspoke_core::Result<T>>, String> {
    let (cancel, cancelled) = tokio::sync::oneshot::channel();
    {
        use std::collections::hash_map::Entry;
        let mut reads = state.reads.lock().map_err(message)?;
        match reads.entry(id.clone()) {
            Entry::Occupied(_) => return Err("查询已在执行".into()),
            Entry::Vacant(slot) => slot.insert(Some(cancel)),
        };
    }
    let _ = registered.send(());
    let result = tokio::select! {
        biased;
        _ = cancelled => None,
        result = read => Some(result),
    };
    state.reads.lock().map_err(message)?.remove(&id);
    Ok(result)
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind", deny_unknown_fields)]
enum SearchChange {
    JobAction {
        action: dbspoke_core::JobAction,
        original: String,
    },
    Upsert {
        document: String,
        original: Option<String>,
        #[serde(rename = "primaryKey")]
        primary_key: Option<String>,
    },
    Delete {
        document: String,
    },
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase", tag = "status")]
enum SearchWriteOutcome {
    Accepted {
        uid: String,
    },
    Applied {
        receipt: Option<dbspoke_core::PublishReceipt>,
    },
    Unknown,
}

#[tauri::command]
async fn search_write(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    index: String,
    change: SearchChange,
    collection_revision: Option<String>,
) -> Result<SearchWriteOutcome, String> {
    let parse = |document: &str| {
        serde_json::from_str::<serde_json::Value>(document).map_err(|error| {
            format!(
                "JSON 格式错误，第 {} 行第 {} 列",
                error.line(),
                error.column()
            )
        })
    };
    let client = scoped_search_client(&state.store, &id, &revision)?;
    let sync_outcome = |result| match result {
        Ok(()) => Ok(SearchWriteOutcome::Applied { receipt: None }),
        Err(dbspoke_core::Error::SearchWriteUnknown) => Ok(SearchWriteOutcome::Unknown),
        Err(error) => Err(message(error)),
    };
    let (original, mut replacement, primary_key) = match change {
        SearchChange::JobAction { action, original } => {
            return sync_outcome(client.job_action(&index, &parse(&original)?, action).await);
        }
        SearchChange::Upsert {
            document,
            original,
            primary_key,
        } => (
            original.as_deref().map(parse).transpose()?,
            Some(parse(&document)?),
            primary_key,
        ),
        SearchChange::Delete { document } => (Some(parse(&document)?), None, None),
    };
    if client.engine() == meilisearch::SearchEngine::Mongodb && original.is_none() {
        let revision = collection_revision
            .filter(|value| !value.is_empty())
            .ok_or("请刷新 MongoDB 集合后重开草稿")?;
        let document = replacement
            .as_mut()
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("请填写 MongoDB 文档对象")?;
        document.insert("collectionRevision".into(), revision.into());
    }
    if client.engine() == meilisearch::SearchEngine::Rocketmq {
        return match client
            .message_publish(&index, original.as_ref(), replacement)
            .await
        {
            Ok(receipt) => Ok(SearchWriteOutcome::Applied { receipt }),
            Err(dbspoke_core::Error::SearchWriteUnknown) => Ok(SearchWriteOutcome::Unknown),
            Err(error) => Err(message(error)),
        };
    }
    if client.engine() != meilisearch::SearchEngine::Meilisearch {
        return sync_outcome(
            client
                .edit_sync_document(&index, original.as_ref(), replacement)
                .await,
        );
    }
    match client
        .edit_document(
            &index,
            original.as_ref(),
            replacement,
            primary_key.as_deref(),
        )
        .await
    {
        Ok(write) => Ok(SearchWriteOutcome::Accepted {
            uid: write.task_uid.to_string(),
        }),
        Err(dbspoke_core::Error::SearchWriteUnknown) => Ok(SearchWriteOutcome::Unknown),
        Err(error) => Err(message(error)),
    }
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchTask {
    status: meilisearch::TaskStatus,
    error: Option<meilisearch::TaskError>,
    affected: Option<u64>,
}

#[tauri::command]
async fn search_task(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    index: String,
    uid: String,
) -> Result<SearchTask, String> {
    let uid = uid.parse().map_err(|_| "写入任务编号无效")?;
    let task = scoped_search_client(&state.store, &id, &revision)?
        .task(&index, uid)
        .await
        .map_err(message)?;
    Ok(SearchTask {
        status: task.status,
        error: task.error,
        affected: task
            .details
            .and_then(|details| details.indexed_documents.or(details.deleted_documents)),
    })
}

#[tauri::command]
async fn test_redis_profile(
    state: State<'_, AppState>,
    id: Option<String>,
    input: RedisInput,
) -> Result<(), String> {
    state
        .store
        .test_redis(id.as_deref(), input)
        .await
        .map_err(message)
}

#[tauri::command]
async fn save_redis_profile(
    state: State<'_, AppState>,
    save: ProfileSave,
    input: RedisInput,
) -> Result<Profile, String> {
    let id = save.id.clone();
    let _saving = SavingProfile::reserve(&state, &id)?;
    state
        .store
        .save_redis_with(save, input)
        .await
        .map_err(message)
}

async fn redis_client(
    store: &Store,
    id: &str,
    revision: &str,
) -> Result<redis_store::Client, String> {
    let profile = scoped_redis_profile(store, id, revision)?;
    redis_store::Client::from_profile(&profile)
        .await
        .map_err(message)
}

fn scoped_redis_profile(store: &Store, id: &str, revision: &str) -> Result<Profile, String> {
    let profile = store.get(id).map_err(message)?;
    if profile.redis_revision.as_deref() != Some(revision) {
        return Err("Redis 连接配置已更改，请重新读取目标键".into());
    }
    Ok(profile)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ReadRun<T> {
    result: Result<T, String>,
    history: HistoryStatus,
    elapsed_ms: i64,
    cancelled: bool,
}

async fn finish_read<T>(
    store: &Store,
    profile: Profile,
    target_detail: Option<String>,
    record_history: bool,
    started: Instant,
    result: Option<dbspoke_core::Result<T>>,
    row_count: impl FnOnce(&T) -> usize,
) -> ReadRun<T> {
    let elapsed_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let history = if record_history {
        let (status, rows) = match &result {
            Some(Ok(batch)) => (QueryStatus::Completed, row_count(batch) as i64),
            Some(Err(_)) => (QueryStatus::Failed, 0),
            None => (QueryStatus::Cancelled, 0),
        };
        save_query_history(
            store.clone(),
            profile,
            target_detail,
            status,
            elapsed_ms,
            rows,
        )
        .await
    } else {
        HistoryStatus::Disabled
    };
    let cancelled = result.is_none();
    ReadRun {
        result: result.map_or_else(
            || Err("已取消读取".into()),
            |result| result.map_err(message),
        ),
        history,
        elapsed_ms,
        cancelled,
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RedisReadOptions {
    cursor: String,
    record_history: bool,
}

#[tauri::command]
async fn redis_keys(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    pattern: Option<redis_store::Bytes>,
    options: RedisReadOptions,
    query_id: String,
    registered: Channel<()>,
) -> Result<ReadRun<redis_store::KeyPage>, String> {
    let profile = scoped_redis_profile(&state.store, &id, &revision)?;
    let started = Instant::now();
    let result = run_read(&state, query_id, registered, async {
        redis_store::Client::from_profile(&profile)
            .await?
            .keys(&options.cursor, pattern)
            .await
    })
    .await?;
    Ok(finish_read(
        &state.store,
        profile,
        None,
        options.record_history,
        started,
        result,
        |page| page.keys.len(),
    )
    .await)
}

#[tauri::command]
async fn redis_read(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    key: redis_store::Bytes,
    options: RedisReadOptions,
    query_id: String,
    registered: Channel<()>,
) -> Result<ReadRun<redis_store::KeyValue>, String> {
    let profile = scoped_redis_profile(&state.store, &id, &revision)?;
    let started = Instant::now();
    let result = run_read(&state, query_id, registered, async {
        redis_store::Client::from_profile(&profile)
            .await?
            .read(key, &options.cursor)
            .await
    })
    .await?;
    Ok(finish_read(
        &state.store,
        profile,
        None,
        options.record_history,
        started,
        result,
        |batch| batch.rows.len(),
    )
    .await)
}

const REDIS_DELETE_WINDOW: Duration = Duration::from_secs(120);

struct RedisDeleteDraft {
    token: uuid::Uuid,
    connection: String,
    revision: String,
    key: redis_store::Bytes,
    expires_at: Instant,
    pending: Option<redis_store::PendingKeyDelete>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct RedisDeletePreview {
    token: uuid::Uuid,
    key_type: String,
}

#[tauri::command]
async fn prepare_redis_delete(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    key: redis_store::Bytes,
    key_type: Option<String>,
    original: Option<redis_store::Bytes>,
) -> Result<RedisDeletePreview, String> {
    let token = uuid::Uuid::new_v4();
    *state.redis_delete.lock().map_err(message)? = Some(RedisDeleteDraft {
        token,
        connection: id.clone(),
        revision: revision.clone(),
        key: key.clone(),
        expires_at: Instant::now() + REDIS_DELETE_WINDOW,
        pending: None,
    });
    let prepared = async {
        redis_client(&state.store, &id, &revision)
            .await?
            .prepare_delete(key, key_type.as_deref(), original)
            .await
            .map_err(message)
    }
    .await;
    let key_type = {
        let mut slot = state.redis_delete.lock().map_err(message)?;
        let draft = slot
            .as_mut()
            .filter(|draft| draft.token == token)
            .ok_or("Redis 删除确认已失效，请重新打开")?;
        match prepared {
            Ok((pending, key_type)) => {
                draft.expires_at = Instant::now() + REDIS_DELETE_WINDOW;
                draft.pending = Some(pending);
                key_type
            }
            Err(error) => {
                slot.take();
                return Err(error);
            }
        }
    };
    let draft = Arc::clone(&state.redis_delete);
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(REDIS_DELETE_WINDOW).await;
        if let Ok(mut draft) = draft.lock()
            && draft.as_ref().is_some_and(|value| value.token == token)
        {
            draft.take();
        }
    });
    Ok(RedisDeletePreview { token, key_type })
}

#[tauri::command]
fn cancel_redis_delete(state: State<'_, AppState>, token: uuid::Uuid) -> Result<(), String> {
    let mut draft = state.redis_delete.lock().map_err(message)?;
    if draft.as_ref().is_some_and(|value| value.token == token) {
        draft.take();
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum RedisChange {
    Create {
        key: redis_store::Bytes,
        value: redis_store::Bytes,
        ttl_ms: Option<String>,
    },
    Update {
        key: redis_store::Bytes,
        original: redis_store::Bytes,
        value: redis_store::Bytes,
    },
    Delete {
        key: redis_store::Bytes,
        token: uuid::Uuid,
    },
    HashField {
        key: redis_store::Bytes,
        field: redis_store::Bytes,
        original: Option<redis_store::Bytes>,
        value: Option<redis_store::Bytes>,
        new_key: bool,
    },
    SetMember {
        key: redis_store::Bytes,
        member: redis_store::Bytes,
        remove: bool,
        new_key: bool,
    },
    ListAppend {
        key: redis_store::Bytes,
        value: redis_store::Bytes,
        new_key: bool,
    },
    ListItem {
        key: redis_store::Bytes,
        index: String,
        original: redis_store::Bytes,
        value: Option<redis_store::Bytes>,
    },
    Expiry {
        key: redis_store::Bytes,
        key_type: String,
        original: String,
        ttl_ms: Option<String>,
    },
    SortedMember {
        key: redis_store::Bytes,
        member: redis_store::Bytes,
        original: Option<String>,
        score: Option<String>,
        new_key: bool,
    },
    StreamAppend {
        key: redis_store::Bytes,
        fields: Vec<(redis_store::Bytes, redis_store::Bytes)>,
        new_key: bool,
    },
    StreamDelete {
        key: redis_store::Bytes,
        original: Vec<redis_store::Bytes>,
    },
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum RedisWriteOutcome {
    Applied,
    Unknown,
}

#[tauri::command]
async fn redis_write(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    change: RedisChange,
) -> Result<RedisWriteOutcome, String> {
    if let RedisChange::Delete { key, token } = change {
        let draft = {
            let mut slot = state.redis_delete.lock().map_err(message)?;
            slot.take_if(|draft| {
                draft.token == token
                    && draft.connection == id
                    && draft.revision == revision
                    && draft.key == key
            })
            .ok_or("Redis 删除确认已失效，请关闭窗口并重新读取目标键")?
        };
        if Instant::now() >= draft.expires_at {
            return Err("Redis 删除确认已超时，请关闭窗口并重新读取目标键".into());
        }
        let profile = state.store.get(&id).map_err(message)?;
        if profile.read_only || profile.redis_revision.as_deref() != Some(&revision) {
            return Err("Redis 连接配置已更改，请重新读取目标键".into());
        }
        let pending = draft.pending.ok_or("Redis 删除确认尚未就绪")?;
        return redis_write_outcome(pending.commit().await);
    }
    let mut client = redis_client(&state.store, &id, &revision).await?;
    let result = match change {
        RedisChange::Create { key, value, ttl_ms } => {
            let ttl = ttl_ms
                .map(|ttl| ttl.parse::<u64>())
                .transpose()
                .map_err(|_| "Redis TTL 须为正整数毫秒")?;
            client.create_string(key, value, ttl).await
        }
        RedisChange::Update {
            key,
            original,
            value,
        } => client.change_string(key, original, value).await,
        RedisChange::Delete { .. } => unreachable!(),
        RedisChange::HashField {
            key,
            field,
            original,
            value,
            new_key,
        } => {
            client
                .change_hash_field(key, field, original, value, new_key)
                .await
        }
        RedisChange::SetMember {
            key,
            member,
            remove,
            new_key,
        } => client.change_set_member(key, member, remove, new_key).await,
        RedisChange::ListAppend {
            key,
            value,
            new_key,
        } => client.append_list(key, value, new_key).await,
        RedisChange::ListItem {
            key,
            index,
            original,
            value,
        } => match value {
            Some(value) => client.update_list_item(key, &index, original, value).await,
            None => client.delete_list_item(key, &index, original).await,
        },
        RedisChange::Expiry {
            key,
            key_type,
            original,
            ttl_ms,
        } => {
            let ttl = ttl_ms
                .map(|ttl| ttl.parse::<u64>())
                .transpose()
                .map_err(|_| "Redis TTL 须为正整数毫秒")?;
            client.change_expiry(key, &key_type, &original, ttl).await
        }
        RedisChange::SortedMember {
            key,
            member,
            original,
            score,
            new_key,
        } => {
            client
                .change_sorted_member(key, member, original, score, new_key)
                .await
        }
        RedisChange::StreamAppend {
            key,
            fields,
            new_key,
        } => client.append_stream(key, fields, new_key).await,
        RedisChange::StreamDelete { key, original } => {
            client.delete_stream_entry(key, original).await
        }
    };
    redis_write_outcome(result)
}

fn redis_write_outcome(result: dbspoke_core::Result<()>) -> Result<RedisWriteOutcome, String> {
    match result {
        Ok(()) => Ok(RedisWriteOutcome::Applied),
        Err(dbspoke_core::Error::RedisWriteUnknown) => Ok(RedisWriteOutcome::Unknown),
        Err(error) => Err(message(error)),
    }
}

#[tauri::command]
async fn list_objects(
    state: State<'_, AppState>,
    id: String,
    revision: String,
) -> Result<(Vec<SchemaObject>, String), String> {
    let profile = state.store.get(&id).map_err(message)?;
    if profile.revision() != Some(&revision) {
        return Err("连接配置已更改，请重新打开 MCP 权限".into());
    }
    if profile.redis.is_some() {
        return Err("请在 Redis 工作台浏览键".into());
    }
    if profile.meilisearch.is_some() {
        let client = SearchClient::from_profile(&profile, true).map_err(message)?;
        let indexes = client.catalog().await.map_err(message)?;
        let objects = indexes
            .into_iter()
            .map(|index| client.schema_object(index))
            .collect();
        return Ok((objects, revision));
    }
    if let Some(target) = &profile.network {
        let objects = target
            .objects(profile.network_credentials().map_err(message)?)
            .await
            .map_err(message)?;
        return Ok((objects, revision));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let revision = profile.pairing_revision().map_err(message)?;
        let objects = match profile.file_driver {
            FileDriver::Sqlite => dbspoke_core::objects(&profile),
            FileDriver::Duckdb => dbspoke_core::duck::objects(&profile, None),
        }
        .map_err(message)?;
        profile.check_pairing_revision(&revision).map_err(message)?;
        Ok((objects, revision))
    })
    .await
    .map_err(message)?
}

// 目录与表数据共用目标版本。即便驱动先返回错误，也要优先处理目标变化。
async fn read_catalog<T>(
    store: &Store,
    id: &str,
    revision: &str,
    read: impl AsyncFnOnce(Profile) -> Result<T, String>,
) -> Result<T, String> {
    let current = || {
        let profile = store.get(id).map_err(|error| match error {
            dbspoke_core::Error::Invalid(_) => "连接已更改，请重新加载".to_owned(),
            other => message(other),
        })?;
        if profile.sql_revision.as_deref() != Some(revision) {
            return Err("连接已更改，请重新加载".to_owned());
        }
        Ok(profile)
    };
    let result = read(current()?).await;
    current()?;
    result
}

#[tauri::command]
async fn list_schemas(
    state: State<'_, AppState>,
    id: String,
    revision: String,
) -> Result<Vec<String>, String> {
    read_catalog(&state.store, &id, &revision, async move |profile| {
        if profile.file_driver == FileDriver::Duckdb {
            return tauri::async_runtime::spawn_blocking(move || {
                dbspoke_core::duck::schemas(&profile).map_err(message)
            })
            .await
            .map_err(message)?;
        }
        let target = profile.network.as_ref().ok_or("此连接没有独立 Schema")?;
        target
            .schemas(profile.network_credentials().map_err(message)?)
            .await
            .map_err(message)
    })
    .await
}

#[tauri::command]
async fn list_schema_objects(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    schema: Option<String>,
) -> Result<Vec<SchemaObject>, String> {
    read_catalog(&state.store, &id, &revision, async move |profile| {
        if let Some(target) = &profile.network {
            let schema = schema
                .as_deref()
                .ok_or("请选择对象所在的 Schema 或数据库")?;
            return target
                .schema_objects(
                    profile.network_credentials().map_err(message)?,
                    Some(schema),
                )
                .await
                .map_err(message);
        }
        tauri::async_runtime::spawn_blocking(move || {
            match profile.file_driver {
                FileDriver::Sqlite => dbspoke_core::objects(&profile),
                FileDriver::Duckdb => dbspoke_core::duck::objects(&profile, schema.as_deref()),
            }
            .map_err(message)
        })
        .await
        .map_err(message)?
    })
    .await
}

#[tauri::command]
async fn list_object_indexes(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    schema: Option<String>,
    name: String,
) -> Result<Vec<ObjectIndex>, String> {
    read_catalog(&state.store, &id, &revision, async move |profile| {
        if let Some(target) = &profile.network {
            let schema = schema
                .as_deref()
                .ok_or("请选择对象所在的 Schema 或数据库")?;
            return target
                .indexes(
                    profile.network_credentials().map_err(message)?,
                    schema,
                    &name,
                )
                .await
                .map_err(message);
        }
        tauri::async_runtime::spawn_blocking(move || {
            match profile.file_driver {
                FileDriver::Sqlite => dbspoke_core::sqlite_indexes(&profile, &name),
                FileDriver::Duckdb => dbspoke_core::duck::indexes(
                    &profile,
                    schema.as_deref().ok_or("请选择对象所在的 Schema")?,
                    &name,
                ),
            }
            .map_err(message)
        })
        .await
        .map_err(message)?
    })
    .await
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct EditorCatalog {
    default_schema: Option<String>,
    // 每段为 (Schema、表名、连续字段)。同表可分多段，无需驱动预排序。
    tables: Vec<(String, String, Vec<String>)>,
}

impl EditorCatalog {
    fn sqlite(profile: &Profile) -> dbspoke_core::Result<Self> {
        // SQLite 已按表排序。直接写入传输结构，避免为每个字段复制库名和表名。
        let mut result = Self {
            default_schema: Some("main".into()),
            tables: Vec::new(),
        };
        dbspoke_core::visit_sqlite_catalog(profile, |table, name| {
            if let Some((_, last, columns)) = result.tables.last_mut()
                && last == table
            {
                columns.push(name);
            } else {
                result
                    .tables
                    .push(("main".into(), table.into(), vec![name]));
            }
        })?;
        Ok(result)
    }
}

impl From<SqlCatalog> for EditorCatalog {
    fn from(catalog: SqlCatalog) -> Self {
        let mut result = Self {
            default_schema: catalog.default_schema,
            tables: Vec::new(),
        };
        for field in catalog.fields {
            if let Some((schema, table, columns)) = result.tables.last_mut()
                && *schema == field.schema
                && *table == field.table
            {
                columns.push(field.name);
            } else {
                result
                    .tables
                    .push((field.schema, field.table, vec![field.name]));
            }
        }
        result
    }
}

#[test]
fn editor_catalog_sqlite_matches_flat_catalog_and_refreshes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("目录.db");
    let profile = Profile::sqlite(
        "1".into(),
        "测试".into(),
        path.to_string_lossy().into(),
        true,
    );
    assert!(EditorCatalog::sqlite(&profile).is_err());
    assert!(!path.exists());
    let db = rusqlite::Connection::open(&path).unwrap();
    let read = || serde_json::to_value(EditorCatalog::sqlite(&profile).unwrap()).unwrap();
    assert_eq!(
        read(),
        serde_json::json!({"defaultSchema":"main","tables":[]})
    );
    db.execute_batch(
        r#"CREATE TABLE "主.表" (z TEXT, "字""段" INTEGER, a AS (z || z));
           CREATE TABLE "主.表2" (id INTEGER PRIMARY KEY AUTOINCREMENT);
           CREATE VIEW v AS SELECT z AS "列.一" FROM "主.表";"#,
    )
    .unwrap();
    let expected = serde_json::json!({"defaultSchema":"main","tables":[
        ["main","v",["列.一"]], ["main","主.表",["z","字\"段","a"]], ["main","主.表2",["id"]]
    ]});
    assert_eq!(read(), expected);
    let flat = dbspoke_core::sql_catalog(&profile).unwrap();
    assert_eq!(
        serde_json::to_value(EditorCatalog::from(flat)).unwrap(),
        expected
    );
    db.execute_batch("DROP VIEW v; ALTER TABLE \"主.表2\" ADD COLUMN more TEXT")
        .unwrap();
    let changed = read();
    assert_eq!(changed["tables"].as_array().unwrap().len(), 2);
    assert_eq!(changed["tables"][1][2], serde_json::json!(["id", "more"]));
}

#[test]
fn editor_catalog_keeps_order_and_schema_boundaries() {
    let catalog = SqlCatalog {
        default_schema: Some("主.库".into()),
        fields: [
            ("主.库", "订单", "a"),
            ("主.库", "订单", "b]"),
            ("aux", "订单", "a"),
            ("aux", "明细", "a"),
            ("主.库", "订单", "c"),
        ]
        .into_iter()
        .map(|(schema, table, name)| dbspoke_core::SqlCatalogField {
            schema: schema.into(),
            table: table.into(),
            name: name.into(),
        })
        .collect(),
    };
    assert_eq!(
        serde_json::to_value(EditorCatalog::from(catalog)).unwrap(),
        serde_json::json!({"defaultSchema":"主.库","tables":[
            ["主.库","订单",["a","b]"]], ["aux","订单",["a"]],
            ["aux","明细",["a"]], ["主.库","订单",["c"]]
        ]})
    );
}

#[tauri::command]
async fn sql_catalog(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    schema: Option<String>,
) -> Result<EditorCatalog, String> {
    let profile = bound_sql_profile(&state.store, &id, &revision)?;
    if let Some(mut target) = profile.network.clone() {
        if target.mysql_server()
            && let Some(database) = schema
        {
            target.database = database;
        }
        return target
            .sql_catalog(profile.network_credentials().map_err(message)?)
            .await
            .map(EditorCatalog::from)
            .map_err(message);
    }
    tauri::async_runtime::spawn_blocking(move || {
        match profile.file_driver {
            FileDriver::Sqlite => EditorCatalog::sqlite(&profile),
            FileDriver::Duckdb => dbspoke_core::duck::catalog(&profile).map(EditorCatalog::from),
        }
        .map_err(message)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn describe_sqlite_tables(
    state: State<'_, AppState>,
    id: String,
    tables: Vec<String>,
    pairing_revision: String,
    scan_id: Option<uuid::Uuid>,
) -> Result<Vec<Vec<ObjectColumn>>, String> {
    let store = state.store.clone();
    state
        .sqlite_scan
        .read(store, id, pairing_revision, tables, scan_id)
        .await
}

#[tauri::command]
fn close_sqlite_scan(state: State<AppState>, scan_id: uuid::Uuid) -> Result<(), String> {
    state.sqlite_scan.close(scan_id)
}

#[tauri::command]
async fn describe_postgres_tables(
    state: State<'_, AppState>,
    id: String,
    tables: Vec<(String, String)>,
    pairing_revision: String,
) -> Result<Vec<Vec<ObjectColumn>>, String> {
    let profile = state.store.get(&id).map_err(message)?;
    profile
        .check_pairing_revision(&pairing_revision)
        .map_err(message)?;
    let target = profile.network.as_ref().ok_or("请选择 PostgreSQL 连接")?;
    let columns = target
        .describe_postgres_tables(profile.network_credentials().map_err(message)?, &tables)
        .await
        .map_err(message)?;
    state
        .store
        .get(&id)
        .map_err(message)?
        .check_pairing_revision(&pairing_revision)
        .map_err(message)?;
    Ok(columns)
}

#[tauri::command]
async fn describe_object(
    state: State<'_, AppState>,
    id: String,
    schema: Option<String>,
    name: String,
    pairing_revision: String,
) -> Result<Vec<ObjectColumn>, String> {
    let profile = state.store.get(&id).map_err(message)?;
    profile
        .check_pairing_revision(&pairing_revision)
        .map_err(message)?;
    if profile.redis.is_some() {
        if schema.is_some() {
            return Err("请直接输入 Redis 键名".into());
        }
        return dbspoke_core::agent::redis_agent_columns(&profile, &name)
            .await
            .map_err(message);
    }
    if profile.meilisearch.is_some() {
        if schema.is_some() {
            return Err("请选择此连接目录中的对象".into());
        }
        return dbspoke_core::agent::search_agent_columns(&profile, &name)
            .await
            .map_err(message);
    }
    describe_sql(profile, schema, name).await
}

#[tauri::command]
async fn describe_sql_object(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    schema: Option<String>,
    name: String,
) -> Result<Vec<ObjectColumn>, String> {
    read_catalog(&state.store, &id, &revision, async move |profile| {
        describe_sql(profile, schema, name).await
    })
    .await
}

async fn describe_sql(
    profile: Profile,
    schema: Option<String>,
    name: String,
) -> Result<Vec<ObjectColumn>, String> {
    if let Some(target) = &profile.network {
        let schema = schema
            .as_deref()
            .ok_or("请选择对象所在的 Schema 或数据库")?;
        return target
            .describe(
                profile.network_credentials().map_err(message)?,
                schema,
                &name,
            )
            .await
            .map_err(message);
    }
    tauri::async_runtime::spawn_blocking(move || {
        match profile.file_driver {
            FileDriver::Sqlite => dbspoke_core::describe_table(&profile, &name),
            FileDriver::Duckdb => dbspoke_core::duck::describe(
                &profile,
                schema.as_deref().ok_or("请选择对象所在的 Schema")?,
                &name,
            ),
        }
        .map_err(message)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn browse_table(
    state: State<'_, AppState>,
    id: String,
    revision: String,
    schema: Option<String>,
    table: String,
    offset: u32,
    time_range: Option<dbspoke_core::TimeRange>,
) -> Result<TableData, String> {
    let profile = bound_sql_profile(&state.store, &id, &revision)?;
    if let Some(target) = &profile.network {
        let schema = schema
            .as_deref()
            .ok_or("请选择对象所在的 Schema 或数据库")?;
        return target
            .browse_with_time_range(
                profile.network_credentials().map_err(message)?,
                schema,
                &table,
                offset,
                profile.read_only,
                time_range.as_ref(),
            )
            .await
            .map_err(message);
    }
    if time_range.is_some() {
        return Err("此适配器不支持按时间范围预览".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        match profile.file_driver {
            FileDriver::Sqlite => dbspoke_core::browse_table(&profile, &table, offset),
            FileDriver::Duckdb => dbspoke_core::duck::browse(
                &profile,
                schema.as_deref().ok_or("请选择对象所在的 Schema")?,
                &table,
                offset,
            ),
        }
        .map_err(message)
    })
    .await
    .map_err(message)?
}

#[derive(serde::Deserialize)]
struct GridChanges {
    id: String,
    table: String,
    schema: Option<String>,
    revision: String,
    #[serde(rename = "tableRevision")]
    table_revision: Option<String>,
    columns: Vec<String>,
    changes: Vec<Change>,
    mode: GridWriteMode,
}

fn bound_sql_profile(store: &Store, id: &str, revision: &str) -> Result<Profile, String> {
    let profile = store.get(id).map_err(message)?;
    if profile.meilisearch.is_some() || profile.redis.is_some() {
        return Err("请选择支持 SQL 的数据库连接".into());
    }
    if profile.sql_revision.as_deref() != Some(revision) {
        return Err("连接目标、信任配置或凭据已变更，请重新打开查询或表数据".into());
    }
    Ok(profile)
}

fn grid_error(error: dbspoke_core::Error) -> serde_json::Value {
    match error {
        dbspoke_core::Error::GridChange { index, message } => {
            serde_json::json!({ "changeIndex": index, "message": message })
        }
        other => other.to_string().into(),
    }
}

#[tauri::command]
async fn apply_changes(
    state: State<'_, AppState>,
    input: GridChanges,
) -> Result<GridCommit, serde_json::Value> {
    let GridChanges {
        id,
        table,
        schema,
        revision,
        table_revision,
        columns,
        changes,
        mode,
    } = input;
    let profile = bound_sql_profile(&state.store, &id, &revision)?;
    if profile.network.is_some() {
        let schema = schema
            .as_deref()
            .ok_or("请选择对象所在的 Schema 或数据库")?;
        return match dbspoke_core::commit_network_grid_at_revision(
            &profile,
            schema,
            &table,
            &columns,
            changes,
            mode,
            table_revision.as_deref(),
        )
        .await
        {
            Err(error @ dbspoke_core::Error::GridCommitUnknown) => Ok(GridCommit::Unknown {
                message: error.to_string(),
            }),
            result => result.map_err(grid_error),
        };
    }
    if mode != GridWriteMode::Atomic {
        return Err("此连接仅支持原子网格提交".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        match profile.file_driver {
            FileDriver::Sqlite => dbspoke_core::apply_changes(&profile, &table, &columns, changes),
            FileDriver::Duckdb => dbspoke_core::duck::apply_changes(
                &profile,
                schema.as_deref().ok_or("请选择对象所在的 Schema")?,
                &table,
                &columns,
                changes,
            ),
        }
        .map(|applied| GridCommit::Atomic { applied })
        .map_err(grid_error)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn load_preferences(state: State<'_, AppState>) -> Result<PreferencesSnapshot, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.preferences().map_err(message))
        .await
        .map_err(message)?
}

#[tauri::command]
async fn save_preferences(
    state: State<'_, AppState>,
    preferences: Preferences,
    revision: i64,
) -> Result<i64, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store
            .save_preferences(&preferences, revision)
            .map_err(message)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn list_query_history(
    state: State<'_, AppState>,
    search: String,
    before: Option<i64>,
) -> Result<HistoryPage<HistoryEntry>, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.query_history_page(&search, before).map_err(message)
    })
    .await
    .map_err(message)?
}

#[tauri::command]
async fn clear_query_history(state: State<'_, AppState>) -> Result<(), String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.clear_query_history().map_err(message))
        .await
        .map_err(message)?
}

#[tauri::command]
async fn query_history_enabled(state: State<'_, AppState>) -> Result<bool, String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || store.query_history_enabled().map_err(message))
        .await
        .map_err(message)?
}

#[tauri::command]
async fn set_query_history_enabled(
    state: State<'_, AppState>,
    enabled: bool,
) -> Result<(), String> {
    let store = state.store.clone();
    tauri::async_runtime::spawn_blocking(move || {
        store.set_query_history_enabled(enabled).map_err(message)
    })
    .await
    .map_err(message)?
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct QueryRun {
    result: Result<QueryOutput, String>,
    history: HistoryStatus,
    in_transaction: bool,
    transaction_aborted: bool,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum HistoryStatus {
    Saved,
    Disabled,
    Failed,
}

async fn save_query_history(
    store: Store,
    profile: Profile,
    target_detail: Option<String>,
    status: QueryStatus,
    elapsed_ms: i64,
    returned_rows: i64,
) -> HistoryStatus {
    match tauri::async_runtime::spawn_blocking(move || {
        store.record_query(
            &profile,
            target_detail.as_deref(),
            status,
            elapsed_ms,
            returned_rows,
        )
    })
    .await
    {
        Ok(Ok(true)) => HistoryStatus::Saved,
        Ok(Ok(false)) => HistoryStatus::Disabled,
        _ => HistoryStatus::Failed,
    }
}

#[derive(serde::Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum QueryProgress<'a> {
    Registered,
    Executing,
    Rows {
        index: usize,
        columns: &'a [String],
        rows: &'a [Vec<Cell>],
    },
}

#[derive(serde::Deserialize)]
struct QueryText {
    sql: String,
    cursor: Option<usize>,
    revision: String,
}

#[tauri::command]
async fn run_query(
    state: State<'_, AppState>,
    id: String,
    tab_id: String,
    query_id: String,
    text: QueryText,
    schema: Option<String>,
    progress: Channel<tauri::ipc::InvokeResponseBody>,
) -> Result<QueryRun, String> {
    let QueryText {
        sql,
        cursor,
        revision,
    } = text;
    let stop = Arc::new(AtomicBool::new(false));
    let running = Arc::clone(&state.running);
    let (profile, session, sql) = {
        let mut tabs = state.query_tabs.lock().await;
        if state.saving_profiles.lock().map_err(message)?.contains(&id) {
            return Err("此连接正在保存，请稍后再执行查询".into());
        }
        let profile = bound_sql_profile(&state.store, &id, &revision)?;
        let sql = match (cursor, &profile.network, profile.file_driver) {
            (None, _, _) => sql,
            (Some(cursor), Some(target), _) if target.driver.uses_oracle() => {
                dbspoke_core::oracle_current_statement(&sql, cursor).map_err(message)?
            }
            (Some(cursor), Some(target), _) if target.driver.uses_mysql() => {
                dbspoke_core::mysql_current_statement(&sql, cursor).map_err(message)?
            }
            (Some(cursor), Some(target), _) if target.driver == dbspoke_core::Driver::Firebird => {
                dbspoke_core::firebird_current_statement(&sql, cursor).map_err(message)?
            }
            (Some(cursor), None, FileDriver::Sqlite) => {
                dbspoke_core::sqlite_current_statement(&sql, cursor).map_err(message)?
            }
            (Some(cursor), Some(target), _) => {
                dbspoke_core::native_current_statement(target.driver, &sql, cursor)
                    .map_err(message)?
            }
            (Some(_), None, _) => return Err("此数据源不支持在 Rust 中提取当前语句".into()),
        };
        if schema.is_some()
            && profile.file_driver != FileDriver::Duckdb
            && !profile.network.as_ref().is_some_and(|target| {
                target.driver.supports_query_schema() || target.mysql_server()
            })
        {
            return Err("此连接使用已保存的数据库作为查询目标".into());
        }
        let mut jobs = running.lock().map_err(message)?;
        if jobs.contains_key(&query_id) {
            return Err("查询已在执行".into());
        }
        let session = match tabs.get_mut(&tab_id) {
            Some(tab)
                if tab.connection == id && tab.revision == revision && tab.schema == schema =>
            {
                Some(tab.session.take().ok_or("此标签已有查询在执行")?)
            }
            Some(_) => return Err("此标签已有活动会话，请沿用其连接和 Schema".into()),
            None => {
                tabs.insert(
                    tab_id.clone(),
                    QueryTab {
                        connection: id,
                        revision,
                        schema: schema.clone(),
                        session: None,
                    },
                );
                None
            }
        };
        jobs.insert(query_id.clone(), Arc::clone(&stop));
        (profile, session, sql)
    };
    let started = Instant::now();
    let send = move |event: QueryProgress<'_>| {
        // 预览通道中断时，执行和事务仍走正常的终态处理。
        if let Ok(json) = serde_json::to_string(&event) {
            let _ = progress.send(tauri::ipc::InvokeResponseBody::Json(json));
        }
    };
    send(QueryProgress::Registered);
    let mut batch = {
        let send = send.clone();
        move |index, result: &ResultSet, range: std::ops::Range<usize>| {
            send(QueryProgress::Rows {
                index,
                columns: &result.columns,
                rows: &result.rows[range],
            });
        }
    };
    let (result, session) = match &profile.network {
        Some(target) => {
            let execution = async {
                let mut session = match session {
                    Some(QuerySession::Network(session)) => session,
                    Some(_) => return Err("查询会话的数据源已变更".into()),
                    None => {
                        let credentials = profile.network_credentials().map_err(message)?;
                        match NetworkSession::open_in_schema(
                            target.clone(),
                            credentials,
                            profile.read_only,
                            Arc::clone(&stop),
                            schema.as_deref(),
                        )
                        .await
                        {
                            Ok(Some(session)) => Box::new(session),
                            Ok(None) => {
                                return Ok((
                                    Ok(QueryOutput {
                                        cancelled: true,
                                        ..QueryOutput::default()
                                    }),
                                    None,
                                ));
                            }
                            Err(error) => return Err(message(error)),
                        }
                    }
                };
                send(QueryProgress::Executing);
                let result = session.execute_with_batches(&sql, stop, &mut batch).await;
                let session = session
                    .in_transaction()
                    .then_some(QuerySession::Network(session));
                Ok::<_, String>((result.map_err(message), session))
            };
            match execution.await {
                Ok((result, session)) => (result, session),
                Err(error) => (Err(error), None),
            }
        }
        None => {
            let target = profile.clone();
            let session_schema = schema.clone();
            let completed = tauri::async_runtime::spawn_blocking(move || {
                let session = match (session, target.file_driver) {
                    (Some(session), _) => session,
                    (None, FileDriver::Sqlite) => {
                        QuerySession::Sqlite(SqliteSession::open(&target)?)
                    }
                    (None, FileDriver::Duckdb) => {
                        QuerySession::Duckdb(dbspoke_core::duck::Session::open_in_schema(
                            &target,
                            session_schema.as_deref(),
                        )?)
                    }
                };
                send(QueryProgress::Executing);
                match session {
                    QuerySession::Sqlite(mut session) => {
                        let result = session.execute_with_batches(&sql, stop, &mut batch);
                        Ok((
                            result,
                            session
                                .in_transaction()
                                .then_some(QuerySession::Sqlite(session)),
                        ))
                    }
                    QuerySession::Duckdb(mut session) => {
                        let result = session.execute(&sql, stop, &mut batch);
                        Ok((
                            result,
                            session
                                .in_transaction()
                                .then_some(QuerySession::Duckdb(session)),
                        ))
                    }
                    QuerySession::Network(_) => Err(dbspoke_core::Error::Invalid(
                        "查询会话的数据源已变更".into(),
                    )),
                }
            })
            .await
            .map_err(message)
            .and_then(|result| result.map_err(message));
            match completed {
                Ok((result, session)) => (result.map_err(message), session),
                Err(error) => (Err(error), None),
            }
        }
    };
    let in_transaction = session.is_some();
    let transaction_aborted = match &session {
        Some(QuerySession::Network(session)) => session.transaction_aborted(),
        Some(QuerySession::Duckdb(session)) => session.transaction_aborted(),
        _ => false,
    };
    {
        let mut tabs = state.query_tabs.lock().await;
        if let Some(session) = session {
            if let Some(tab) = tabs.get_mut(&tab_id) {
                tab.session = Some(session);
            }
        } else {
            tabs.remove(&tab_id);
        }
    }
    let status = QueryStatus::from_result(&result);
    let elapsed_ms = i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX);
    let returned_rows = result.as_ref().map_or(0, |output| {
        output.results.iter().map(|set| set.rows.len() as i64).sum()
    });
    let history = save_query_history(
        state.store.clone(),
        profile,
        schema,
        status,
        elapsed_ms,
        returned_rows,
    )
    .await;
    if let Ok(mut jobs) = running.lock() {
        jobs.remove(&query_id);
    }
    Ok(QueryRun {
        result,
        history,
        in_transaction,
        transaction_aborted,
    })
}

#[tauri::command]
async fn close_query_tab(state: State<'_, AppState>, tab_id: String) -> Result<(), String> {
    let session = {
        let mut tabs = state.query_tabs.lock().await;
        let Some(tab) = tabs.get_mut(&tab_id) else {
            return Ok(());
        };
        tab.session.take().ok_or("此标签已有查询在执行")?
    };
    let result = match session {
        QuerySession::Sqlite(session) => session.rollback(),
        QuerySession::Duckdb(mut session) => {
            tauri::async_runtime::spawn_blocking(move || session.rollback())
                .await
                .map_err(|error| dbspoke_core::Error::Invalid(error.to_string()))
                .and_then(|result| result)
        }
        QuerySession::Network(session) => session.close().await,
    };
    state.query_tabs.lock().await.remove(&tab_id);
    result.map_err(|error| format!("查询会话已断开，无法确认回滚结果，请核对数据库状态。{error}"))
}

#[tauri::command]
fn cancel_query(state: State<AppState>, query_id: String) -> Result<(), String> {
    if let Some(stop) = state.running.lock().map_err(message)?.get(&query_id) {
        stop.store(true, Ordering::Relaxed);
    }
    let cancel = state
        .reads
        .lock()
        .map_err(message)?
        .get_mut(&query_id)
        .and_then(Option::take);
    if let Some(cancel) = cancel {
        let _ = cancel.send(());
    }
    Ok(())
}

#[tauri::command]
async fn export_csv(
    app: tauri::AppHandle,
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = file_picker::choose(&app, "CSV", &["csv"], Some("results.csv".into()))?
        else {
            return Ok(false);
        };
        let parent = path.parent().ok_or("导出目录无效")?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(message)?;
        dbspoke_core::write_csv(&mut temp, &columns, &rows).map_err(message)?;
        temp.persist(path).map_err(message)?;
        Ok(true)
    })
    .await
    .map_err(message)?
}

fn open_workspace(
    app: &tauri::App,
    #[cfg(windows)] automatic: bool,
) -> Result<Option<AppState>, &'static str> {
    let directory = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "无法定位应用数据目录。请检查当前系统账户的本地数据目录。")?
        .join("v1");
    #[cfg(debug_assertions)]
    let directory = match std::env::var_os("DBSPOKE_TEST_WORKSPACE_DIR") {
        Some(value) => {
            let path = std::path::PathBuf::from(value);
            if !path.is_absolute() {
                return Err("DBSPOKE_TEST_WORKSPACE_DIR 须为绝对路径");
            }
            path
        }
        None => directory,
    };
    let store = Store::open(directory.join("workspace.sqlite3"))
        .map_err(|error| dbspoke_core::workspace_open_error(&error))?;
    #[cfg(windows)]
    match wake::join(&directory, automatic, app.handle()) {
        Ok(Some(wake)) => {
            app.manage(wake);
        }
        Ok(None) => return Ok(None),
        Err(_) => return Err("无法检查已有窗口。请检查当前用户会话并重试。"),
    }
    let cleanup = store.clone();
    tauri::async_runtime::spawn_blocking(move || cleanup.desktop_keys().clean_retired());
    let http = tauri::async_runtime::block_on(LocalHttp::restore(store.clone()))
        .map_err(|_| "无法读取本机 MCP 服务设置。请保留工作区，检查文件是否可读或被占用。")?;
    Ok(Some(AppState {
        store,
        http: tokio::sync::Mutex::new(http),
        running: Default::default(),
        reads: Default::default(),
        sqlite_scan: Default::default(),
        query_tabs: Default::default(),
        saving_profiles: Default::default(),
        redis_delete: Default::default(),
    }))
}

fn main() {
    // Database dispatch can exceed Tokio’s default worker stack in debug builds.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 * 1024 * 1024)
        .build()
        .expect("DBSpoke could not initialize its async runtime");
    tauri::async_runtime::set(runtime.handle().clone());

    tauri::Builder::default()
        .on_window_event(desktop::window_event)
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            // Tauri 会将 setup 返回的错误转为 panic。工作区不可用时仅显示系统提示。
            #[cfg(windows)]
            let automatic = std::env::args_os().skip(1).eq(["--autostart"]);
            let state = match open_workspace(
                app,
                #[cfg(windows)]
                automatic,
            ) {
                Ok(Some(state)) => state,
                Ok(None) => {
                    app.handle().exit(0);
                    return Ok(());
                }
                Err(reason) => {
                    let handle = app.handle().clone();
                    app.dialog()
                        .message(reason)
                        .title("DBSpoke 无法打开工作区")
                        .kind(tauri_plugin_dialog::MessageDialogKind::Error)
                        .show(move |_| handle.exit(1));
                    return Ok(());
                }
            };
            app.manage(desktop::Sessions::new(state.store.clone()));
            app.manage(state);
            #[cfg(windows)]
            app.manage(file_picker::Picker::default());
            let builder =
                tauri::WebviewWindowBuilder::from_config(app, &app.config().app.windows[0])?;
            #[cfg(windows)]
            {
                let hidden = tray::initialize(app.handle(), automatic);
                let window = builder.visible(!hidden).build()?;
                tray::attach(&window, hidden);
            }
            #[cfg(not(windows))]
            builder.build()?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            list_agent_profiles,
            list_agent_grants,
            list_agent_groups,
            create_agent_group,
            rename_agent_group,
            delete_agent_group,
            list_agent_clients,
            manage_agent_client,
            agent_rules,
            change_agent_rule,
            desktop::desktop_connect,
            desktop::desktop_disconnect,
            desktop::desktop_status,
            agent_policy,
            change_agent_policy,
            change_connection_rule,
            agent_scope_policy,
            change_agent_scope_policy,
            change_group_members,
            pair_agent,
            revoke_agent,
            pending_agent_writes,
            sqlite_agent_write_columns,
            decide_agent_write,
            list_agent_audit,
            clear_agent_audit,
            agent_endpoint,
            agent_http_status,
            configure_agent_http,
            issue_agent_key,
            update_agent_key,
            reveal_agent_key,
            check_agent_key,
            export_agent_skill,
            list_adapters,
            import_custom_uri,
            import_network_uri,
            import_search_uri,
            list_profiles,
            reconnect_profile,
            test_profile,
            local_files::open_sql_file,
            local_files::save_sql_file,
            local_files::create_sample_file,
            create_duckdb_file,
            save_profile,
            delete_profile,
            duplicate_profile,
            export_profile,
            test_network_profile,
            save_network_profile,
            test_search_profile,
            save_search_profile,
            search_indexes,
            search_fields,
            search_documents,
            search_document,
            search_records,
            refresh_job_logs,
            search_write,
            search_task,
            test_redis_profile,
            save_redis_profile,
            redis_keys,
            redis_read,
            prepare_redis_delete,
            cancel_redis_delete,
            redis_write,
            list_objects,
            list_schemas,
            list_schema_objects,
            list_object_indexes,
            sql_catalog,
            describe_object,
            describe_sql_object,
            describe_sqlite_tables,
            close_sqlite_scan,
            describe_postgres_tables,
            browse_table,
            apply_changes,
            run_query,
            close_query_tab,
            cancel_query,
            list_query_history,
            load_preferences,
            save_preferences,
            #[cfg(windows)]
            startup::startup_status,
            #[cfg(windows)]
            startup::set_startup,
            #[cfg(windows)]
            tray::configure_tray,
            #[cfg(windows)]
            tray::background_window,
            #[cfg(windows)]
            tray::restore_window,
            clear_query_history,
            query_history_enabled,
            set_query_history_enabled,
            export_csv
        ])
        .build(tauri::generate_context!())
        .expect("DBSpoke could not start")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                desktop::shutdown(app)
            }
        });
}

#[cfg(test)]
mod catalog_tests {
    use super::*;

    #[tokio::test]
    async fn catalog_rejects_target_changes_before_and_during_reads() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path().join("workspace.sqlite")).unwrap();
        let input = |file: &str| {
            let path = dir.path().join(file);
            rusqlite::Connection::open(&path)
                .unwrap()
                .execute_batch("CREATE TABLE orders(id INTEGER)")
                .unwrap();
            ProfileInput {
                name: "orders".into(),
                read_only: true,
                path: path.to_string_lossy().into_owned(),
                file_driver: FileDriver::Sqlite,
            }
        };
        let p = store.save(None, input("first.sqlite")).unwrap();
        let rev = p.sql_revision.as_deref().unwrap();
        let result = read_catalog(&store, &p.id, rev, async |_| {
            store
                .save(Some(p.id.clone()), input("other.sqlite"))
                .unwrap();
            Ok(42)
        })
        .await;
        assert!(result.is_err());
        let stale: Result<(), _> =
            read_catalog(&store, &p.id, rev, async |_| panic!("过期请求不应读取对象")).await;
        assert!(stale.is_err());
    }
}
