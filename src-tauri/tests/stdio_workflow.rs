#[path = "../../crates/core/tests/support/mod.rs"]
mod support;

use std::{process::Stdio, time::Duration};

use dbspoke_core::{
    Driver, FileDriver, NetworkInput, ProfileInput, Store,
    agent::{
        ObjectGrant, Pairing,
        decision::{Mode, Rule, Selection},
        write::{WriteAction, WriteDecision, WriteGrant, WritePolicy},
    },
    duck, parse_network_uri,
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
};

struct Client {
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    id: u64,
}

impl Client {
    async fn send(&mut self, message: Value) {
        let mut data = serde_json::to_vec(&message).unwrap();
        data.push(b'\n');
        self.input.write_all(&data).await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let operation = params["name"].as_str().unwrap_or(method);
        self.send(json!({"jsonrpc":"2.0", "id":self.id, "method":method, "params":params}))
            .await;
        let mut line = String::new();
        let read = tokio::time::timeout(Duration::from_secs(5), self.output.read_line(&mut line))
            .await
            .unwrap_or_else(|_| panic!("等待 {operation} 响应超时（请求 {}）", self.id))
            .unwrap_or_else(|error| {
                panic!("读取 {operation} 响应失败（请求 {}）：{error}", self.id)
            });
        assert_ne!(read, 0, "服务在响应 {operation} 前关闭");
        let response: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(response["id"], self.id);
        response
    }

    async fn call(&mut self, name: &str, arguments: Value) -> Value {
        self.request("tools/call", json!({"name": name, "arguments": arguments}))
            .await
    }
}

fn data(response: &Value) -> Value {
    assert!(response.get("error").is_none(), "{response}");
    let result = &response["result"];
    assert_ne!(result["isError"], true, "{response}");
    result.get("structuredContent").cloned().unwrap_or_else(|| {
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    })
}

fn rejected(response: &Value) {
    assert!(
        response.get("error").is_some() || response["result"]["isError"] == true,
        "{response}"
    );
}

fn shared_visibility(store: &Store, mode: Option<Mode>) {
    let rule = Rule {
        client: None,
        kind: "global".into(),
        id: String::new(),
        visible: mode.map(|mode| Selection {
            mode,
            groups: vec![],
            connections: vec![],
        }),
        operate: None,
        read: None,
        deny: false,
        by_name: false,
        future_fields: false,
        confirm_target: false,
    };
    store
        .change_agent_rule(rule, store.agent_rules().unwrap().revision, true)
        .unwrap();
}

fn business_error(response: &Value) -> &Value {
    assert!(response.get("error").is_none(), "{response}");
    let result = &response["result"];
    assert_eq!(result["isError"], true, "{response}");
    let details = &result["structuredContent"];
    assert!(details["message"].is_string(), "{response}");
    assert_eq!(result["content"][0]["text"], details.to_string());
    details
}

async fn assert_empty_scope(client: &mut Client) {
    for args in [
        json!({}),
        json!({"view":"saved"}),
        json!({"view":"connected"}),
    ] {
        let list = data(&client.call("list_connections", args).await);
        assert_eq!(list["connections"], json!([]));
        assert_eq!(list["complete"], true);
    }
}

async fn assert_revoked(client: &mut Client, connection: &str) {
    let list = data(&client.call("list_connections", json!({})).await);
    assert_eq!(list["complete"], true);
    assert!(
        !list["connections"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == connection)
    );
    for name in ["list_namespaces", "list_objects"] {
        let denied = client.call(name, json!({"connection":connection})).await;
        let missing = client
            .call(name, json!({"connection":uuid::Uuid::new_v4().to_string()}))
            .await;
        assert_eq!(business_error(&denied), business_error(&missing));
    }
}

#[test]
fn client_policy_over_stdio() {
    std::thread::Builder::new()
        .stack_size(12 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(client_policy());
        })
        .unwrap()
        .join()
        .unwrap();
}

fn client_databases(
    store: &Store,
    directory: &std::path::Path,
    writable_second: bool,
) -> [dbspoke_core::Profile; 2] {
    let create = |name: &str| {
        let path = directory.join(format!("{name}.sqlite3"));
        let database = rusqlite::Connection::open(&path).unwrap();
        database
            .execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, note TEXT); INSERT INTO items VALUES (1,'data'), (2,'data')")
            .unwrap();
        store
            .save(
                None,
                ProfileInput {
                    name: name.into(),
                    path: path.to_string_lossy().into_owned(),
                    file_driver: FileDriver::Sqlite,
                    read_only: name == "A" || (name == "B" && !writable_second),
                },
            )
            .unwrap()
    };
    [create("A"), create("B")]
}

fn item_scope() -> Vec<ObjectGrant> {
    vec![ObjectGrant {
        name: "items".into(),
        schema: None,
        fields: vec!["id".into()],
        query: true,
    }]
}

#[tokio::test]
#[ignore = "requires Codex CLI and a local MCP Inspector mcpdo installation"]
async fn external_sqlite_clients() {
    verify_clients(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires Codex CLI and a local MCP Inspector mcpdo installation"]
async fn external_http_clients() {
    verify_clients(true).await;
}

async fn verify_clients(http: bool) {
    use dbspoke_core::agent::policy::{ClientAction, PairOptions};
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let mut policy = store.agent_policy().unwrap();
    policy.settings.write = WritePolicy::Confirm;
    store
        .change_agent_policy(&policy.settings, policy.revision, true)
        .unwrap();
    let [a, b] = client_databases(&store, directory.path(), true);
    let pair = store
        .pair_agent_with_binding("test".into(), a.id.clone(), item_scope(), true)
        .await
        .unwrap();
    let id = pair.grant.client;
    let generation = || store.agent_clients().unwrap()[0].generation;
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap();
    let binary = std::env::var_os("DBSPOKE_TEST_PACKAGED_MCP")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_dbspoke-mcp").into());
    let skill = std::env::var_os("DBSPOKE_TEST_SKILL")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("skills/dbspoke-read/SKILL.md"));
    let mut child = Command::new("node")
        .arg(root.join("scripts/verify-mcp-clients.mjs"))
        .arg(std::env::var_os("DBSPOKE_TEST_CODEX").unwrap_or_else(|| "codex".into()))
        .arg(
            std::env::var_os("DBSPOKE_TEST_MCPDO")
                .expect("请指定 Inspector 的 mcp-bin.js 绝对路径"),
        )
        .current_dir(directory.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut steps = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut listener = dbspoke::agent_http::LocalHttp::restore(store.clone())
        .await
        .unwrap();
    let endpoint = if http {
        listener.configure(true, 0).await.unwrap().endpoint
    } else {
        None
    };
    let config = json!({"endpoint":endpoint,"command":std::path::PathBuf::from(binary),"skill":skill,"workspace":workspace,
                        "testWorkspace":cfg!(debug_assertions),"client":id,"token":pair.token,"first":a.id,"second":b.id,"writable":b.id});
    input
        .write_all(format!("{config}\n").as_bytes())
        .await
        .unwrap();
    for step in ["add", "write", "approve", "pause", "resume", "revoke"] {
        let next = tokio::time::timeout(Duration::from_secs(120), steps.next_line())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.as_deref(), Some(step));
        if step == "add" {
            let fields = vec!["id".into(), "note".into()];
            let result = store
                .create_pairing(
                    "test".into(),
                    b.id.clone(),
                    vec![ObjectGrant {
                        name: "items".into(),
                        schema: None,
                        fields,
                        query: true,
                    }],
                    true,
                    b.sql_revision.as_deref(),
                    PairOptions {
                        client: Some(id.clone()),
                        generation: Some(generation()),
                        write_grants: vec![WriteGrant {
                            object: "items".into(),
                            actions: vec![WriteAction::Update],
                            fields: vec!["note".into()],
                        }],
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            assert!(result.token.is_empty());
        } else if step == "approve" {
            let pending = store.pending_agent_writes().unwrap();
            assert_eq!(pending.len(), 2);
            for request in pending {
                store
                    .decide_agent_write(
                        &request.request.request_id,
                        &request.target,
                        request.generation,
                        request.policy_revision,
                        WriteDecision::Once,
                    )
                    .unwrap();
            }
        } else if step == "write" {
            let pending = store.pending_agent_writes().unwrap();
            assert_eq!(pending.len(), 2);
            assert!(pending.iter().all(|item| item.request.connection == b.id));
            assert!(pending.iter().all(|item| item.request.object == "items"));
            assert!(
                pending
                    .iter()
                    .all(|item| item.request.action == WriteAction::Update)
            );
            assert!(pending.iter().all(|item| !item.target.is_empty()));
            assert!(pending.iter().all(|item| item.generation == generation()));
            assert!(
                pending.iter().all(
                    |request| request.policy_revision == store.agent_policy().unwrap().revision
                )
            );
            assert!(pending.iter().all(|item| item.key_name == "test"));
            assert!(pending.iter().all(|item| item.connection_name == "B"));
            assert!(pending.iter().all(|item| item.expires_at > 0));
            assert!(pending.iter().all(|item| item.session_available == !http));
            let mut request_ids = pending
                .iter()
                .map(|item| item.request.request_id.as_str())
                .collect::<Vec<_>>();
            request_ids.sort_unstable();
            request_ids.dedup();
            assert_eq!(request_ids.len(), 2);
            let requested_values = pending
                .iter()
                .map(|item| {
                    serde_json::to_value(&item.request.values[0].value).unwrap()["value"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect::<std::collections::HashSet<_>>();
            assert_eq!(
                requested_values,
                [
                    "written-by-codex".to_owned(),
                    "written-by-inspector".to_owned(),
                ]
                .into()
            );
        } else {
            let action = match step {
                "pause" => ClientAction::Pause,
                "resume" => ClientAction::Resume,
                "revoke" => ClientAction::Revoke,
                _ => unreachable!(),
            };
            store
                .manage_agent_client(&id, generation(), action, None)
                .unwrap();
        }
        input.write_all(b"done\n").await.unwrap();
    }
    let db = rusqlite::Connection::open(&b.path).unwrap();
    assert_eq!(
        db.query_row("SELECT note FROM items WHERE id=1", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "written-by-codex"
    );
    assert_eq!(
        db.query_row("SELECT note FROM items WHERE id=2", [], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "written-by-inspector"
    );
    drop(input);
    assert!(
        tokio::time::timeout(Duration::from_secs(60), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

async fn client_policy() {
    use dbspoke_core::agent::policy::{Access, ClientAction, PairOptions, ScopePolicyUpdate};
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    let [a, b] = client_databases(&store, directory.path(), false);
    let scope = item_scope;
    let attempt = || store.pair_agent_with_binding("test".into(), a.id.clone(), scope(), true);
    assert!(attempt().await.is_err());
    store
        .change_connection_rule(
            &a.id,
            a.revision().unwrap(),
            &dbspoke_core::agent::policy::ConnectionRule {
                revision: store.agent_policy().unwrap().state_revision,
                access: Some(Access::Query),
            },
            true,
        )
        .unwrap();
    let mut pair = attempt().await.unwrap();
    let id = pair.grant.client.clone();
    let generation = || store.agent_clients().unwrap()[0].generation;
    let (_child, mut first) = start_client(&workspace, &pair).await;
    let (_child2, mut second) = start_client(&workspace, &pair).await;
    let list = data(&first.call("list_connections", json!({})).await);
    assert_eq!(list["connections"].as_array().unwrap().len(), 1);
    let request =
        |conn: &str| json!({"connection":conn,"object":"items","fields":["id"],"limit":1});
    rejected(&second.call("read_records", request(&b.id)).await);
    let intent = uuid::Uuid::new_v4().to_string();
    let add = || {
        store.create_pairing(
            "test".into(),
            b.id.clone(),
            scope(),
            true,
            b.sql_revision.as_deref(),
            PairOptions {
                client: Some(id.clone()),
                generation: Some(generation()),
                intent: Some(intent.clone()),
                ..Default::default()
            },
        )
    };
    assert!(add().await.is_err());
    support::allow_query_grants(&store);
    let inherited = store.agent_scope_policy(&id, "connection", &b.id).unwrap();
    assert_eq!(inherited.settings.default_access, Access::Query);
    assert_eq!(inherited.parent_settings.default_access, Access::Query);
    let mut denied_settings = inherited.settings.clone();
    denied_settings.default_access = Access::Deny;
    store
        .change_agent_scope_policy(
            &id,
            "connection",
            &b.id,
            &ScopePolicyUpdate {
                settings: denied_settings,
                revision: inherited.revision,
                follows_parent: false,
                parent_revision: inherited.parent_revision,
                parent_scope_id: inherited.parent_scope_id.clone(),
                target_revision: b.sql_revision.clone(),
            },
        )
        .unwrap();
    assert!(add().await.is_err());
    let denied = store.agent_scope_policy(&id, "connection", &b.id).unwrap();
    let mut allowed_settings = denied.settings.clone();
    allowed_settings.default_access = Access::Query;
    store
        .change_agent_scope_policy(
            &id,
            "connection",
            &b.id,
            &ScopePolicyUpdate {
                settings: allowed_settings,
                revision: denied.revision,
                follows_parent: false,
                parent_revision: denied.parent_revision,
                parent_scope_id: denied.parent_scope_id.clone(),
                target_revision: b.sql_revision.clone(),
            },
        )
        .unwrap();
    let extra = add().await.unwrap();
    assert!(extra.token.is_empty());
    assert!(add().await.is_err());
    assert_eq!(store.agent_clients().unwrap().len(), 1);
    assert_eq!(
        data(&second.call("list_connections", json!({})).await)["connections"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        data(&first.call("read_records", request(&b.id)).await)["rows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    #[cfg(windows)]
    {
        use dbspoke_core::agent::desktop;
        assert_eq!(
            data(
                &first
                    .call("list_connections", json!({"view":"connected"}))
                    .await
            )["connections"],
            json!([])
        );
        let mut session = Box::pin(desktop::Session::open(&store, &a.id, a.revision().unwrap()))
            .await
            .unwrap()
            .unwrap();
        let lease = session.activate(&store, "stdio-window").unwrap();
        let connected = data(
            &first
                .call("list_connections", json!({"view":"connected"}))
                .await,
        );
        assert_eq!(connected["complete"], cfg!(windows));
        assert_eq!(connected["connections"].as_array().unwrap().len(), 1);
        assert_eq!(connected["connections"][0]["id"], a.id);
        let mut next = request(&a.id);
        next["cursor"] =
            data(&first.call("read_records", next.clone()).await)["nextCursor"].clone();
        assert!(next["cursor"].is_string());
        lease.failed(&store).unwrap();
        let unknown = data(
            &first
                .call("list_connections", json!({"view":"connected"}))
                .await,
        );
        assert_eq!(unknown["complete"], false);
        assert_eq!(unknown["connections"], json!([]));
        desktop::disconnect(&store, "stdio-window", None).unwrap();
        let mut replacement =
            Box::pin(desktop::Session::open(&store, &a.id, a.revision().unwrap()))
                .await
                .unwrap()
                .unwrap();
        let _lease = replacement.activate(&store, "stdio-window").unwrap();
        assert!(data(&first.call("read_records", next).await)["rows"].is_array());
        assert_eq!(
            data(&first.call("read_records", request(&a.id)).await)["rows"][0][0]["value"],
            "1"
        );
        desktop::disconnect(&store, "stdio-window", None).unwrap();
    }
    let first_scope = store.agent_scope_policy(&id, "connection", &a.id).unwrap();
    let mut first_settings = first_scope.settings.clone();
    first_settings.default_access = Access::Query;
    store
        .change_agent_scope_policy(
            &id,
            "connection",
            &a.id,
            &ScopePolicyUpdate {
                settings: first_settings,
                revision: first_scope.revision,
                follows_parent: false,
                parent_revision: first_scope.parent_revision,
                parent_scope_id: first_scope.parent_scope_id.clone(),
                target_revision: a.sql_revision.clone(),
            },
        )
        .unwrap();
    let mut policy = store.agent_policy().unwrap();
    policy.settings.default_access = Access::Structure;
    let impact = store
        .change_agent_policy(&policy.settings, policy.revision, false)
        .unwrap();
    assert!(impact.is_empty());
    store
        .change_agent_policy(&policy.settings, policy.revision, true)
        .unwrap();
    assert!(
        store
            .change_agent_policy(&policy.settings, policy.revision, true)
            .is_err()
    );
    support::allow_query_grants(&store);
    store
        .create_pairing(
            "test".into(),
            a.id.clone(),
            scope(),
            true,
            a.sql_revision.as_deref(),
            PairOptions {
                client: Some(id.clone()),
                generation: Some(generation()),
                intent: Some(uuid::Uuid::new_v4().to_string()),
                replace: Some(pair.grant.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    store
        .create_pairing(
            "test".into(),
            b.id.clone(),
            scope(),
            true,
            b.sql_revision.as_deref(),
            PairOptions {
                client: Some(id.clone()),
                generation: Some(generation()),
                intent: Some(uuid::Uuid::new_v4().to_string()),
                replace: Some(extra.grant.id.clone()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    data(&first.call("read_records", request(&b.id)).await);
    let mut next = request(&a.id);
    next["cursor"] = data(&second.call("read_records", request(&a.id)).await)["nextCursor"].clone();
    assert!(next["cursor"].is_string());
    let original_generation = generation();
    shared_visibility(&store, Some(Mode::None));
    assert_empty_scope(&mut first).await;
    business_error(&second.call("read_records", next.clone()).await);
    shared_visibility(&store, None);
    assert_eq!(generation(), original_generation);
    business_error(&second.call("read_records", next.clone()).await);
    next["cursor"] = data(&second.call("read_records", request(&a.id)).await)["nextCursor"].clone();
    assert!(next["cursor"].is_string());
    assert_eq!(
        data(&second.call("read_records", next.clone()).await)["rows"][0][0]["value"],
        "2"
    );
    let update = |expected| {
        store.create_pairing(
            "test".into(),
            b.id.clone(),
            scope(),
            true,
            b.sql_revision.as_deref(),
            PairOptions {
                client: Some(id.clone()),
                generation: Some(expected),
                replace: Some(extra.grant.id.clone()),
                ..Default::default()
            },
        )
    };
    let updated = update(original_generation).await.unwrap();
    assert!(updated.token.is_empty());
    assert_eq!(updated.grant.id, extra.grant.id);
    assert!(update(original_generation).await.is_err());
    rejected(&second.call("read_records", next).await);
    data(&first.call("read_records", request(&b.id)).await);
    let mut global = store.agent_policy().unwrap();
    global.settings.paused = true;
    assert_eq!(
        store
            .change_agent_policy(&global.settings, global.revision, true)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        store.agent_grants().unwrap().len(),
        2,
        "全局暂停只阻止访问，不应删除已保存的连接授权"
    );
    rejected(&first.call("list_connections", json!({})).await);
    global.settings.paused = false;
    store
        .change_agent_policy(
            &global.settings,
            store.agent_policy().unwrap().revision,
            true,
        )
        .unwrap();
    store
        .manage_agent_client(&id, generation(), ClientAction::Pause, None)
        .unwrap();
    rejected(&second.call("read_records", request(&a.id)).await);
    store
        .manage_agent_client(&id, generation(), ClientAction::Resume, None)
        .unwrap();
    data(&second.call("read_records", request(&a.id)).await);
    assert!(
        store
            .manage_agent_client(&id, generation(), ClientAction::Rotate, Some(1))
            .is_err()
    );
    pair.token = store
        .manage_agent_client(&id, generation(), ClientAction::Rotate, None)
        .unwrap()
        .unwrap();
    rejected(&first.call("list_connections", json!({})).await);
    rejected(&second.call("read_records", request(&a.id)).await);
    let (_child3, mut rotated) = start_client(&workspace, &pair).await;
    store.revoke_agent(&extra.grant.id).unwrap();
    assert_eq!(
        data(&rotated.call("list_connections", json!({})).await)["connections"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let mut hard = store.agent_policy().unwrap();
    hard.settings.ceiling = Access::Structure;
    store
        .change_agent_policy(&hard.settings, hard.revision, true)
        .unwrap();
    rejected(&rotated.call("read_records", request(&a.id)).await);
    rusqlite::Connection::open(&workspace)
        .unwrap()
        .execute(
            "UPDATE agent_credentials SET expires_at=unixepoch()-1 WHERE client=?",
            [&id],
        )
        .unwrap();
    rejected(&rotated.call("list_connections", json!({})).await);
    store
        .manage_agent_client(&id, generation(), ClientAction::Revoke, None)
        .unwrap();
    rejected(&rotated.call("list_connections", json!({})).await);
    assert!(store.agent_grants().unwrap().is_empty());
    assert!(store.agent_clients().unwrap().is_empty());
}

#[cfg(debug_assertions)]
#[tokio::test]
async fn endpoint_and_key_over_stdio() {
    use dbspoke_core::agent::policy::{
        Access, ClientAction, ConnectionRule, PairOptions, ScopePolicyUpdate,
    };
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("workspace.sqlite3")).unwrap();
    let intent = uuid::Uuid::new_v4().to_string();
    let key = store.issue_agent_key("分析", None, &intent).unwrap();
    assert!(store.issue_agent_key("分析", None, &intent).is_err());
    assert!(store.agent_grants().unwrap().is_empty());
    assert!(store.agent_client_for_key(&"0".repeat(64)).is_err());
    assert_eq!(store.agent_client_for_key(&key.token).unwrap(), key.id);
    let mut command = Command::new(
        std::env::var_os("DBSPOKE_TEST_PACKAGED_MCP")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_dbspoke-mcp").into()),
    );
    command.env("DBSPOKE_TEST_WORKSPACE_DIR", directory.path());
    let (_child, mut client) = connect_client(command, &key.token).await;
    assert_empty_scope(&mut client).await;
    let mut explicit = Command::new(
        std::env::var_os("DBSPOKE_TEST_PACKAGED_MCP")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_dbspoke-mcp").into()),
    );
    explicit
        .arg(directory.path().join("workspace.sqlite3"))
        .arg(&key.id);
    let (_explicit_child, mut by_id) = connect_client(explicit, &key.token).await;
    assert_empty_scope(&mut by_id).await;
    let [a, b] = client_databases(&store, directory.path(), false);
    let missing = uuid::Uuid::new_v4().to_string();
    for name in ["list_namespaces", "list_objects"] {
        let hidden = client.call(name, json!({"connection": b.id})).await;
        let absent = client.call(name, json!({"connection": missing})).await;
        assert_eq!(business_error(&hidden), business_error(&absent));
    }
    let generation = || store.agent_clients().unwrap()[0].generation;
    let grant = |level: Option<Access>,
                 revision: i64,
                 fields: Vec<ObjectGrant>,
                 replace: Option<String>| {
        let scope = store
            .agent_scope_policy(&key.id, "connection", &a.id)
            .unwrap();
        let mut settings = scope.settings.clone();
        settings.default_access = level.unwrap_or(settings.default_access);
        store.create_pairing(
            "分析".into(),
            a.id.clone(),
            fields,
            true,
            a.sql_revision.as_deref(),
            PairOptions {
                client: Some(key.id.clone()),
                generation: Some(generation()),
                replace,
                scope_policy: Some(ScopePolicyUpdate {
                    settings,
                    revision,
                    follows_parent: false,
                    parent_revision: scope.parent_revision,
                    parent_scope_id: scope.parent_scope_id,
                    target_revision: a.revision().map(str::to_owned),
                }),
                ..Default::default()
            },
        )
    };
    let original = store.agent_policy().unwrap();
    let original_scope = store
        .agent_scope_policy(&key.id, "connection", &a.id)
        .unwrap();
    let query = Some(Access::Query);
    let mut bad = item_scope();
    bad[0].fields.push("missing".into());
    assert!(
        grant(query, original_scope.revision, bad, None)
            .await
            .is_err()
    );
    assert_eq!(store.agent_policy().unwrap().revision, original.revision);
    let pair = grant(query, original_scope.revision, item_scope(), None)
        .await
        .unwrap();
    assert!(pair.token.is_empty());
    let request = |id: &str| json!({"connection":id,"object":"items","fields":["id"]});
    data(&client.call("read_records", request(&a.id)).await);
    rejected(&client.call("read_records", request(&b.id)).await);
    let rules = store.agent_policy().unwrap();
    assert_eq!(rules.settings.level(&b.id), Access::Structure);
    assert_eq!(rules.settings.level(&a.id), Access::Structure);
    let scoped = store
        .agent_scope_policy(&key.id, "connection", &a.id)
        .unwrap();
    assert_eq!(scoped.settings.default_access, Access::Query);
    assert!(
        grant(
            query,
            original_scope.revision,
            item_scope(),
            Some(pair.grant.id),
        )
        .await
        .is_err()
    );
    let denied = ConnectionRule {
        revision: rules.state_revision,
        access: Some(Access::Deny),
    };
    let change = |target: &str, apply| store.change_connection_rule(&a.id, target, &denied, apply);
    assert!(change(b.revision().unwrap(), true).is_err());
    assert_eq!(change(a.revision().unwrap(), false).unwrap().len(), 1);
    data(&client.call("read_records", request(&a.id)).await);
    change(a.revision().unwrap(), true).unwrap();
    assert!(change(a.revision().unwrap(), true).is_err());
    rejected(&client.call("read_records", request(&a.id)).await);
    store
        .change_connection_rule(
            &a.id,
            a.revision().unwrap(),
            &ConnectionRule {
                revision: store.agent_policy().unwrap().state_revision,
                access: None,
            },
            true,
        )
        .unwrap();
    assert!(store.agent_policy().unwrap().settings.overrides.is_empty());
    // 恢复全局规则不会重新创建被禁止动作撤销的对象授权。
    rejected(&client.call("read_records", request(&a.id)).await);
    let current_scope = store
        .agent_scope_policy(&key.id, "connection", &a.id)
        .unwrap();
    grant(
        Some(Access::Query),
        current_scope.revision,
        item_scope(),
        None,
    )
    .await
    .unwrap();
    data(&client.call("read_records", request(&a.id)).await);
    store
        .manage_agent_client(&key.id, generation(), ClientAction::Revoke, None)
        .unwrap();
    assert!(store.agent_client_for_key(&key.token).is_err());
}

async fn start_client(
    workspace: &std::path::Path,
    pairing: &Pairing,
) -> (tokio::process::Child, Client) {
    let binary = std::env::var_os("DBSPOKE_TEST_PACKAGED_MCP")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_dbspoke-mcp").into());
    let mut command = Command::new(binary);
    command.arg(workspace).arg(&pairing.grant.client);
    connect_client(command, &pairing.token).await
}

async fn connect_client(mut command: Command, token: &str) -> (tokio::process::Child, Client) {
    let mut child = command
        .env("DBSPOKE_AGENT_TOKEN", token)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut client = Client {
        input: child.stdin.take().unwrap(),
        output: BufReader::new(child.stdout.take().unwrap()),
        id: 0,
    };
    let initialized = client.request("initialize", json!({
        "protocolVersion":"2025-11-25", "capabilities":{}, "clientInfo":{"name":"dbspoke-test","version":"1"}
    })).await;
    assert!(initialized["result"].is_object(), "{initialized}");
    client
        .send(json!({"jsonrpc":"2.0", "method":"notifications/initialized"}))
        .await;
    (child, client)
}

#[tokio::test]
#[ignore = "requires an independent SQL Server fixture"]
async fn native_scope_sqlserver_over_stdio() {
    native_network_scope_over_stdio("SQLSERVER", Driver::Sqlserver, Some("dbo"), true).await;
}

#[tokio::test]
#[ignore = "requires the Go worker and an independent IRIS USER namespace"]
async fn native_scope_iris_over_stdio() {
    native_network_scope_over_stdio("IRIS", Driver::Iris, Some("SQLUser"), true).await;
}

#[tokio::test]
#[ignore = "requires the SQLI worker and an independent GBase 8s database with logging"]
async fn native_scope_gbase8s_over_stdio() {
    native_network_scope_over_stdio("GBASE8S", Driver::Gbase8s, None, true).await;
}

#[tokio::test]
#[ignore = "requires an independent KWDB time-series fixture"]
async fn native_scope_kwdb_over_stdio() {
    native_network_scope_over_stdio("KWDB", Driver::Kwdb, Some("public"), false).await;
}

#[tokio::test]
#[ignore = "requires an independent KWDB 3.1 relational database with role management privileges"]
async fn native_scope_kwdb_relational_over_stdio() {
    native_network_scope_over_stdio("KWDB_RELATIONAL", Driver::Kwdb, Some("public"), true).await;
}

#[tokio::test]
#[ignore = "requires an independent KingbaseES PostgreSQL-protocol fixture"]
async fn native_scope_kingbase_over_stdio() {
    native_network_scope_over_stdio("KINGBASE", Driver::Kingbase, Some("PUBLIC"), false).await;
}

#[tokio::test]
#[ignore = "requires the Go worker and an independent openGauss database"]
async fn native_scope_opengauss_over_stdio() {
    native_network_scope_over_stdio("OPENGAUSS", Driver::Opengauss, None, false).await;
}

#[tokio::test]
#[ignore = "requires the Go worker and an independent Vastbase database"]
async fn native_scope_vastbase_over_stdio() {
    native_network_scope_over_stdio("VASTBASE", Driver::Vastbase, None, false).await;
}

#[tokio::test]
#[ignore = "requires an independent QuestDB fixture"]
async fn native_scope_questdb_over_stdio() {
    native_network_scope_over_stdio("QUESTDB", Driver::Questdb, Some("public"), false).await;
}

#[tokio::test]
#[ignore = "requires an independent GreptimeDB MySQL fixture"]
async fn native_scope_greptimedb_over_stdio() {
    native_network_scope_over_stdio("GREPTIMEDB", Driver::Greptimedb, None, false).await;
}

#[tokio::test]
#[ignore = "requires the dbspoke_rt SphinxQL index in the verification guide"]
async fn restricts_sphinx_structure_over_stdio() {
    sphinx_structure("dbspoke_rt", "dbspoke_plain").await;
}

#[tokio::test]
#[ignore = "requires both the plain and RT SphinxQL indexes in the verification guide"]
async fn restricts_sphinx_plain_structure_over_stdio() {
    sphinx_structure("dbspoke_plain", "dbspoke_rt").await;
}

async fn sphinx_structure(index: &str, other_index: &str) {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let imported = parse_network_uri("sphinxql://127.0.0.1:39306").unwrap();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: format!("Sphinx {index}"),
                target: imported.target,
                read_only: true,
                password: None,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let scope = |query| ObjectGrant {
        name: index.into(),
        schema: Some("default".into()),
        fields: vec!["title".into()],
        query,
    };
    let pair = async |query, by_name| {
        store
            .pair_agent_with_binding(
                "Sphinx".into(),
                profile.id.clone(),
                vec![scope(query)],
                by_name,
            )
            .await
    };
    assert!(pair(false, false).await.is_err());
    assert!(pair(true, true).await.is_err());
    let pairing = pair(false, true).await.unwrap();
    let (mut child, mut client) = start_client(&workspace, &pairing).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["query"], false);
    let list = data(
        &client
            .call("list_objects", json!({"connection":profile.id}))
            .await,
    );
    assert_eq!(list["objects"].as_array().unwrap().len(), 1);
    assert_eq!(list["objects"][0]["name"], index);
    let object = json!({"connection":profile.id, "schema":"default", "object":index});
    let description = data(&client.call("describe_object", object.clone()).await);
    assert_eq!(description["fields"].as_array().unwrap().len(), 1);
    assert_eq!(description["fields"][0]["name"], "title");
    let mut other = object.clone();
    other["object"] = json!(other_index);
    rejected(&client.call("describe_object", other).await);
    let mut other = object.clone();
    other["schema"] = json!("another");
    rejected(&client.call("describe_object", other).await);
    let mut read = object.clone();
    read["fields"] = json!(["title"]);
    read["limit"] = json!(1);
    rejected(&client.call("read_records", read).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    rejected(&client.call("describe_object", object).await);
    drop(client);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires an independent YashanDB MySQL-mode fixture"]
async fn native_scope_yashandb_over_stdio() {
    native_network_scope_over_stdio("YASHANDB", Driver::Yashandb, None, false).await;
}

async fn native_network_scope_over_stdio(
    fixture: &str,
    driver: Driver,
    schema: Option<&str>,
    query: bool,
) {
    let uri =
        zeroize::Zeroizing::new(std::env::var(format!("DBSPOKE_TEST_{fixture}_URI")).unwrap());
    let imported = dbspoke_core::parse_network_dsn(&uri, Some(driver)).unwrap();
    let password = std::env::var(format!("DBSPOKE_TEST_{fixture}_PASSWORD"))
        .ok()
        .or(imported.password);
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    // 临时工作区在断言失败时也会销毁，先清理它在系统凭据库中的独立条目。
    struct Cleanup<'a>(&'a Store);
    impl Drop for Cleanup<'_> {
        fn drop(&mut self) {
            if let Ok(profiles) = self.0.list() {
                for profile in profiles {
                    let _ = self.0.delete(&profile.id);
                }
            }
        }
    }
    let _cleanup = Cleanup(&store);
    let target = imported.target;
    let schema = schema.unwrap_or(match driver {
        Driver::Gbase8s | Driver::Opengauss | Driver::Vastbase => &target.user,
        _ => &target.database,
    });
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: format!("{fixture} stdio fixture"),
                target: target.clone(),
                password,
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let run = async |sql: &str| {
        target
            .execute(
                profile.network_credentials().unwrap(),
                sql,
                false,
                Default::default(),
            )
            .await
    };
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    let qualified = if driver == Driver::Questdb {
        table.clone()
    } else {
        format!("{schema}.{table}")
    };
    let columns = match driver {
        Driver::Kwdb if !query => {
            "(ts TIMESTAMP NOT NULL, id INT4, note VARCHAR(40), hidden INT4) ATTRIBUTES (device VARCHAR NOT NULL) PRIMARY TAGS (device)"
        }
        Driver::Questdb => {
            "(ts TIMESTAMP, id INT, note VARCHAR, hidden INT) TIMESTAMP(ts) PARTITION BY DAY WAL"
        }
        Driver::Greptimedb => {
            "(ts TIMESTAMP(6) TIME INDEX, `id` INT, note STRING, hidden INT, PRIMARY KEY (`id`))"
        }
        Driver::Iris => {
            "(id INT NOT NULL PRIMARY KEY, note VARCHAR(40), hidden INT, derived INT COMPUTECODE { set {*} = {hidden} * 2 } CALCULATED)"
        }
        _ => "(id INT NOT NULL PRIMARY KEY, note VARCHAR(40), hidden INT)",
    };
    let report = run(&format!("CREATE TABLE {qualified} {columns}"))
        .await
        .unwrap();
    assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
    if query {
        for (id, note, hidden) in [(1, "O''Reilly", 7), (2, "skip", 8), (3, "O''Reilly", 9)] {
            let report = run(&format!(
                "INSERT INTO {qualified} (id, note, hidden) VALUES ({id}, '{note}', {hidden})"
            ))
            .await
            .unwrap();
            assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        }
    }

    let reader = if driver == Driver::Kwdb && query {
        let user = format!("reader_{table}");
        let report = run(&format!(
            "CREATE USER {user}; GRANT SELECT ON TABLE {qualified} TO {user}"
        ))
        .await
        .unwrap();
        assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        let mut reader_target = target.clone();
        reader_target.user = user;
        Some(
            store
                .save_network(
                    None,
                    NetworkInput {
                        name: "KWDB table reader".into(),
                        target: reader_target,
                        password: None,
                        ssh_secret: None,
                        read_only: true,
                    },
                )
                .await
                .unwrap(),
        )
    } else {
        None
    };
    let admin = &profile;
    let profile = reader.as_ref().unwrap_or(admin);
    if reader.is_some() {
        let target = profile.network.as_ref().unwrap();
        let schemas = target
            .schemas(profile.network_credentials().unwrap())
            .await
            .unwrap();
        assert!(
            schemas.iter().any(|visible| visible == schema),
            "{fixture}: schema for granted table is missing"
        );
        let objects = target
            .schema_objects(profile.network_credentials().unwrap(), Some(schema))
            .await
            .unwrap();
        assert!(
            objects.iter().any(|object| object.name == table),
            "{fixture}: granted table is missing"
        );
    }

    let grant = |query| ObjectGrant {
        name: table.clone(),
        schema: Some(schema.into()),
        fields: vec!["id".into(), "note".into()],
        query,
    };
    if driver == Driver::Iris {
        let columns = target
            .describe(profile.network_credentials().unwrap(), schema, &table)
            .await
            .unwrap();
        assert!(columns.iter().any(|column| column.name == "derived"));
        let mut generated = grant(true);
        generated.fields.push("derived".into());
        assert!(
            store
                .pair_agent_with_binding(
                    "Calculated field read".into(),
                    profile.id.clone(),
                    vec![generated],
                    true,
                )
                .await
                .is_err()
        );
    }
    let by_name = !matches!(
        driver,
        Driver::Opengauss | Driver::Vastbase | Driver::Kingbase
    );
    let error = store
        .pair_agent_with_binding(
            "Wrong binding".into(),
            profile.id.clone(),
            vec![grant(query)],
            !by_name,
        )
        .await
        .err()
        .unwrap();
    let expected = if by_name {
        "同名替换"
    } else {
        "无需按名称确认"
    };
    assert!(error.to_string().contains(expected), "{fixture}: {error}");
    if !query {
        assert!(
            store
                .pair_agent_with_binding(
                    "Unsupported reads".into(),
                    profile.id.clone(),
                    vec![grant(true)],
                    by_name,
                )
                .await
                .is_err()
        );
    }
    let pairing = store
        .pair_agent_with_binding(
            "Scoped access".into(),
            profile.id.clone(),
            vec![grant(query)],
            by_name,
        )
        .await
        .unwrap();
    let (mut child, mut client) = start_client(&workspace, &pairing).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["query"], query);
    let objects = data(
        &client
            .call("list_objects", json!({"connection": profile.id}))
            .await,
    );
    assert_eq!(objects["objects"].as_array().unwrap().len(), 1);
    assert_eq!(objects["objects"][0]["schema"], schema);
    assert_eq!(objects["objects"][0]["name"], table);
    let object = json!({"connection":profile.id,"schema":schema,"object":table});
    let described = data(&client.call("describe_object", object.clone()).await);
    let fields = described["fields"].as_array().unwrap();
    assert_eq!(fields.len(), 2);
    assert!(fields.iter().any(|field| field["name"] == "id"));
    assert!(fields.iter().any(|field| field["name"] == "note"));
    let mut foreign = object.clone();
    foreign["schema"] = json!("unpaired");
    rejected(&client.call("describe_object", foreign).await);
    let request = json!({"connection":profile.id,"schema":schema,"object":table,"fields":["id"],"limit":1,
        "equals":[{"field":"note","value":{"type":"text","value":"O'Reilly"}}],
        "sort":[{"field":"id","descending":true}]});
    if query {
        let first = data(&client.call("read_records", request.clone()).await);
        assert_eq!(first["rows"], json!([[{"type":"integer","value":"3"}]]));
        assert!(first["nextCursor"].is_string());
        let mut next = request.clone();
        next["cursor"] = first["nextCursor"].clone();
        let last = data(&client.call("read_records", next).await);
        assert_eq!(last["rows"], json!([[{"type":"integer","value":"1"}]]));
        assert!(last["nextCursor"].is_null());
        let mut hidden = request.clone();
        hidden["sort"] = json!([{"field":"hidden"}]);
        rejected(&client.call("read_records", hidden).await);
        let mut hidden = request.clone();
        hidden["fields"] = json!(["hidden"]);
        rejected(&client.call("read_records", hidden).await);
        let mut hidden = request.clone();
        hidden["equals"] = json!([{"field":"hidden","value":{"type":"integer","value":"7"}}]);
        rejected(&client.call("read_records", hidden).await);
    } else {
        rejected(&client.call("read_records", request.clone()).await);
    }
    if let Some(reader) = &reader {
        let user = &reader.network.as_ref().unwrap().user;
        let revoke = run(&format!("REVOKE SELECT ON TABLE {qualified} FROM {user}"))
            .await
            .unwrap();
        assert!(revoke.error.is_none(), "{fixture}: {:?}", revoke.error);
        rejected(&client.call("read_records", request.clone()).await);
        let regrant = run(&format!("GRANT SELECT ON TABLE {qualified} TO {user}"))
            .await
            .unwrap();
        assert!(regrant.error.is_none(), "{fixture}: {:?}", regrant.error);
        assert_eq!(
            data(&client.call("read_records", request.clone()).await)["rows"],
            json!([[{"type":"integer","value":"3"}]])
        );

        let add_column = format!("ALTER TABLE {qualified} ADD COLUMN extra INT");
        let (ddl, result) = tokio::join!(
            run(&add_column),
            client.call("read_records", request.clone())
        );
        let ddl = ddl.unwrap();
        assert!(ddl.error.is_none(), "{fixture}: {:?}", ddl.error);
        assert_eq!(
            data(&result)["rows"],
            json!([[{"type":"integer","value":"3"}]])
        );
        let mut extra = request.clone();
        extra["fields"] = json!(["extra"]);
        rejected(&client.call("read_records", extra).await);
        assert_eq!(
            data(&client.call("read_records", request.clone()).await)["rows"],
            json!([[{"type":"integer","value":"3"}]])
        );
    }
    if (driver == Driver::Kwdb && query) || matches!(driver, Driver::Yashandb | Driver::Greptimedb)
    {
        let report = run(&format!("DROP TABLE {qualified}")).await.unwrap();
        assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        rejected(&client.call("describe_object", object.clone()).await);
        let report = run(&format!("CREATE TABLE {qualified} {columns}"))
            .await
            .unwrap();
        assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        if let Some(reader) = &reader {
            let user = &reader.network.as_ref().unwrap().user;
            let report = run(&format!("GRANT SELECT ON TABLE {qualified} TO {user}"))
                .await
                .unwrap();
            assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        }
        let described = data(&client.call("describe_object", object).await);
        assert_eq!(described["fields"].as_array().unwrap().len(), 2);
        rejected(&client.call("read_records", request.clone()).await);
    }
    if driver == Driver::Iris {
        let report = run(&format!("DROP TABLE {qualified}")).await.unwrap();
        assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        let report = run(&format!(
            "CREATE TABLE {qualified} (id INT NOT NULL PRIMARY KEY, hidden INT, note VARCHAR(40) COMPUTECODE {{ set {{*}} = {{hidden}} }} CALCULATED)"
        ))
        .await
        .unwrap();
        assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        let report = run(&format!(
            "INSERT INTO {qualified} (id, hidden) VALUES (1, 7)"
        ))
        .await
        .unwrap();
        assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        rejected(&client.call("read_records", request.clone()).await);
        let mut generated = request.clone();
        generated["fields"] = json!(["note"]);
        generated["equals"] = json!([]);
        rejected(&client.call("read_records", generated).await);
        let mut physical = request.clone();
        physical["equals"] = json!([]);
        assert_eq!(
            data(&client.call("read_records", physical).await)["rows"],
            json!([[{"type":"integer","value":"1"}]])
        );
    }
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert_revoked(&mut client, &profile.id).await;
    rejected(&client.call("read_records", request).await);
    drop(client);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
    let report = run(&format!("DROP TABLE {qualified}")).await.unwrap();
    assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
    if let Some(reader) = reader {
        let user = &reader.network.as_ref().unwrap().user;
        let report = run(&format!("DROP USER {user}")).await.unwrap();
        assert!(report.error.is_none(), "{fixture}: {:?}", report.error);
        store.delete(&reader.id).unwrap();
    }
    store.delete(&admin.id).unwrap();
}

#[tokio::test]
#[ignore = "requires the six isolated search and vector fixtures in the verification guide"]
async fn restricts_search_collections_over_stdio() {
    check_search_collections(None).await;
}

#[tokio::test]
#[ignore = "requires one isolated fixture selected by DBSPOKE_TEST_SEARCH_ENGINE"]
async fn restricts_single_search_collection_over_stdio() {
    use dbspoke_core::meilisearch::SearchEngine;

    let name = std::env::var("DBSPOKE_TEST_SEARCH_ENGINE").expect("请指定一个搜索夹具");
    let engine: SearchEngine = serde_json::from_value(json!(name)).expect("无法识别搜索夹具");
    check_search_collections(Some(engine)).await;
}

async fn check_search_collections(selected: Option<dbspoke_core::meilisearch::SearchEngine>) {
    use dbspoke_core::{
        SearchInput,
        meilisearch::{SearchEngine, Target},
    };

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let mut checked = 0;
    for (engine, port, name, field, key, by_name, query) in [
        (
            SearchEngine::Elasticsearch,
            39200,
            "dbspoke_batch",
            "visible",
            None,
            false,
            false,
        ),
        (
            SearchEngine::Opensearch,
            39201,
            "dbspoke_batch",
            "visible",
            None,
            false,
            false,
        ),
        (
            SearchEngine::Typesense,
            38108,
            "dbspoke_batch",
            "visible",
            Some("dbspoke-fixture-only"),
            true,
            false,
        ),
        (
            SearchEngine::Chroma,
            38000,
            "dbspoke_batch",
            "id",
            None,
            false,
            true,
        ),
        (
            SearchEngine::Milvus,
            39530,
            "dbspoke_batch",
            "id",
            None,
            false,
            false,
        ),
        (
            SearchEngine::Weaviate,
            38081,
            "DbspokeBatch",
            "visible",
            None,
            true,
            false,
        ),
    ] {
        if selected.is_some_and(|wanted| wanted != engine) {
            continue;
        }
        let profile = store
            .save_search(
                None,
                SearchInput {
                    name: format!("{engine:?}"),
                    read_only: true,
                    api_key: key.map(str::to_owned),
                    target: Target {
                        engine,
                        endpoint: format!("http://127.0.0.1:{port}"),
                        namespace: String::new(),
                        database: String::new(),
                        user: String::new(),
                        ca_file: None,
                    },
                },
            )
            .await
            .unwrap_or_else(|error| panic!("{engine:?} fixture: {error}"));
        let scope = |query| {
            vec![ObjectGrant {
                schema: None,
                name: name.into(),
                fields: vec![field.into()],
                query,
            }]
        };
        if by_name {
            assert!(
                store
                    .pair_agent_with_binding("拒绝".into(), profile.id.clone(), scope(false), false)
                    .await
                    .is_err()
            );
        }
        if !query {
            assert!(
                store
                    .pair_agent_with_binding(
                        "拒绝".into(),
                        profile.id.clone(),
                        scope(true),
                        by_name
                    )
                    .await
                    .is_err()
            );
        }
        let pairing = store
            .pair_agent_with_binding("测试".into(), profile.id.clone(), scope(query), by_name)
            .await
            .unwrap_or_else(|error| panic!("{engine:?} pairing: {error}"));
        let (_child, mut client) = start_client(&workspace, &pairing).await;
        let listed = data(
            &client
                .call("list_objects", json!({"connection":profile.id}))
                .await,
        );
        assert_eq!(listed["objects"].as_array().unwrap().len(), 1, "{engine:?}");
        assert_eq!(listed["objects"][0]["name"], name);
        let columns = data(
            &client
                .call(
                    "describe_object",
                    json!({"connection":profile.id,"object":name}),
                )
                .await,
        );
        assert_eq!(columns["fields"].as_array().unwrap().len(), 1);
        assert_eq!(columns["fields"][0]["name"], field);
        let request = json!({"connection":profile.id,"object":name,"fields":[field],"limit":2});
        let result = client.call("read_records", request.clone()).await;
        if query {
            let first = data(&result);
            assert_eq!(first["rows"].as_array().unwrap().len(), 2);
            let mut next = request.clone();
            next["cursor"] = first["nextCursor"].clone();
            assert!(next["cursor"].is_string());
            let last = data(&client.call("read_records", next).await);
            assert_eq!(last["rows"].as_array().unwrap().len(), 1);
            assert!(last["nextCursor"].is_null());
            let mut forbidden = request.clone();
            forbidden["fields"] = json!(["metadata"]);
            rejected(&client.call("read_records", forbidden).await);
            let mut filter = request;
            filter["equals"] = json!([{"field":"id","value":{"type":"text","value":"fixture-b"}}]);
            let filtered = data(&client.call("read_records", filter).await);
            assert_eq!(filtered["rows"].as_array().unwrap().len(), 1);
        } else {
            rejected(&result);
        }
        store.revoke_agent(&pairing.grant.id).unwrap();
        rejected(
            &client
                .call("list_objects", json!({"connection":profile.id}))
                .await,
        );
        store.delete(&profile.id).unwrap();
        checked += 1;
        eprintln!("已核对 {engine:?} 的结构、读取范围和撤销");
    }
    assert_eq!(checked, if selected.is_some() { 1 } else { 6 });
}

#[tokio::test]
#[ignore = "requires a Qdrant 1.15 fixture with a dbspoke_batch collection"]
async fn restricts_qdrant_structure_over_stdio() {
    use dbspoke_core::{
        SearchInput,
        meilisearch::{SearchEngine, Target},
    };

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "Qdrant stdio fixture".into(),
                read_only: true,
                target: Target {
                    engine: SearchEngine::Qdrant,
                    endpoint: "http://127.0.0.1:36333".into(),
                    namespace: String::new(),
                    database: String::new(),
                    user: String::new(),
                    ca_file: None,
                },
                api_key: None,
            },
        )
        .await
        .unwrap();
    let object = ObjectGrant {
        schema: None,
        name: "dbspoke_batch".into(),
        fields: vec!["id".into()],
        query: false,
    };
    assert!(
        store
            .pair_agent("拒绝".into(), profile.id.clone(), vec![object.clone()])
            .await
            .is_err()
    );
    assert!(
        store
            .pair_agent_with_binding(
                "拒绝 Qdrant 查询".into(),
                profile.id.clone(),
                vec![ObjectGrant {
                    schema: None,
                    name: "dbspoke_batch".into(),
                    fields: vec!["id".into()],
                    query: true,
                }],
                true,
            )
            .await
            .is_err()
    );
    let pairing = store
        .pair_agent_with_binding(
            "Qdrant 结构授权".into(),
            profile.id.clone(),
            vec![object],
            true,
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let listed = data(
        &client
            .call("list_objects", json!({"connection":profile.id}))
            .await,
    );
    assert_eq!(listed["objects"].as_array().unwrap().len(), 1);
    let structure = data(
        &client
            .call(
                "describe_object",
                json!({"connection":profile.id,"object":"dbspoke_batch"}),
            )
            .await,
    );
    assert_eq!(structure["fields"].as_array().unwrap().len(), 1);
    assert_eq!(structure["fields"][0]["name"], "id");
    rejected(
        &client
            .call(
                "read_records",
                json!({"connection":profile.id,"object":"dbspoke_batch","fields":["id"]}),
            )
            .await,
    );
    store.revoke_agent(&pairing.grant.id).unwrap();
    rejected(
        &client
            .call("list_objects", json!({"connection":profile.id}))
            .await,
    );
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires the authenticated MongoDB fixture in the verification guide"]
async fn reads_mongodb_collection_over_stdio() {
    use dbspoke_core::{
        SearchInput,
        meilisearch::{SearchEngine, Target},
    };

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "MongoDB fixture".into(),
                read_only: true,
                target: Target {
                    endpoint: "mongodb://127.0.0.1:37017".into(),
                    engine: SearchEngine::Mongodb,
                    namespace: String::new(),
                    database: "dbspoke_agent".into(),
                    user: "dbspoke-reader".into(),
                    ca_file: None,
                },
                api_key: Some("dbspoke-fixture-only".into()),
            },
        )
        .await
        .unwrap();
    let pairing = store
        .pair_agent(
            "MongoDB".into(),
            profile.id.clone(),
            vec![ObjectGrant {
                schema: None,
                name: "records".into(),
                fields: vec!["visible".into()],
                query: true,
            }],
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let list = json!({"connection":profile.id});
    let objects = data(&client.call("list_objects", list.clone()).await);
    assert_eq!(objects["objects"].as_array().unwrap().len(), 1);
    assert_eq!(objects["objects"][0]["name"], "records");
    assert_eq!(objects["objects"][0]["kind"], "collection");
    let mut request = json!({"connection":profile.id, "object":"records", "fields":["visible"], "limit":1,
        "equals":[{"field":"visible","value":{"type":"text","value":"alpha"}}]});
    let first = data(&client.call("read_records", request.clone()).await);
    assert_eq!(first["rows"], json!([[{"type":"text","value":"alpha"}]]));
    assert!(first["nextCursor"].is_string());
    request["cursor"] = first["nextCursor"].clone();
    let last = data(&client.call("read_records", request.clone()).await);
    assert_eq!(last["rows"], first["rows"]);
    assert!(last["nextCursor"].is_null());
    request.as_object_mut().unwrap().remove("cursor");
    request["equals"] = json!([{"field":"private","value":{"type":"text","value":"one"}}]);
    rejected(&client.call("read_records", request).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    rejected(&client.call("list_objects", list).await);
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires a disposable writable ZooKeeper ensemble with an open root"]
async fn reads_zookeeper_with_stalled_seeds_over_stdio() {
    use dbspoke_core::{
        SearchInput,
        meilisearch::{SearchClient, SearchEngine, import_uri},
    };
    use tokio::net::TcpListener;

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let uri = std::env::var("DBSPOKE_TEST_ZOOKEEPER_SEEDS").unwrap();
    let mut target = import_uri(&uri, SearchEngine::Zookeeper).unwrap().target;
    let writer = SearchClient::new(&target, String::new().into(), false).unwrap();
    // 两个回环端口能完成 TCP 建连，但整个用例都不回应 ZooKeeper 握手。
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let live = target.endpoint.strip_prefix("zookeeper://").unwrap();
    target.endpoint = format!(
        "zookeeper://{},{},{live}",
        first.local_addr().unwrap(),
        second.local_addr().unwrap()
    );
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "ZooKeeper handshake".into(),
                target,
                read_only: true,
                api_key: None,
            },
        )
        .await
        .unwrap();
    let path = format!("/dbspoke_{}", uuid::Uuid::new_v4().simple());
    let node = json!({"path":path,"value":{"encoding":"hex","value":"00ff"}});
    writer
        .edit_sync_document("/", None, Some(node.clone()))
        .await
        .unwrap();
    let original = writer.document("/", &path).await.unwrap();
    let pairing = store
        .pair_agent(
            "ZooKeeper".into(),
            profile.id.clone(),
            vec![ObjectGrant {
                schema: None,
                name: path.clone(),
                fields: vec!["value".into()],
                query: true,
            }],
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let request = json!({"connection":profile.id,"object":path,"fields":["value"]});
    for _ in 0..3 {
        let page = data(&client.call("read_records", request.clone()).await);
        assert_eq!(page["rows"], json!([[{"type":"blob","value":"0x00ff"}]]));
    }
    let mut hidden = request.clone();
    hidden["fields"] = json!(["path"]);
    let denied = client.call("read_records", hidden).await;
    assert_eq!(
        business_error(&denied)["message"],
        "此请求超出 Agent 授权范围或授权已撤销"
    );
    writer
        .edit_sync_document("/", Some(&original), None)
        .await
        .unwrap();
    writer
        .edit_sync_document("/", None, Some(node))
        .await
        .unwrap();
    let replaced = client.call("read_records", request).await;
    assert_eq!(
        business_error(&replaced)["message"],
        business_error(&denied)["message"]
    );
    let objects = data(
        &client
            .call("list_objects", json!({"connection":profile.id}))
            .await,
    );
    assert_eq!(objects["objects"], json!([]));
    let current = writer.document("/", &path).await.unwrap();
    assert_ne!(original["czxid"], current["czxid"]);
    writer
        .edit_sync_document("/", Some(&current), None)
        .await
        .unwrap();
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires the authenticated etcd and ZooKeeper fixtures in the verification guide"]
async fn restricts_exact_coordination_objects_over_stdio() {
    use dbspoke_core::{
        SearchInput,
        meilisearch::{SearchClient, SearchEngine, Target},
    };

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    for (engine, endpoint, namespace, name, hidden, kind, owner, password, container) in [
        (
            SearchEngine::Etcd,
            "http://127.0.0.1:32379",
            "dbspoke-agent/",
            "dbspoke-agent/seed",
            "dbspoke-other/seed",
            "key",
            "root",
            "dbspoke-fixture-root",
            "键空间",
        ),
        (
            SearchEngine::Zookeeper,
            "zookeeper://127.0.0.1:32181",
            "/dbspoke-agent",
            "/dbspoke-agent/seed",
            "/dbspoke-agent/hidden",
            "node",
            "dbspoke-owner",
            "dbspoke-fixture-owner",
            "/dbspoke-agent",
        ),
    ] {
        let target = |user: &str| Target {
            endpoint: endpoint.into(),
            engine,
            user: user.into(),
            namespace: namespace.into(),
            database: String::new(),
            ca_file: None,
        };
        let profile = store
            .save_search(
                None,
                SearchInput {
                    name: format!("{engine:?} reader"),
                    read_only: true,
                    target: target("dbspoke-reader"),
                    api_key: Some("dbspoke-fixture-only".into()),
                },
            )
            .await
            .unwrap();
        let writer = SearchClient::new(&target(owner), password.to_owned().into(), false).unwrap();
        let projection = |name: &str, query| {
            vec![ObjectGrant {
                schema: None,
                name: name.into(),
                fields: vec!["value".into()],
                query,
            }]
        };
        assert!(
            store
                .pair_agent(
                    "Denied".into(),
                    profile.id.clone(),
                    projection(hidden, false)
                )
                .await
                .is_err()
        );
        assert!(
            store
                .pair_agent_with_binding(
                    "Denied".into(),
                    profile.id.clone(),
                    projection(name, true),
                    true
                )
                .await
                .is_err()
        );
        let structure = store
            .pair_agent(
                "Structure".into(),
                profile.id.clone(),
                projection(name, false),
            )
            .await
            .unwrap();
        let pairing = store
            .pair_agent("Read".into(), profile.id.clone(), projection(name, true))
            .await
            .unwrap();
        let (_child, mut client) = start_client(&workspace, &pairing).await;
        let (_structure_child, mut structure_client) = start_client(&workspace, &structure).await;
        let request = json!({"connection":profile.id,"object":name,"fields":["value"]});
        let describe = json!({"connection":profile.id,"object":name});
        let objects = json!({"connection":profile.id});
        rejected(&structure_client.call("read_records", request.clone()).await);
        let listed = data(&client.call("list_objects", objects.clone()).await);
        assert_eq!(listed["objects"].as_array().unwrap().len(), 1);
        assert_eq!(listed["objects"][0]["name"], name);
        assert_eq!(listed["objects"][0]["kind"], kind);
        let described = data(&client.call("describe_object", describe.clone()).await);
        assert_eq!(
            described["fields"],
            json!([{"name":"value","declaredType":"字节"}])
        );
        let initial = data(&client.call("read_records", request.clone()).await);
        assert_eq!(initial["rows"].as_array().unwrap().len(), 1);
        assert!(initial["nextCursor"].is_null());
        let mut forged = request.clone();
        forged["object"] = json!(hidden);
        rejected(&client.call("read_records", forged).await);
        let mut forbidden = request.clone();
        forbidden["fields"] = json!([if kind == "key" { "key" } else { "path" }]);
        rejected(&client.call("read_records", forbidden).await);
        let mut sorted = request.clone();
        sorted["sort"] = json!([{"field":"value"}]);
        rejected(&client.call("read_records", sorted).await);

        let original = writer.document(container, name).await.unwrap();
        let mut updated = original.clone();
        updated["value"] = json!({"encoding":"hex","value":"00ff"});
        writer
            .edit_sync_document(container, Some(&original), Some(updated))
            .await
            .unwrap();
        let binary = data(&client.call("read_records", request.clone()).await);
        assert_eq!(binary["rows"], json!([[{"type":"blob","value":"0x00ff"}]]));
        store.revoke_agent(&structure.grant.id).unwrap();
        rejected(&structure_client.call("list_objects", objects.clone()).await);

        let replacement_name = format!("{name}-{}", uuid::Uuid::new_v4());
        let mut replacement = original.clone();
        if kind == "key" {
            replacement["key"] = json!({"encoding":"utf8","value":replacement_name});
        } else {
            replacement["path"] = json!(replacement_name);
        }
        writer
            .edit_sync_document(container, None, Some(replacement.clone()))
            .await
            .unwrap();
        // Use a disposable object so the reader's fixture ACL survives the replacement check.
        let writer_profile = store
            .save_search(
                None,
                SearchInput {
                    name: format!("{engine:?} owner"),
                    read_only: false,
                    target: target(owner),
                    api_key: Some(password.into()),
                },
            )
            .await
            .unwrap();
        let owner_pair = store
            .pair_agent(
                "Original".into(),
                writer_profile.id.clone(),
                projection(&replacement_name, true),
            )
            .await
            .unwrap();
        let (_owner_child, mut owner_client) = start_client(&workspace, &owner_pair).await;
        let owner_request =
            json!({"connection":writer_profile.id,"object":replacement_name,"fields":["value"]});
        assert_eq!(
            data(
                &owner_client
                    .call("read_records", owner_request.clone())
                    .await
            )["rows"],
            initial["rows"]
        );
        let current = writer.document(container, &replacement_name).await.unwrap();
        writer
            .edit_sync_document(container, Some(&current), None)
            .await
            .unwrap();
        writer
            .edit_sync_document(container, None, Some(replacement))
            .await
            .unwrap();
        rejected(&owner_client.call("read_records", owner_request).await);
        assert_eq!(
            data(
                &owner_client
                    .call("list_objects", json!({"connection":writer_profile.id}))
                    .await
            )["objects"],
            json!([])
        );
        rejected(
            &owner_client
                .call(
                    "describe_object",
                    json!({"connection":writer_profile.id,"object":replacement_name}),
                )
                .await,
        );
        let current = writer.document(container, &replacement_name).await.unwrap();
        writer
            .edit_sync_document(container, Some(&current), None)
            .await
            .unwrap();
        let current = writer.document(container, name).await.unwrap();
        writer
            .edit_sync_document(container, Some(&current), Some(original))
            .await
            .unwrap();
        store.delete(&profile.id).unwrap();
        store.delete(&writer_profile.id).unwrap();
    }
}

#[tokio::test]
#[ignore = "requires independent Kafka, RabbitMQ, MQTT, Pulsar and RocketMQ fixtures"]
async fn restricts_message_structure_over_stdio() {
    use dbspoke_core::{
        SearchInput,
        meilisearch::{SearchEngine, Target},
    };

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let rocket_topic = std::env::var("DBSPOKE_TEST_ROCKETMQ_TOPIC").unwrap();
    let rocket_endpoint = std::env::var("DBSPOKE_TEST_ROCKETMQ_ENDPOINT")
        .unwrap_or_else(|_| "rocketmq://127.0.0.1:9876".into());
    let pulsar_topic = std::env::var("DBSPOKE_TEST_PULSAR_TOPIC").unwrap();
    let kafka_topic = std::env::var("DBSPOKE_TEST_KAFKA_TOPIC").unwrap();
    let fixtures = [
        (
            SearchEngine::Kafka,
            "kafka://127.0.0.1:39092",
            "",
            "",
            kafka_topic.as_str(),
            "topic",
            "partition",
            "topic",
            true,
        ),
        (
            SearchEngine::Pulsar,
            "pulsar://127.0.0.1:6650",
            "http://127.0.0.1:38080",
            "public/default",
            pulsar_topic.as_str(),
            "topic",
            "messageId",
            "topic",
            true,
        ),
        (
            SearchEngine::Rocketmq,
            rocket_endpoint.as_str(),
            "",
            "dbspoke-batch-inspect",
            rocket_topic.as_str(),
            "topic",
            "offset",
            "topic",
            true,
        ),
        (
            SearchEngine::Mqtt,
            "mqtt://127.0.0.1:31883",
            "",
            "dbspoke/fixture",
            "订阅主题",
            "subscription",
            "qos",
            "topic",
            false,
        ),
        (
            SearchEngine::Rabbitmq,
            "http://127.0.0.1:35672",
            "",
            "/",
            "队列",
            "collection",
            "durable",
            "name",
            false,
        ),
    ];
    for (engine, endpoint, database, namespace, topic, kind, field, omitted, by_name) in fixtures {
        let rabbit = engine == SearchEngine::Rabbitmq;
        let profile = store
            .save_search(
                None,
                SearchInput {
                    name: format!("{engine:?} fixture"),
                    read_only: true,
                    target: Target {
                        engine,
                        endpoint: endpoint.into(),
                        namespace: namespace.into(),
                        database: database.into(),
                        user: if rabbit {
                            "dbspoke".into()
                        } else {
                            String::new()
                        },
                        ca_file: None,
                    },
                    api_key: if rabbit {
                        Some(std::env::var("DBSPOKE_TEST_RABBITMQ_PASSWORD").unwrap())
                    } else {
                        None
                    },
                },
            )
            .await
            .unwrap_or_else(|error| panic!("{engine:?}: {error}"));
        let scope = |name: &str, field: &str, query| ObjectGrant {
            name: name.into(),
            schema: None,
            fields: vec![field.into()],
            query,
        };
        for (requested, confirmation) in [
            (scope(topic, field, true), by_name),
            (scope(topic, "unknown_field", false), by_name),
            (scope("dbspoke_not_in_catalog", field, false), by_name),
            (scope(topic, field, false), !by_name),
        ] {
            assert!(
                store
                    .pair_agent_with_binding(
                        "Rejected".into(),
                        profile.id.clone(),
                        vec![requested],
                        confirmation
                    )
                    .await
                    .is_err()
            );
        }
        let pairing = store
            .pair_agent_with_binding(
                "Message structure".into(),
                profile.id.clone(),
                vec![scope(topic, field, false)],
                by_name,
            )
            .await
            .unwrap();
        let (_child, mut client) = start_client(&workspace, &pairing).await;
        let connections = data(&client.call("list_connections", json!({})).await);
        assert_eq!(connections["connections"][0]["query"], false);
        let objects = data(
            &client
                .call("list_objects", json!({"connection":profile.id}))
                .await,
        );
        assert_eq!(
            objects["objects"],
            json!([{"name":topic,"kind":kind,"schema":null}])
        );
        let object = json!({"connection":profile.id, "object":topic});
        let description = data(&client.call("describe_object", object.clone()).await);
        assert_eq!(description["fields"].as_array().unwrap().len(), 1);
        assert_eq!(description["fields"][0]["name"], field);
        rejected(
            &client
                .call(
                    "describe_object",
                    json!({"connection":profile.id,"object":"other"}),
                )
                .await,
        );
        let mut read = object.clone();
        for projected in [field, omitted] {
            read["fields"] = json!([projected]);
            rejected(&client.call("read_records", read.clone()).await);
        }
        store.revoke_agent(&pairing.grant.id).unwrap();
        rejected(&client.call("describe_object", object).await);
        store.delete(&profile.id).unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a standalone Nacos 2.5 HTTP fixture"]
async fn restricts_nacos_structure_over_stdio() {
    use dbspoke_core::{
        SearchInput,
        meilisearch::{SearchEngine, import_uri},
    };

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let imported = import_uri(
        "http://127.0.0.1:38848/nacos?version=2",
        SearchEngine::Nacos,
    )
    .unwrap();
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "Nacos stdio fixture".into(),
                read_only: true,
                target: imported.target,
                api_key: imported.api_key,
            },
        )
        .await
        .unwrap();
    let grant = ObjectGrant {
        schema: None,
        name: "public".into(),
        fields: vec!["dataId".into()],
        query: false,
    };
    let pairing = store
        .pair_agent_with_binding(
            "Nacos structure".into(),
            profile.id.clone(),
            vec![grant],
            true,
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["driver"], "nacos");
    assert_eq!(connections["connections"][0]["query"], false);
    let objects = data(
        &client
            .call("list_objects", json!({"connection":profile.id}))
            .await,
    );
    assert_eq!(objects["objects"].as_array().unwrap().len(), 1);
    assert_eq!(objects["objects"][0]["name"], "public");
    assert_eq!(objects["objects"][0]["kind"], "namespace");
    let object = json!({"connection":profile.id,"object":"public"});
    let fields = data(&client.call("describe_object", object.clone()).await);
    assert_eq!(fields["fields"].as_array().unwrap().len(), 1);
    assert_eq!(fields["fields"][0]["name"], "dataId");
    let mut forbidden = object.clone();
    forbidden["schema"] = json!("public");
    rejected(&client.call("describe_object", forbidden).await);
    let mut read = object;
    read["fields"] = json!(["dataId"]);
    rejected(&client.call("read_records", read).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert_revoked(&mut client, &profile.id).await;
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires an independent DM8 schema with permission to create tables"]
async fn restricts_dameng_structure_over_stdio() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let uri = zeroize::Zeroizing::new(std::env::var("DBSPOKE_TEST_DAMENG_URI").unwrap());
    let imported = dbspoke_core::parse_network_dsn(&uri, Some(Driver::Dameng)).unwrap();
    let target = imported.target;
    let schema = target.database.clone();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "DM8 stdio fixture".into(),
                read_only: false,
                target: target.clone(),
                password: std::env::var("DBSPOKE_TEST_DAMENG_PASSWORD")
                    .ok()
                    .or(imported.password),
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let table = format!("DBS_{}", uuid::Uuid::new_v4().simple()).to_uppercase();
    let execute = async |sql: &str| {
        target
            .execute(
                profile.network_credentials().unwrap(),
                sql,
                false,
                Default::default(),
            )
            .await
    };
    let setup = format!("CREATE TABLE {table} (ID INT PRIMARY KEY, PRIVATE_NOTE VARCHAR(40))");
    assert!(execute(&setup).await.unwrap().error.is_none());
    let scope = |query| ObjectGrant {
        name: table.clone(),
        schema: Some(schema.clone()),
        fields: vec!["ID".into()],
        query,
    };
    assert!(
        store
            .pair_agent("DM8 query".into(), profile.id.clone(), vec![scope(true)])
            .await
            .is_err()
    );
    let pairing = store
        .pair_agent_with_binding(
            "DM8 structure".into(),
            profile.id.clone(),
            vec![scope(false)],
            true,
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["driver"], "dameng");
    assert_eq!(connections["connections"][0]["query"], false);
    let objects = data(
        &client
            .call("list_objects", json!({"connection":profile.id}))
            .await,
    );
    assert_eq!(
        objects["objects"],
        json!([{"name":table,"schema":schema,"kind":"table"}])
    );
    let object = json!({"connection":profile.id,"schema":schema,"object":table});
    let described = data(&client.call("describe_object", object.clone()).await);
    assert_eq!(described["fields"].as_array().unwrap().len(), 1);
    assert_eq!(described["fields"][0]["name"], "ID");
    let mut read = object;
    read["fields"] = json!(["ID"]);
    rejected(&client.call("read_records", read.clone()).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert_revoked(&mut client, &profile.id).await;
    for id in [2, 1] {
        let insert = format!("INSERT INTO {table} VALUES ({id}, 'fixture')");
        assert!(execute(&insert).await.unwrap().error.is_none());
    }
    let pairing = store
        .pair_agent_with_binding(
            "DM8 records".into(),
            profile.id.clone(),
            vec![scope(true)],
            true,
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    read["limit"] = json!(1);
    let first = data(&client.call("read_records", read.clone()).await);
    assert_eq!(first["rows"][0][0]["value"], "1");
    let mut next = read.clone();
    next["cursor"] = first["nextCursor"].clone();
    assert!(next["cursor"].is_string());
    let second = data(&client.call("read_records", next).await);
    assert_eq!(second["rows"][0][0]["value"], "2");
    let mut filtered = read.clone();
    filtered["equals"] = json!([{"field":"ID","value":{"type":"integer","value":"2"}}]);
    let match_page = data(&client.call("read_records", filtered.clone()).await);
    assert_eq!(match_page["rows"], second["rows"]);
    filtered["equals"] =
        json!([{"field":"PRIVATE_NOTE","value":{"type":"text","value":"fixture"}}]);
    rejected(&client.call("read_records", filtered).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    rejected(&client.call("read_records", read).await);
    let cleanup = format!("DROP TABLE {table}");
    assert!(execute(&cleanup).await.unwrap().error.is_none());
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires a dedicated Oracle fixture and Thin worker"]
async fn reads_oracle_records_over_stdio() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let target = parse_network_uri("oracle://dbspoke@127.0.0.1:31521/FREEPDB1?sslmode=disable")
        .unwrap()
        .target;
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "Oracle stdio fixture".into(),
                read_only: false,
                target: target.clone(),
                password: Some(std::env::var("DBSPOKE_ORACLE_PASSWORD").unwrap()),
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let table = format!("DBS_{}", uuid::Uuid::new_v4().simple()).to_uppercase();
    let execute = |sql| {
        target.execute(
            profile.network_credentials().unwrap(),
            sql,
            false,
            Default::default(),
        )
    };
    let setup = format!(
        "CREATE TABLE {table} (ID NUMBER PRIMARY KEY, NOTE VARCHAR2(40)); INSERT INTO {table} VALUES (1, 'one'); INSERT INTO {table} VALUES (2, 'two'); COMMIT"
    );
    assert!(execute(&setup).await.unwrap().error.is_none());
    let scope = ObjectGrant {
        name: table.clone(),
        schema: Some("DBSPOKE".into()),
        fields: vec!["ID".into()],
        query: true,
    };
    let pairing = store
        .pair_agent("Oracle fixture".into(), profile.id.clone(), vec![scope])
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["driver"], "oracle");
    let mut request = json!({"connection":profile.id,"schema":"DBSPOKE","object":table,"fields":["ID"],"limit":1});
    let first = data(&client.call("read_records", request.clone()).await);
    assert_eq!(first["rows"][0][0]["value"], "1");
    request["cursor"] = first["nextCursor"].clone();
    let second = data(&client.call("read_records", request.clone()).await);
    assert_eq!(second["rows"][0][0]["value"], "2");
    assert!(second["nextCursor"].is_null());
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert_revoked(&mut client, &profile.id).await;
    let cleanup = format!("DROP TABLE {table} PURGE");
    assert!(execute(&cleanup).await.unwrap().error.is_none());
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
async fn restricts_duckdb_structure_over_stdio() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let path = directory.path().join("结构测试.duckdb");
    duck::initialize_file(&path).unwrap();
    let profile = store
        .save(
            None,
            ProfileInput {
                name: "DuckDB structure".into(),
                path: path.to_str().unwrap().into(),
                read_only: false,
                file_driver: FileDriver::Duckdb,
            },
        )
        .unwrap();
    let mut writer = duck::Session::open(&profile).unwrap();
    let result = writer
        .execute(
            "CREATE SCHEMA allowed; CREATE SCHEMA hidden;
         CREATE TABLE allowed.items (id INT PRIMARY KEY, private_note VARCHAR);
         INSERT INTO allowed.items VALUES (1, 'one'), (2, 'two');
         CREATE TABLE hidden.items (secret VARCHAR);",
            Default::default(),
            &mut |_, _, _| {},
        )
        .unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    drop(writer);

    let scope = |schema: Option<&str>, fields: &[&str], query| ObjectGrant {
        name: "items".into(),
        schema: schema.map(str::to_owned),
        fields: fields.iter().map(|field| (*field).into()).collect(),
        query,
    };
    for rejected in [
        scope(None, &["id"], false),
        scope(Some("allowed"), &["missing"], false),
        scope(Some("allowed"), &["id"], true),
    ] {
        assert!(
            store
                .pair_agent("invalid".into(), profile.id.clone(), vec![rejected])
                .await
                .is_err()
        );
    }
    let pairing = store
        .pair_agent(
            "DuckDB metadata".into(),
            profile.id.clone(),
            vec![scope(Some("allowed"), &["id"], false)],
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["driver"], "duckdb");
    let namespaces = data(
        &client
            .call("list_namespaces", json!({"connection":profile.id}))
            .await,
    );
    assert_eq!(namespaces["namespaces"], json!(["allowed"]));
    assert_eq!(connections["connections"][0]["query"], false);
    let objects = data(
        &client
            .call("list_objects", json!({"connection":profile.id}))
            .await,
    );
    assert_eq!(
        objects["objects"],
        json!([{"schema":"allowed", "name":"items", "kind":"table"}])
    );
    for schema in [None, Some("hidden")] {
        rejected(
            &client
                .call(
                    "describe_object",
                    json!({"connection":profile.id,"schema":schema,"object":"items"}),
                )
                .await,
        );
    }
    let request = json!({"connection":profile.id,"schema":"allowed","object":"items"});
    let result = data(&client.call("describe_object", request.clone()).await);
    assert_eq!(result["fields"].as_array().unwrap().len(), 1);
    assert_eq!(result["fields"][0]["name"], "id");
    let mut read = request.clone();
    read["fields"] = json!(["id"]);
    rejected(&client.call("read_records", read.clone()).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    rejected(&client.call("describe_object", request.clone()).await);

    let pairing = store
        .pair_agent_with_binding(
            "DuckDB name reader".into(),
            profile.id.clone(),
            vec![scope(Some("allowed"), &["id"], true)],
            true,
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    read["limit"] = json!(1);
    let first = data(&client.call("read_records", read.clone()).await);
    assert_eq!(first["rows"][0][0]["value"], "1");
    read["cursor"] = first["nextCursor"].clone();
    assert!(read["cursor"].is_string());
    let second = data(&client.call("read_records", read.clone()).await);
    assert_eq!(second["rows"][0][0]["value"], "2");
    assert!(second["nextCursor"].is_null());
    read.as_object_mut().unwrap().remove("cursor");
    read["equals"] = json!([{"field":"id","value":{"type":"integer","value":"2"}}]);
    let filtered = data(&client.call("read_records", read.clone()).await);
    assert_eq!(filtered["rows"][0][0]["value"], "2");
    read["equals"][0]["field"] = json!("private_note");
    rejected(&client.call("read_records", read).await);

    let result = duck::Session::open(&profile)
        .unwrap()
        .execute(
            "DROP TABLE allowed.items;
             CREATE TABLE allowed.items (id INT PRIMARY KEY, private_note VARCHAR);
             INSERT INTO allowed.items VALUES (3, 'replacement');",
            Default::default(),
            &mut |_, _, _| {},
        )
        .unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    let mut read = request;
    read["fields"] = json!(["id"]);
    let replacement = data(&client.call("read_records", read.clone()).await);
    assert_eq!(replacement["rows"][0][0]["value"], "3");
    let mut writer = duck::Session::open(&profile).unwrap();
    let pending = writer
        .execute(
            "BEGIN; INSERT INTO allowed.items VALUES (4, 'uncommitted');",
            Default::default(),
            &mut |_, _, _| {},
        )
        .unwrap();
    assert!(pending.error.is_none(), "{:?}", pending.error);
    rejected(&client.call("read_records", read.clone()).await);
    let rolled_back = writer
        .execute("ROLLBACK", Default::default(), &mut |_, _, _| {})
        .unwrap();
    assert!(rolled_back.error.is_none(), "{:?}", rolled_back.error);
    drop(writer);
    let resumed = data(&client.call("read_records", read.clone()).await);
    assert_eq!(resumed["rows"], replacement["rows"]);
    let alternate = directory.path().join("replacement.duckdb");
    duck::initialize_file(&alternate).unwrap();
    {
        let alternate_profile = dbspoke_core::Profile::sqlite(
            "replacement".into(),
            "Replacement".into(),
            alternate.to_str().unwrap().into(),
            false,
        );
        let result = duck::Session::open(&alternate_profile)
            .unwrap()
            .execute(
                "CREATE SCHEMA allowed; CREATE TABLE allowed.items (id INT PRIMARY KEY);
                 INSERT INTO allowed.items VALUES (99);",
                Default::default(),
                &mut |_, _, _| {},
            )
            .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
    }
    let before_swap = profile.pairing_revision().unwrap();
    std::fs::rename(&path, directory.path().join("original.duckdb")).unwrap();
    std::fs::rename(&alternate, &path).unwrap();
    // 发现连接不打开已替换的文件；访问其目录和数据仍须拒绝。
    let saved = data(&client.call("list_connections", json!({})).await);
    assert_eq!(saved["connections"][0]["id"], profile.id);
    assert_eq!(
        data(
            &client
                .call("list_connections", json!({"view":"connected"}))
                .await
        )["connections"],
        json!([])
    );
    for (tool, arguments) in [
        ("list_namespaces", json!({"connection":profile.id})),
        ("list_objects", json!({"connection":profile.id})),
        (
            "describe_object",
            json!({"connection":profile.id,"schema":"allowed","object":"items"}),
        ),
        ("read_records", read.clone()),
    ] {
        rejected(&client.call(tool, arguments).await);
    }
    let remaining = store.agent_grants().unwrap().len();
    let stale = store
        .pair_agent_at_revision(
            "DuckDB stale preview".into(),
            profile.id.clone(),
            vec![scope(Some("allowed"), &["id"], true)],
            true,
            &before_swap,
        )
        .await;
    assert!(
        stale
            .err()
            .unwrap()
            .to_string()
            .contains("重新打开 MCP 权限")
    );
    assert_eq!(store.agent_grants().unwrap().len(), remaining);
    let fresh = store
        .pair_agent_at_revision(
            "DuckDB replacement".into(),
            profile.id.clone(),
            vec![scope(Some("allowed"), &["id"], true)],
            true,
            &profile.pairing_revision().unwrap(),
        )
        .await
        .unwrap();
    let (_fresh_child, mut fresh_client) = start_client(&workspace, &fresh).await;
    let new_file = data(&fresh_client.call("read_records", read.clone()).await);
    assert_eq!(new_file["rows"][0][0]["value"], "99");
    store.revoke_agent(&pairing.grant.id).unwrap();
    store.revoke_agent(&fresh.grant.id).unwrap();
    rejected(&fresh_client.call("read_records", read).await);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, MySQL and MariaDB fixtures"]
async fn restricts_network_structure_over_stdio() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    for (driver, scheme, port) in [
        (Driver::Postgres, "postgres", 35432),
        (Driver::Mysql, "mysql", 33306),
        (Driver::Mariadb, "mariadb", 33307),
    ] {
        let imported = parse_network_uri(&format!(
            "{scheme}://dbspoke:dbspoke-test-only@127.0.0.1:{port}/dbspoke"
        ))
        .unwrap();
        let mut target = imported.target;
        target.tls = dbspoke_core::TlsMode::Disabled;
        let input = |name: &str, password| NetworkInput {
            name: name.into(),
            target: target.clone(),
            password,
            ssh_secret: None,
            read_only: false,
        };
        let profile = store
            .save_network(None, input(scheme, imported.password))
            .await
            .unwrap();
        let sql = |statement| {
            target.execute(
                profile.network_credentials().unwrap(),
                statement,
                false,
                Default::default(),
            )
        };
        let (allowed_schema, hidden_schema) = if driver == Driver::Postgres {
            let output = sql("CREATE SCHEMA IF NOT EXISTS dbspoke_agent_hidden; DROP TABLE IF EXISTS dbspoke_agent_hidden.dbspoke_agent_shape; CREATE TABLE dbspoke_agent_hidden.dbspoke_agent_shape (secret TEXT)").await.unwrap();
            assert!(output.error.is_none(), "{:?}", output.error);
            ("public", "dbspoke_agent_hidden")
        } else {
            ("dbspoke", "information_schema")
        };
        let output = sql("DROP TABLE IF EXISTS dbspoke_agent_shape; CREATE TABLE dbspoke_agent_shape (id INT PRIMARY KEY, private_note TEXT)").await.unwrap();
        assert!(output.error.is_none(), "{:?}", output.error);
        let scope = |schema: &str, fields: Vec<String>, query| ObjectGrant {
            name: "dbspoke_agent_shape".into(),
            schema: Some(schema.into()),
            fields,
            query,
        };
        assert!(
            store
                .pair_agent(
                    "Missing field".into(),
                    profile.id.clone(),
                    vec![scope(allowed_schema, vec!["missing".into()], false)]
                )
                .await
                .is_err()
        );
        let pairing = store
            .pair_agent(
                "Structure only".into(),
                profile.id.clone(),
                vec![scope(allowed_schema, vec!["id".into()], false)],
            )
            .await
            .unwrap();
        let (_child, mut client) = start_client(&workspace, &pairing).await;
        let connections = data(&client.call("list_connections", json!({})).await);
        assert_eq!(connections["connections"][0]["query"], false);
        let objects = data(
            &client
                .call("list_objects", json!({"connection":profile.id}))
                .await,
        );
        assert_eq!(
            objects["objects"],
            json!([{"name":"dbspoke_agent_shape", "schema":allowed_schema, "kind":"table"}])
        );
        let mut describe = json!({"connection":profile.id, "object":"dbspoke_agent_shape"});
        rejected(&client.call("describe_object", describe.clone()).await);
        describe["schema"] = json!(hidden_schema);
        rejected(&client.call("describe_object", describe.clone()).await);
        describe["schema"] = json!(allowed_schema);
        let fields = data(&client.call("describe_object", describe.clone()).await);
        assert_eq!(fields["fields"].as_array().unwrap().len(), 1);
        assert_eq!(fields["fields"][0]["name"], "id");
        describe["fields"] = json!(["id"]);
        rejected(&client.call("read_records", describe).await);
        store
            .save_network(Some(profile.id.clone()), input("Renamed", None))
            .await
            .unwrap();
        data(&client.call("list_connections", json!({})).await);
        store
            .save_network(
                Some(profile.id.clone()),
                input("Credentials updated", Some("dbspoke-test-only".into())),
            )
            .await
            .unwrap();
        assert_revoked(&mut client, &profile.id).await;
        let latest = store.get(&profile.id).unwrap();
        let cleanup = if driver == Driver::Postgres {
            "DROP TABLE dbspoke_agent_shape; DROP SCHEMA dbspoke_agent_hidden CASCADE"
        } else {
            "DROP TABLE dbspoke_agent_shape"
        };
        let output = target
            .execute(
                latest.network_credentials().unwrap(),
                cleanup,
                false,
                Default::default(),
            )
            .await
            .unwrap();
        assert!(output.error.is_none());
        store.delete(&profile.id).unwrap();
    }
}

#[tokio::test]
#[ignore = "requires a TiDB fixture with metadata locking and account management access"]
async fn reads_tidb_records_over_stdio() {
    let uri = zeroize::Zeroizing::new(std::env::var("DBSPOKE_TEST_TIDB_URI").unwrap());
    let imported = dbspoke_core::parse_network_dsn(&uri, Some(Driver::Tidb)).unwrap();
    let target = imported.target;
    let password = std::env::var("DBSPOKE_TEST_TIDB_PASSWORD")
        .ok()
        .or(imported.password)
        .unwrap_or_default();
    let schema = &target.database;
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let table = format!("dbs_{}", &suffix[..16]);
    let reader = format!("{table}_ro");
    let account = format!("'{reader}'@'%'");
    let relation = format!("{}.{}", quote_mysql(schema), quote_mysql(&table));
    let reader_password = uuid::Uuid::new_v4().simple().to_string();
    let run = async |sql: String| {
        let output = target
            .execute(
                dbspoke_core::NetworkCredentials::from_password(&password),
                &sql,
                false,
                Default::default(),
            )
            .await
            .unwrap();
        assert!(output.error.is_none(), "{:?}", output.error);
    };
    run(format!("CREATE TABLE {relation} (id BIGINT PRIMARY KEY, note VARCHAR(40), amount DECIMAL(24, 3), hidden INT)")).await;
    run(format!("INSERT INTO {relation} VALUES (1, 'O''Reilly', 9007199254740993.001, 7), (2, 'skip', 2, 8), (3, 'O''Reilly', 3, 9)")).await;
    run(format!(
        "CREATE USER {account} IDENTIFIED BY '{reader_password}'"
    ))
    .await;
    run(format!("GRANT SELECT ON {relation} TO {account}")).await;

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "TiDB stdio reader".into(),
                target: dbspoke_core::NetworkTarget {
                    user: reader,
                    ..target.clone()
                },
                password: Some(reader_password),
                ssh_secret: None,
                read_only: true,
            },
        )
        .await
        .unwrap();
    let scope = ObjectGrant {
        name: table,
        schema: Some(schema.clone()),
        fields: ["id", "note", "amount"].map(String::from).into(),
        query: true,
    };
    let pair = |confirmed| {
        store.pair_agent_with_binding(
            "TiDB stdio".into(),
            profile.id.clone(),
            vec![scope.clone()],
            confirmed,
        )
    };
    assert!(pair(false).await.is_err());
    let pairing = pair(true).await.unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let request = json!({
        "connection": profile.id, "schema": schema, "object": scope.name,
        "fields": ["amount"],
        "equals": [{"field":"note", "value":{"type":"text", "value":"O'Reilly"}}],
        "sort": [{"field":"id", "descending":true}], "limit": 1
    });
    let first = data(&client.call("read_records", request.clone()).await);
    assert_eq!(first["rows"][0][0]["value"], "3.000");
    let mut next = request.clone();
    next["cursor"] = first["nextCursor"].clone();
    assert!(next["cursor"].is_string());
    let last = data(&client.call("read_records", next).await);
    assert_eq!(last["rows"][0][0]["value"], "9007199254740993.001");
    assert!(last["nextCursor"].is_null());
    let mut denied = request.clone();
    denied["fields"] = json!(["hidden"]);
    rejected(&client.call("read_records", denied).await);

    run(format!("GRANT UPDATE ON {relation} TO {account}")).await;
    rejected(&client.call("read_records", request.clone()).await);
    run(format!("REVOKE UPDATE ON {relation} FROM {account}")).await;
    assert_eq!(
        data(&client.call("read_records", request.clone()).await)["rows"],
        first["rows"]
    );
    store.revoke_agent(&pairing.grant.id).unwrap();
    rejected(&client.call("read_records", request).await);

    store.delete(&profile.id).unwrap();
    run(format!("DROP USER {account}")).await;
    run(format!("DROP TABLE {relation}")).await;
}

fn quote_mysql(name: &str) -> String {
    let quote = char::from(96);
    format!(
        "{quote}{}{quote}",
        name.replace(quote, &quote.to_string().repeat(2))
    )
}

// MCP-10：配对和驱动握手都不能代替窗口激活，在线视图不改变读取资格。
#[cfg(windows)]
async fn check_network_presence(
    store: &Store,
    profile: &dbspoke_core::Profile,
    _key: &str,
    client: &mut Client,
    query: &Value,
) {
    use dbspoke_core::agent::desktop;

    let mut session = Box::pin(desktop::Session::open(
        store,
        &profile.id,
        profile.revision().unwrap(),
    ))
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        data(
            &client
                .call("list_connections", json!({"view":"connected"}))
                .await
        )["connections"],
        json!([])
    );
    assert!(data(&client.call("read_records", query.clone()).await)["rows"].is_array());

    let _lease = session.activate(store, "network-window").unwrap();
    session.renew(store).await.unwrap();
    let online = data(
        &client
            .call("list_connections", json!({"view":"connected"}))
            .await,
    );
    assert_eq!(online["complete"], true);
    assert_eq!(online["connections"].as_array().unwrap().len(), 1);
    assert_eq!(online["connections"][0]["id"], profile.id);
    let page = data(&client.call("read_records", query.clone()).await);
    assert!(!page["rows"].as_array().unwrap().is_empty());

    desktop::disconnect(store, "network-window", Some(&profile.id)).unwrap();
    assert_eq!(
        data(
            &client
                .call("list_connections", json!({"view":"connected"}))
                .await
        )["connections"],
        json!([])
    );
    assert!(data(&client.call("read_records", query.clone()).await)["rows"].is_array());
}

#[tokio::test]
#[ignore = "requires a MySQL fixture with account management access"]
async fn reads_mysql_records_over_stdio() {
    mysql_family_records_over_stdio("mysql", 33306, "MyISAM").await;
}

#[tokio::test]
#[ignore = "requires a MariaDB fixture with account management access"]
async fn reads_mariadb_records_over_stdio() {
    mysql_family_records_over_stdio("mariadb", 33307, "Aria").await;
}

async fn mysql_family_records_over_stdio(scheme: &str, port: u16, other_engine: &str) {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let reader = "dbspoke_agent_query_reader";
    let host = "127.0.0.1";
    let reader_password = "dbspoke-fixture-reader-only";
    let table = "dbspoke agent records";
    let relation = format!("{0}{table}{0}", char::from(96));
    let partition_table = "dbspoke-查询分区";
    let partition_relation = format!("{0}{partition_table}{0}", char::from(96));
    let public_note = format!("{0}public note{0}", char::from(96));
    let fixture = scheme.to_ascii_uppercase();
    let port = std::env::var(format!("DBSPOKE_TEST_{fixture}_STDIO_PORT"))
        .map(|value| value.parse::<u16>().unwrap())
        .unwrap_or(port);
    let admin_password = std::env::var(format!("DBSPOKE_TEST_{fixture}_ADMIN_PASSWORD"))
        .or_else(|_| std::env::var("DBSPOKE_TEST_MYSQL_ADMIN_PASSWORD"))
        .unwrap_or_default();
    let reader_host = std::env::var(format!("DBSPOKE_TEST_{fixture}_READER_HOST"))
        .unwrap_or_else(|_| host.into())
        .parse::<std::net::IpAddr>()
        .expect("夹具账号的客户端地址必须是 IP 地址");
    let grantee = format!("'{reader}'@'{reader_host}'");
    let mut target = parse_network_uri(&format!("{scheme}://root@{host}:{port}/dbspoke"))
        .unwrap()
        .target;
    target.tls = dbspoke_core::TlsMode::Disabled;
    let admin = store
        .save_network(
            None,
            NetworkInput {
                name: format!("{scheme} fixture admin"),
                target: target.clone(),
                password: Some(admin_password),
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let sql = async |statement: String| {
        target
            .execute(
                admin.network_credentials().unwrap(),
                &statement,
                false,
                Default::default(),
            )
            .await
    };
    let cleanup = format!(
        "DROP TABLE IF EXISTS {relation}, {partition_relation}, dbspoke_agent_other_engine; DROP USER IF EXISTS {grantee}"
    );
    let ddl = format!(
        "CREATE TABLE {relation} (shard INT NOT NULL, id BIGINT UNSIGNED NOT NULL, {public_note} LONGTEXT, amount DECIMAL(32, 8), ratio DOUBLE, payload VARBINARY(32), private_note TEXT, internal_rank INT DEFAULT 1, PRIMARY KEY(shard, id)) ENGINE=InnoDB"
    );
    let report = sql(format!("{cleanup}; {ddl};
            CREATE TABLE dbspoke_agent_other_engine (id INT PRIMARY KEY) ENGINE={other_engine};
            CREATE TABLE {partition_relation} (id INT PRIMARY KEY) ENGINE=InnoDB PARTITION BY HASH(id) PARTITIONS 2;
            INSERT INTO {partition_relation} VALUES (2), (1);
            CREATE USER {grantee} IDENTIFIED BY '{reader_password}';
            GRANT SELECT (shard, id, {public_note}, amount, ratio, payload, internal_rank) ON dbspoke.{relation} TO {grantee};
            GRANT SELECT ON dbspoke.dbspoke_agent_other_engine TO {grantee};
            GRANT SELECT (id) ON dbspoke.{partition_relation} TO {grantee};
            INSERT INTO {relation} (shard, id, {public_note}, amount, ratio, payload, private_note) VALUES
                (1,18446744073709551614,'same',NULL,1.25,NULL,'private'),
                (2,18446744073709551615,'same',9007199254740993.001,1.25,UNHEX('00ff'),'private'),
                (3,1,REPEAT('x',150000),NULL,NULL,NULL,'private'),
                (3,2,REPEAT('y',150000),NULL,NULL,NULL,'private'),
                (3,3,REPEAT('z',300000),NULL,NULL,NULL,'private')")).await.unwrap();
    assert!(report.error.is_none(), "{scheme}: {:?}", report.error);
    let mut reader_target = target.clone();
    reader_target.user = reader.into();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: format!("{scheme} fixture reader"),
                target: reader_target,
                password: Some(reader_password.into()),
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let scope = |name: &str, fields: &[&str]| ObjectGrant {
        name: name.into(),
        schema: Some("dbspoke".into()),
        fields: fields.iter().map(|field| (*field).into()).collect(),
        query: true,
    };
    let pair = |object| store.pair_agent("Network reader".into(), profile.id.clone(), vec![object]);
    let columns = ["shard", "id", "public note", "amount", "ratio", "payload"];
    let denied = pair(scope(table, &columns)).await.err().unwrap();
    assert!(denied.to_string().contains("PROCESS"), "{scheme}: {denied}");
    let report = sql(format!("GRANT PROCESS ON *.* TO {grantee}"))
        .await
        .unwrap();
    assert!(report.error.is_none(), "{scheme}: {:?}", report.error);
    assert!(
        pair(scope(table, &["shard", "id", "private_note"]))
            .await
            .is_err()
    );
    assert!(pair(scope(table, &columns[1..])).await.is_err());
    assert!(
        pair(scope("dbspoke_agent_other_engine", &["id"]))
            .await
            .is_err()
    );
    let mut structure_only = scope("dbspoke_agent_other_engine", &["id"]);
    structure_only.query = false;
    let structure_pairing = pair(structure_only).await.unwrap();
    assert!(!structure_pairing.grant.objects[0].query);
    store.revoke_agent(&structure_pairing.grant.id).unwrap();
    let partition_pairing = pair(scope(partition_table, &["id"])).await.unwrap();
    let (_partition_child, mut partition_client) =
        start_client(&workspace, &partition_pairing).await;
    let partition_read = json!({"connection":profile.id, "schema":"dbspoke", "object":partition_table, "fields":["id"]});
    assert_eq!(
        data(
            &partition_client
                .call("read_records", partition_read.clone())
                .await
        )["rows"],
        json!([[{"type":"integer","value":"1"}],[{"type":"integer","value":"2"}]])
    );
    let report = sql(format!(
        "ALTER TABLE {partition_relation} TRUNCATE PARTITION p0"
    ))
    .await
    .unwrap();
    assert!(report.error.is_none(), "{scheme}: {:?}", report.error);
    rejected(&partition_client.call("read_records", partition_read).await);
    let pairing = pair(scope(table, &columns)).await.unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    assert_eq!(
        data(&client.call("list_connections", json!({})).await)["connections"][0]["query"],
        true
    );
    let query = json!({"connection":profile.id, "schema":"dbspoke", "object":table,
        "fields":["id", "amount", "payload"], "limit":1,
        "equals":[{"field":"ratio","value":{"type":"real","value":1.25}}],
        "sort":[{"field":"public note"}]
    });
    #[cfg(windows)]
    check_network_presence(&store, &profile, &pairing.grant.client, &mut client, &query).await;
    let first = data(&client.call("read_records", query.clone()).await);
    assert_eq!(
        first["rows"],
        json!([[{"type":"integer","value":"18446744073709551614"},{"type":"null"},{"type":"null"}]])
    );
    let mut next = query.clone();
    next["cursor"] = first["nextCursor"].clone();
    let second = data(&client.call("read_records", next.clone()).await);
    assert_eq!(
        second["rows"],
        json!([[{"type":"integer","value":"18446744073709551615"},{"type":"decimal","value":"9007199254740993.00100000"},{"type":"blob","value":"0x00ff"}]])
    );
    assert!(second["nextCursor"].is_null());
    let mut integer = query.clone();
    integer["equals"] =
        json!([{"field":"id","value":{"type":"integer","value":"18446744073709551615"}}]);
    assert_eq!(
        data(&client.call("read_records", integer).await)["rows"],
        second["rows"]
    );
    let mut missing_schema = query.clone();
    missing_schema.as_object_mut().unwrap().remove("schema");
    rejected(&client.call("read_records", missing_schema).await);
    for (key, value) in [
        ("fields", json!(["private_note"])),
        ("sort", json!([{"field":"internal_rank"}])),
        (
            "equals",
            json!([{"field":"internal_rank","value":{"type":"integer","value":"1"}}]),
        ),
    ] {
        let mut disallowed = query.clone();
        disallowed[key] = value;
        rejected(&client.call("read_records", disallowed).await);
    }
    let mut large = json!({"connection":profile.id, "schema":"dbspoke", "object":table, "fields":["public note"],
            "equals":[{"field":"ratio","value":{"type":"null"}}]});
    let page = data(&client.call("read_records", large.clone()).await);
    assert_eq!(page["rows"].as_array().unwrap().len(), 1);
    assert!(page["nextCursor"].is_string());
    large["sort"] = json!([{"field":"public note", "descending":true}]);
    rejected(&client.call("read_records", large).await);
    let report = sql(format!(
        "DROP TABLE {relation}; {ddl}; INSERT INTO {relation} (shard, id) VALUES (1, 42)"
    ))
    .await
    .unwrap();
    assert!(report.error.is_none(), "{scheme}: {:?}", report.error);
    let obsolete = client.call("read_records", next).await;
    rejected(&obsolete);
    assert!(
        obsolete.to_string().contains("请重新配对"),
        "{scheme}: {obsolete}"
    );
    let new_pairing = pair(scope(table, &columns)).await.unwrap();
    let (_new_child, mut new_client) = start_client(&workspace, &new_pairing).await;
    let fresh =
        json!({"connection":profile.id, "schema":"dbspoke", "object":table, "fields":["id"]});
    assert_eq!(
        data(&new_client.call("read_records", fresh).await)["rows"],
        json!([[{"type":"integer","value":"42"}]])
    );
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert_revoked(&mut client, &profile.id).await;
    let report = sql(cleanup).await.unwrap();
    assert!(report.error.is_none(), "{scheme}: {:?}", report.error);
    store.delete(&profile.id).unwrap();
    store.delete(&admin.id).unwrap();
}

#[tokio::test]
#[ignore = "requires an independent Doris FE/BE fixture"]
async fn reads_analytic_doris_records_over_stdio() {
    analytic_mysql_records_over_stdio("DORIS", Driver::Diros).await;
}

#[tokio::test]
#[ignore = "requires an independent StarRocks FE/BE fixture"]
async fn reads_analytic_starrocks_records_over_stdio() {
    analytic_mysql_records_over_stdio("STARROCKS", Driver::Starrocks).await;
}

async fn analytic_mysql_records_over_stdio(fixture: &str, driver: Driver) {
    let uri =
        zeroize::Zeroizing::new(std::env::var(format!("DBSPOKE_TEST_{fixture}_URI")).unwrap());
    let imported = dbspoke_core::parse_network_dsn(&uri, Some(driver)).unwrap();
    let target = imported.target;
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: format!("{fixture} stdio fixture"),
                target: target.clone(),
                password: imported.password,
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let schema = target.database.as_str();
    let table = format!("dbs_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
    let qualified = format!("{}.{table}", quote_mysql(schema));
    let run = async |sql: &str| {
        let result = target
            .execute(
                profile.network_credentials().unwrap(),
                sql,
                false,
                Default::default(),
            )
            .await
            .unwrap();
        assert!(
            result.error.is_none(),
            "{fixture}: {sql}: {:?}",
            result.error
        );
    };
    run(&format!(
        r#"CREATE TABLE {qualified} (id BIGINT NOT NULL, note VARCHAR(40), hidden INT)
         UNIQUE KEY (id) DISTRIBUTED BY HASH(id) BUCKETS 1
         PROPERTIES ("replication_num"="1")"#
    ))
    .await;
    run(&format!(
        "INSERT INTO {qualified} VALUES (1, 'visible', 7), (2, 'skip', 8), (3, 'visible', 9), (4, NULL, 10)"
    ))
    .await;
    let scope = ObjectGrant {
        name: table.clone(),
        schema: Some(schema.into()),
        fields: vec!["id".into(), "note".into()],
        query: true,
    };
    assert!(
        store
            .pair_agent(
                "Unconfirmed analytics name".into(),
                profile.id.clone(),
                vec![scope.clone()]
            )
            .await
            .is_err(),
        "{fixture}: name-bound pairing should require explicit confirmation"
    );
    let pairing = store
        .pair_agent_with_binding(
            "Confirmed analytics name".into(),
            profile.id.clone(),
            vec![scope.clone()],
            true,
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let objects = data(
        &client
            .call("list_objects", json!({"connection":profile.id}))
            .await,
    );
    assert!(
        objects["objects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["name"] == table)
    );
    let describe = json!({"connection":profile.id,"schema":schema,"object":table});
    let columns = data(&client.call("describe_object", describe.clone()).await);
    assert_eq!(columns["fields"].as_array().unwrap().len(), 2);
    assert!(
        columns["fields"]
            .as_array()
            .unwrap()
            .iter()
            .all(|column| column["name"] != "hidden")
    );
    let request = json!({
        "connection":profile.id, "schema":schema, "object":table,
        "fields":["id"], "limit":1,
        "equals":[{"field":"note","value":{"type":"text","value":"visible"}}],
        "sort":[{"field":"id","descending":true}]
    });
    let session = dbspoke_core::agent::Session::new(
        Store::open(workspace.clone()).unwrap(),
        pairing.grant.id.clone(),
        zeroize::Zeroizing::new(pairing.token.to_string()),
    );
    let core_request = serde_json::from_value(request.clone()).unwrap();
    session.read(&core_request, 0).await.unwrap();
    let first = data(&client.call("read_records", request.clone()).await);
    assert_eq!(first["rows"], json!([[{"type":"integer","value":"3"}]]));
    assert!(first["nextCursor"].is_string());
    let mut next = request.clone();
    next["cursor"] = first["nextCursor"].clone();
    let last = data(&client.call("read_records", next).await);
    assert_eq!(last["rows"], json!([[{"type":"integer","value":"1"}]]));
    assert!(last["nextCursor"].is_null());
    let mut integer_filter = request.clone();
    integer_filter["equals"] = json!([{"field":"id","value":{"type":"integer","value":"2"}}]);
    assert_eq!(
        data(&client.call("read_records", integer_filter).await)["rows"],
        json!([[{"type":"integer","value":"2"}]])
    );
    let mut null_filter = request.clone();
    null_filter["equals"] = json!([{"field":"note","value":{"type":"null"}}]);
    assert_eq!(
        data(&client.call("read_records", null_filter).await)["rows"],
        json!([[{"type":"integer","value":"4"}]])
    );
    let mut hidden_sort = request.clone();
    hidden_sort["sort"] = json!([{"field":"hidden"}]);
    rejected(&client.call("read_records", hidden_sort).await);
    run(&format!("DROP TABLE {qualified}")).await;
    run(&format!(
        r#"CREATE TABLE {qualified} (id BIGINT NOT NULL, note VARCHAR(40), hidden INT)
         UNIQUE KEY (id) DISTRIBUTED BY HASH(id) BUCKETS 1
         PROPERTIES ("replication_num"="1")"#
    ))
    .await;
    run(&format!(
        "INSERT INTO {qualified} VALUES (1, 'visible', 7), (2, 'skip', 8), (3, 'visible', 9), (4, NULL, 10)"
    ))
    .await;
    assert_eq!(
        data(&client.call("read_records", request.clone()).await)["rows"],
        json!([[{"type":"integer","value":"3"}]])
    );
    let mut hidden = request.clone();
    hidden["fields"] = json!(["hidden"]);
    rejected(&client.call("read_records", hidden).await);
    let mut hidden_filter = request.clone();
    hidden_filter["equals"] = json!([{"field":"hidden","value":{"type":"integer","value":"7"}}]);
    rejected(&client.call("read_records", hidden_filter).await);
    let reader_name = format!("{table}_ro");
    let reader_password = uuid::Uuid::new_v4().simple().to_string();
    let reader_account = format!("'{reader_name}'@'%'");
    let privilege = if driver == Driver::Diros {
        "SELECT_PRIV"
    } else {
        "SELECT"
    };
    run(&format!(
        "CREATE USER {reader_account} IDENTIFIED BY '{reader_password}'"
    ))
    .await;
    run(&format!(
        "GRANT {privilege} ON {qualified} TO {reader_account}"
    ))
    .await;
    let mut reader_target = target.clone();
    reader_target.user = reader_name;
    let reader_profile = store
        .save_network(
            None,
            NetworkInput {
                name: format!("{fixture} scoped reader"),
                target: reader_target,
                password: Some(reader_password),
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let reader_pairing = store
        .pair_agent_with_binding(
            "Table SELECT only".into(),
            reader_profile.id.clone(),
            vec![scope.clone()],
            true,
        )
        .await
        .unwrap();
    let (_reader_child, mut reader_client) = start_client(&workspace, &reader_pairing).await;
    let mut reader_request = request.clone();
    reader_request["connection"] = json!(reader_profile.id);
    assert_eq!(
        data(
            &reader_client
                .call("read_records", reader_request.clone())
                .await
        )["rows"],
        json!([[{"type":"integer","value":"3"}]])
    );
    run(&format!(
        "REVOKE {privilege} ON {qualified} FROM {reader_account}"
    ))
    .await;
    rejected(
        &reader_client
            .call("read_records", reader_request.clone())
            .await,
    );
    run(&format!(
        "GRANT {privilege} ON {qualified} TO {reader_account}"
    ))
    .await;
    assert_eq!(
        data(
            &reader_client
                .call("read_records", reader_request.clone())
                .await
        )["rows"],
        json!([[{"type":"integer","value":"3"}]])
    );
    store.revoke_agent(&reader_pairing.grant.id).unwrap();
    rejected(&reader_client.call("read_records", reader_request).await);
    drop(reader_client);
    store.delete(&reader_profile.id).unwrap();
    run(&format!("DROP USER {reader_account}")).await;
    let unkeyed = format!("{table}_dup");
    let unkeyed_relation = format!("{}.{}", quote_mysql(schema), quote_mysql(&unkeyed));
    run(&format!(
        r#"CREATE TABLE {unkeyed_relation} (id BIGINT, note VARCHAR(40))
         DUPLICATE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1
         PROPERTIES ("replication_num"="1")"#
    ))
    .await;
    let mut unkeyed_scope = scope.clone();
    unkeyed_scope.name = unkeyed;
    assert!(
        store
            .pair_agent_with_binding(
                "Unkeyed query".into(),
                profile.id.clone(),
                vec![unkeyed_scope.clone()],
                true
            )
            .await
            .is_err()
    );
    unkeyed_scope.query = false;
    let structure = store
        .pair_agent_with_binding(
            "Unkeyed structure".into(),
            profile.id.clone(),
            vec![unkeyed_scope.clone()],
            true,
        )
        .await
        .unwrap();
    let (_structure_child, mut structure_client) = start_client(&workspace, &structure).await;
    let unkeyed_description =
        json!({"connection":profile.id,"schema":schema,"object":unkeyed_scope.name});
    assert_eq!(
        data(
            &structure_client
                .call("describe_object", unkeyed_description)
                .await
        )["fields"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    store.revoke_agent(&structure.grant.id).unwrap();
    drop(structure_client);
    run(&format!("DROP TABLE {unkeyed_relation}")).await;
    store.revoke_agent(&pairing.grant.id).unwrap();
    rejected(&client.call("read_records", request).await);
    drop(client);
    run(&format!("DROP TABLE {qualified}")).await;
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires the PostgreSQL fixture with role management privileges"]
async fn reads_postgres_records_with_scoped_role_over_stdio() {
    let port = std::env::var("DBSPOKE_TEST_POSTGRES_STDIO_PORT")
        .map(|value| value.parse::<u16>().unwrap())
        .unwrap_or(35432);
    let uri = format!("postgres://dbspoke:dbspoke-test-only@127.0.0.1:{port}/dbspoke");
    scoped_postgres_reads_over_stdio(parse_network_uri(&uri).unwrap()).await;
}

#[tokio::test]
#[ignore = "requires an independent KingbaseES fixture with role management privileges"]
async fn reads_kingbase_records_with_scoped_role_over_stdio() {
    let uri = zeroize::Zeroizing::new(std::env::var("DBSPOKE_TEST_KINGBASE_URI").unwrap());
    scoped_postgres_reads_over_stdio(
        dbspoke_core::parse_network_dsn(&uri, Some(Driver::Kingbase)).unwrap(),
    )
    .await;
}

#[tokio::test]
#[ignore = "requires a TimescaleDB 2.23.1 fixture with role management privileges"]
async fn reads_timescaledb_records_with_scoped_role_over_stdio() {
    let uri = zeroize::Zeroizing::new(std::env::var("DBSPOKE_TEST_TIMESCALEDB_DSN").unwrap());
    scoped_postgres_reads_over_stdio(
        dbspoke_core::parse_network_dsn(&uri, Some(Driver::Timescaledb)).unwrap(),
    )
    .await;
}

#[tokio::test]
#[ignore = "requires a CockroachDB 25.4 fixture with role management privileges"]
async fn reads_cockroachdb_records_with_scoped_role_over_stdio() {
    let uri = zeroize::Zeroizing::new(std::env::var("DBSPOKE_TEST_COCKROACHDB_URI").unwrap());
    scoped_postgres_reads_over_stdio(
        dbspoke_core::parse_network_dsn(&uri, Some(Driver::Cockroachdb)).unwrap(),
    )
    .await;
}

async fn scoped_postgres_reads_over_stdio(mut admin: dbspoke_core::ImportedConnection) {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let create_hypertable = if admin.target.driver == Driver::Timescaledb {
        r#"SELECT create_hypertable('dbspoke_agent_read."Rows"', 'shard', chunk_time_interval => 1);"#
    } else {
        ""
    };
    let cockroach = admin.target.driver == Driver::Cockroachdb;
    let reader_password = (!cockroach).then_some("dbspoke-mcp-fixture-only");
    let password_clause = reader_password
        .map(|password| format!(" PASSWORD '{password}'"))
        .unwrap_or_default();
    let select_columns = if cockroach {
        ""
    } else {
        r#" (shard, id, "public note", amount, payload, internal_rank)"#
    };
    admin.target.tls = dbspoke_core::TlsMode::Disabled;
    let admin_profile = store
        .save_network(
            None,
            NetworkInput {
                name: "Fixture admin".into(),
                target: admin.target.clone(),
                password: admin.password,
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let sql = |statement| {
        admin.target.execute(
            admin_profile.network_credentials().unwrap(),
            statement,
            false,
            Default::default(),
        )
    };
    // 附加的私有列没有 SELECT 权限，不得成为分页键。
    let mut include = "";
    if admin.target.driver == Driver::Postgres {
        let version = sql("SHOW server_version_num").await.unwrap();
        if version.results[0].rows[0][0]
            .display()
            .parse::<u32>()
            .unwrap()
            >= 110_000
        {
            include = "INCLUDE (private_note)";
        }
    }
    let fixture_sql = format!(
        r#"
        DROP SCHEMA IF EXISTS dbspoke_agent_read CASCADE;
        DROP ROLE IF EXISTS dbspoke_agent_reader;
        CREATE ROLE dbspoke_agent_reader LOGIN{password_clause};
        CREATE SCHEMA dbspoke_agent_read;
        CREATE TABLE dbspoke_agent_read."Rows" (
            shard int, id int, "public note" text, amount numeric, payload bytea, private_note text,
            internal_rank int DEFAULT 1, PRIMARY KEY (shard, id) {include}
        );
        {create_hypertable}
        INSERT INTO dbspoke_agent_read."Rows" (shard, id, "public note", amount, payload, private_note) VALUES
            (2, 1, 'same', 9007199254740993.001, decode('00ff', 'hex'), 'restricted'),
            (1, 2, 'same', 0.00000001, NULL, 'restricted'),
            (1, 1, 'same', NULL, NULL, 'restricted'),
            (3, 1, 'hidden by RLS', 1, NULL, 'restricted'),
            (2, 2, repeat('x', 300000), NULL, NULL, 'restricted'),
            (2, 3, repeat('y', 150000), NULL, NULL, 'restricted'),
            (2, 4, repeat('z', 150000), NULL, NULL, 'restricted');
        ALTER TABLE dbspoke_agent_read."Rows" ENABLE ROW LEVEL SECURITY;
        CREATE POLICY read_rows ON dbspoke_agent_read."Rows" FOR SELECT TO dbspoke_agent_reader
            USING (shard < 3 AND current_setting('transaction_read_only') = 'on');
        GRANT USAGE ON SCHEMA dbspoke_agent_read TO dbspoke_agent_reader;
        GRANT SELECT{select_columns} ON dbspoke_agent_read."Rows" TO dbspoke_agent_reader;
    "#
    );
    let setup = sql(&fixture_sql).await.unwrap();
    assert!(setup.error.is_none(), "{:?}", setup.error);
    let mut reader = admin.target.clone();
    reader.user = "dbspoke_agent_reader".into();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "Fixture reader".into(),
                target: reader,
                password: reader_password.map(str::to_owned),
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let scope = |fields: &[&str]| ObjectGrant {
        name: "Rows".into(),
        schema: Some("dbspoke_agent_read".into()),
        fields: fields.iter().map(|field| (*field).to_owned()).collect(),
        query: true,
    };
    if !cockroach {
        assert!(
            store
                .pair_agent(
                    "Disallowed field".into(),
                    profile.id.clone(),
                    vec![scope(&["shard", "id", "private_note"])]
                )
                .await
                .is_err()
        );
    }
    // 分页会按完整主键补序。即使数据库账号可读，少授权一列也不能配对查询。
    let columns = ["shard", "id", "public note", "amount", "payload"];
    assert!(
        store
            .pair_agent(
                "Incomplete key".into(),
                profile.id.clone(),
                vec![scope(&columns[1..])]
            )
            .await
            .is_err()
    );
    let pairing = store
        .pair_agent(
            "Read rows".into(),
            profile.id.clone(),
            vec![scope(&columns)],
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["query"], true);
    let mut request = json!({
        "connection":profile.id, "schema":"dbspoke_agent_read", "object":"Rows",
        "fields":["id", "amount", "payload"], "limit":2,
        "equals":[{"field":"public note", "value":{"type":"text", "value":"same"}}],
        "sort":[{"field":"public note"}]
    });
    #[cfg(windows)]
    if admin.target.driver == Driver::Postgres {
        check_network_presence(
            &store,
            &profile,
            &pairing.grant.client,
            &mut client,
            &request,
        )
        .await;
    }
    let first = data(&client.call("read_records", request.clone()).await);
    let small_decimal = if cockroach { "1E-8" } else { "0.00000001" };
    assert_eq!(
        first["rows"],
        json!([
            [{"type":"integer","value":"1"},{"type":"null"},{"type":"null"}],
            [{"type":"integer","value":"2"},{"type":"decimal","value":small_decimal},{"type":"null"}]
        ])
    );
    request["cursor"] = first["nextCursor"].clone();
    let second = data(&client.call("read_records", request.clone()).await);
    assert_eq!(
        second["rows"],
        json!([
            [{"type":"integer","value":"1"},{"type":"decimal","value":"9007199254740993.001"},{"type":"blob","value":"0x00ff"}]
        ])
    );
    assert!(second["nextCursor"].is_null());
    let mut changed = request.clone();
    changed["schema"] = json!("public");
    rejected(&client.call("read_records", changed).await);
    let mut fresh = request.clone();
    fresh.as_object_mut().unwrap().remove("cursor");
    let mut missing_schema = fresh.clone();
    missing_schema.as_object_mut().unwrap().remove("schema");
    rejected(&client.call("read_records", missing_schema).await);
    for (key, values) in [
        ("fields", json!(["private_note"])),
        ("sort", json!([{"field":"internal_rank"}])),
        (
            "equals",
            json!([{"field":"internal_rank", "value":{"type":"integer","value":"1"}}]),
        ),
    ] {
        let mut disallowed = fresh.clone();
        disallowed[key] = values;
        rejected(&client.call("read_records", disallowed).await);
    }
    let mut literal = fresh.clone();
    literal["equals"][0]["value"]["value"] = json!("O'Reilly");
    assert_eq!(
        data(&client.call("read_records", literal).await)["rows"],
        json!([])
    );
    let mut large = json!({"connection":profile.id,"schema":"dbspoke_agent_read","object":"Rows","fields":["public note"],"equals":[{"field":"id","value":{"type":"integer","value":"2"}}],"sort":[{"field":"public note","descending":true}]});
    rejected(&client.call("read_records", large.clone()).await);
    large["sort"] = json!([]);
    let partial = data(&client.call("read_records", large).await);
    assert_eq!(partial["rows"].as_array().unwrap().len(), 1);
    assert!(partial["nextCursor"].is_string());
    let all_visible = data(&client.call("read_records", json!({"connection":profile.id,"schema":"dbspoke_agent_read","object":"Rows","fields":["id"]})).await);
    assert_eq!(all_visible["rows"].as_array().unwrap().len(), 6);

    let replacement = sql(r#"
        DROP TABLE dbspoke_agent_read."Rows";
        CREATE TABLE dbspoke_agent_read."Rows" (shard int, id int, "public note" text, amount numeric, payload bytea, internal_rank int DEFAULT 1, PRIMARY KEY(shard,id));
        GRANT SELECT ON dbspoke_agent_read."Rows" TO dbspoke_agent_reader;
    "#).await.unwrap();
    assert!(replacement.error.is_none(), "{:?}", replacement.error);
    rejected(&client.call("read_records", request.clone()).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert_revoked(&mut client, &profile.id).await;
    let cleanup = sql("DROP SCHEMA dbspoke_agent_read CASCADE; DROP ROLE dbspoke_agent_reader")
        .await
        .unwrap();
    assert!(cleanup.error.is_none(), "{:?}", cleanup.error);
    store.delete(&profile.id).unwrap();
    store.delete(&admin_profile.id).unwrap();
}

#[tokio::test]
async fn enforces_scope_and_revocation_over_stdio() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("records.sqlite3");
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch(
            "CREATE TABLE records (id INTEGER PRIMARY KEY, label TEXT, private_note TEXT);
         INSERT INTO records VALUES (1, 'first', 'hidden'), (2, 'second', 'hidden');
         CREATE VIEW labels AS SELECT label FROM records;
         CREATE TABLE private_records (id INTEGER PRIMARY KEY);",
        )
        .unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save(
            None,
            ProfileInput {
                name: "Fixture".into(),
                path: database.to_string_lossy().into_owned(),
                read_only: false,
                file_driver: dbspoke_core::FileDriver::Sqlite,
            },
        )
        .unwrap();
    let pairing = store
        .pair_agent_with_binding(
            "Fixture reader".into(),
            profile.id.clone(),
            vec![
                ObjectGrant {
                    schema: None,
                    name: "records".into(),
                    fields: vec!["id".into(), "label".into()],
                    query: true,
                },
                ObjectGrant {
                    schema: None,
                    name: "labels".into(),
                    fields: vec!["label".into()],
                    query: false,
                },
            ],
            true,
        )
        .await
        .unwrap();
    let rotated = store
        .pair_agent(
            "Second fixture reader".into(),
            profile.id.clone(),
            vec![ObjectGrant {
                schema: None,
                name: "records".into(),
                fields: vec!["id".into()],
                query: false,
            }],
        )
        .await
        .unwrap();
    let legacy = store
        .pair_agent(
            "SQLite legacy reader".into(),
            profile.id.clone(),
            vec![ObjectGrant {
                schema: None,
                name: "records".into(),
                fields: vec!["label".into()],
                query: false,
            }],
        )
        .await
        .unwrap();
    rusqlite::Connection::open(&workspace)
        .unwrap()
        .execute(
            "UPDATE agent_grants SET scope = json_set(scope, '$.objects[0].query', json('true')) WHERE id = ?",
            [&legacy.grant.id],
        )
        .unwrap();
    {
        let (_child, mut client) = start_client(&workspace, &legacy).await;
        let connection = data(&client.call("list_connections", json!({})).await);
        assert_eq!(connection["connections"][0]["query"], false);
        let describe = json!({"connection": profile.id, "object": "records"});
        assert_eq!(
            data(&client.call("describe_object", describe).await)["fields"][0]["name"],
            "label"
        );
        let read = json!({"connection": profile.id, "object": "records", "fields": ["label"]});
        rejected(&client.call("read_records", read).await);
    }
    // 已配对的进程启动时只需读取已初始化的工作区，因此另一个连接持有写锁时也应能启动。
    let mut writer = rusqlite::Connection::open(&workspace).unwrap();
    let write_lock = writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let (mut child, mut client) = start_client(&workspace, &pairing).await;
    write_lock.rollback().unwrap();
    let tools = client.request("tools/list", json!({})).await;
    let tools = tools["result"]["tools"].as_array().unwrap();
    let mut tool_names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    tool_names.sort_unstable();
    assert_eq!(
        tool_names,
        [
            "cancel_write_request",
            "describe_object",
            "list_connections",
            "list_namespaces",
            "list_objects",
            "read_records",
            "write_records",
            "write_request_status",
        ]
    );
    for name in [
        "write_records",
        "write_request_status",
        "cancel_write_request",
    ] {
        let tool = tools.iter().find(|tool| tool["name"] == name).unwrap();
        let schema = &tool["inputSchema"];
        assert_eq!(
            schema["properties"]["requestId"]["type"], "string",
            "{name}"
        );
        assert!(schema["properties"].get("request_id").is_none(), "{name}");
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|field| field == "requestId"),
            "{name}"
        );
    }
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["id"], profile.id);
    assert_eq!(connections["complete"], cfg!(windows));
    assert_eq!(
        data(
            &client
                .call("list_connections", json!({"view":"saved"}))
                .await
        ),
        connections
    );
    rejected(
        &client
            .call("list_connections", json!({"view":"invalid"}))
            .await,
    );
    let namespaces = data(
        &client
            .call("list_namespaces", json!({"connection":profile.id}))
            .await,
    );
    assert_eq!(namespaces["namespaces"], json!([]));
    let objects = data(
        &client
            .call("list_objects", json!({"connection": profile.id}))
            .await,
    );
    let mut names: Vec<_> = objects["objects"]
        .as_array()
        .unwrap()
        .iter()
        .map(|object| object["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["labels", "records"]);
    let labels = data(
        &client
            .call(
                "describe_object",
                json!({"connection": profile.id, "object": "labels"}),
            )
            .await,
    );
    assert_eq!(labels["fields"][0]["name"], "label");
    rejected(
        &client
            .call(
                "read_records",
                json!({"connection": profile.id, "object": "labels", "fields": ["label"]}),
            )
            .await,
    );
    let description = data(
        &client
            .call(
                "describe_object",
                json!({"connection": profile.id, "object":"records"}),
            )
            .await,
    );
    assert_eq!(description["fields"].as_array().unwrap().len(), 2);

    let mut request =
        json!({"connection": profile.id, "object":"records", "fields":["label"], "limit":1});
    let first = data(&client.call("read_records", request.clone()).await);
    assert_eq!(first["rows"][0][0]["value"], "first");
    request["cursor"] = first["nextCursor"].clone();
    let second = data(&client.call("read_records", request.clone()).await);
    assert_eq!(second["rows"][0][0]["value"], "second");
    assert!(second["nextCursor"].is_null());
    let prior_calls = store.agent_audit().unwrap().len();
    request["fields"] = json!(["id"]);
    rejected(&client.call("read_records", request.clone()).await);
    request["cursor"] = json!("unknown-cursor");
    rejected(&client.call("read_records", request.clone()).await);
    let calls = serde_json::to_value(store.agent_audit().unwrap()).unwrap();
    let calls = calls.as_array().unwrap();
    assert_eq!(calls.len(), prior_calls + 2);
    for entry in &calls[..2] {
        assert_eq!(entry["operation"], "read_records");
        assert_eq!(entry["succeeded"], false);
        assert!(entry["returnedRows"].is_null());
        assert_eq!(entry["connection"], profile.id);
        assert_eq!(entry["grantId"], pairing.grant.id);
        let summary = entry.to_string();
        assert!(!summary.contains(first["nextCursor"].as_str().unwrap()));
        assert!(!summary.contains("unknown-cursor"));
    }
    request.as_object_mut().unwrap().remove("cursor");
    request["fields"] = json!(["private_note"]);
    rejected(&client.call("read_records", request.clone()).await);
    request["fields"] = json!(["id"]);
    request["limit"] = json!(101);
    rejected(&client.call("read_records", request.clone()).await);
    request["limit"] = json!(10);
    request["equals"] = json!([{"field":"private_note","value":{"type":"text","value":"hidden"}}]);
    rejected(&client.call("read_records", request).await);
    rusqlite::Connection::open(&database)
        .unwrap()
        .execute_batch(
            "DROP TABLE records;
            CREATE TABLE records (id INTEGER PRIMARY KEY, label TEXT, replacement_secret TEXT);
            INSERT INTO records VALUES (3, 'replacement', 'hidden');",
        )
        .unwrap();
    let mut replacement =
        json!({"connection": profile.id, "object": "records", "fields": ["label"]});
    assert_eq!(
        data(&client.call("read_records", replacement.clone()).await)["rows"][0][0]["value"],
        "replacement"
    );
    replacement["fields"] = json!(["replacement_secret"]);
    rejected(&client.call("read_records", replacement).await);
    let hidden = client
        .call(
            "describe_object",
            json!({"connection":profile.id,"object":"private_records"}),
        )
        .await;
    let absent = client
        .call(
            "describe_object",
            json!({"connection":profile.id,"object":"missing"}),
        )
        .await;
    assert_eq!(business_error(&hidden), business_error(&absent));
    let connected = data(
        &client
            .call("list_connections", json!({"view":"connected"}))
            .await,
    );
    assert_eq!(
        connected["connections"],
        json!([]),
        "MCP 读取不产生桌面连接"
    );
    assert_eq!(connected["complete"], cfg!(windows));
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert_revoked(&mut client, &profile.id).await;
    let audit = serde_json::to_value(store.agent_audit().unwrap()).unwrap();
    let audit = audit.as_array().unwrap();
    assert!(
        audit
            .iter()
            .any(|entry| entry["operation"] == "read_records"
                && entry["returnedRows"] == 1
                && entry["succeeded"] == true
                && entry["grantId"] == pairing.grant.id
                && entry["connection"] == profile.id
                && entry["elapsedMs"].is_number())
    );
    assert!(
        audit
            .iter()
            .any(|entry| entry["operation"] == "read_records"
                && entry["succeeded"] == false
                && entry["returnedRows"].is_null())
    );
    assert!(
        !audit
            .iter()
            .any(|entry| entry.to_string().contains("private_note")
                || entry.to_string().contains(&pairing.token))
    );
    store.clear_agent_audit().unwrap();
    assert!(store.agent_audit().unwrap().is_empty());
    assert!(
        store
            .authenticate_agent(&rotated.grant.id, &rotated.token)
            .is_ok()
    );
    assert!(
        store
            .authenticate_agent(&rotated.grant.id, &pairing.token)
            .is_err()
    );
    let new_database = directory.path().join("replacement.sqlite3");
    rusqlite::Connection::open(&new_database)
        .unwrap()
        .execute_batch("CREATE TABLE records (id INTEGER PRIMARY KEY, label TEXT)")
        .unwrap();
    let before_change = profile.pairing_revision().unwrap();
    let replacement = Store::open(workspace.clone())
        .unwrap()
        .save(
            Some(profile.id),
            ProfileInput {
                name: "Replacement".into(),
                path: new_database.to_string_lossy().into_owned(),
                read_only: false,
                file_driver: dbspoke_core::FileDriver::Sqlite,
            },
        )
        .unwrap();
    assert!(
        store
            .authenticate_agent(&rotated.grant.id, &rotated.token)
            .is_err()
    );
    let pair = async |revision: &str| {
        store
            .pair_agent_at_revision(
                "Same table on another connection target".into(),
                replacement.id.clone(),
                rotated.grant.objects.clone(),
                false,
                revision,
            )
            .await
    };
    let error = pair(&before_change).await.err().unwrap();
    assert!(error.to_string().contains("重新打开 MCP 权限"));
    assert!(store.agent_grants().unwrap().is_empty());
    let confirmed = pair(&replacement.pairing_revision().unwrap())
        .await
        .unwrap();
    store.revoke_agent(&confirmed.grant.id).unwrap();
    drop(client);
    assert!(
        tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .success()
    );
}

#[tokio::test]
#[ignore = "requires an independent InfluxDB 3 Core fixture"]
async fn reads_influxdb_v3_records_over_stdio() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let dsn = std::env::var("DBSPOKE_TEST_INFLUX_V3_DSN")
        .unwrap_or_else(|_| "influxdb://127.0.0.1:38088/dbspoke?version=3&sslmode=disable".into());
    let imported = dbspoke_core::parse_network_dsn(&dsn, Some(Driver::Influxdb)).unwrap();
    let database = imported.target.database.clone();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "InfluxDB 3 stdio fixture".into(),
                target: imported.target,
                password: imported.password,
                read_only: false,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let table = format!("dbspoke_stdio_{}", uuid::Uuid::new_v4().simple());
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let second = time + 1;
    let third = time + 2;
    let lines = format!(
        ":write\n{table},site=alpha value=1i,hidden=10i {time}\n{table},site=beta value=2i,hidden=20i {second}\n{table},site=alpha value=3i,hidden=30i {third}"
    );
    let written = profile
        .network
        .as_ref()
        .unwrap()
        .execute(
            profile.network_credentials().unwrap(),
            &lines,
            false,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(written.error.is_none(), "{:?}", written.error);

    let scope = |query| ObjectGrant {
        name: table.clone(),
        schema: Some(database.clone()),
        fields: vec!["time".into(), "site".into(), "value".into()],
        query,
    };
    let denied = store
        .pair_agent("Unconfirmed".into(), profile.id.clone(), vec![scope(true)])
        .await
        .err()
        .unwrap();
    assert!(denied.to_string().contains("同名替换"), "{denied}");
    let structure = store
        .pair_agent_with_binding(
            "Structure".into(),
            profile.id.clone(),
            vec![scope(false)],
            true,
        )
        .await
        .unwrap();
    let pairing = store
        .pair_agent_with_binding("Query".into(), profile.id.clone(), vec![scope(true)], true)
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let (_structure_child, mut structure_client) = start_client(&workspace, &structure).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["query"], true);
    let object = json!({"connection":profile.id,"schema":database,"object":table});
    let check_fields = |description: Value| {
        let mut names = description["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|field| field["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(names, ["site", "time", "value"]);
    };
    check_fields(data(&client.call("describe_object", object.clone()).await));
    check_fields(data(
        &structure_client
            .call("describe_object", object.clone())
            .await,
    ));
    let read = json!({"connection":profile.id,"schema":database,"object":table,
        "fields":["value","site","value"],
        "equals":[{"field":"site","value":{"type":"text","value":"alpha"}}],
        "sort":[{"field":"value","descending":true}],"limit":1});
    let page = data(&client.call("read_records", read.clone()).await);
    assert_eq!(page["fields"], read["fields"]);
    assert_eq!(
        page["rows"],
        json!([[{"type":"integer","value":"3"},
        {"type":"text","value":"alpha"},{"type":"integer","value":"3"}]])
    );
    assert!(page["nextCursor"].is_string());
    let mut next = read.clone();
    next["cursor"] = page["nextCursor"].clone();
    let last = data(&client.call("read_records", next).await);
    assert_eq!(
        last["rows"],
        json!([[{"type":"integer","value":"1"},
        {"type":"text","value":"alpha"},{"type":"integer","value":"1"}]])
    );
    assert!(last["nextCursor"].is_null());

    for (key, value) in [
        ("fields", json!(["hidden"])),
        (
            "equals",
            json!([{"field":"hidden","value":{"type":"integer","value":"10"}}]),
        ),
        ("sort", json!([{"field":"hidden","descending":true}])),
        ("schema", json!("other_db")),
        ("object", json!("other_measurement")),
    ] {
        let mut out_of_scope = read.clone();
        out_of_scope[key] = value;
        rejected(&client.call("read_records", out_of_scope).await);
    }
    rejected(&structure_client.call("read_records", read.clone()).await);
    let target = profile.network.as_ref().unwrap();
    let delete = format!(":delete-measurement\n{}", json!({"measurement": table}));
    let read_only = target
        .execute(
            profile.network_credentials().unwrap(),
            &delete,
            true,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(read_only.error.is_some() && !read_only.outcome_unknown);
    data(&client.call("read_records", read.clone()).await);

    let outcome = target
        .execute(
            profile.network_credentials().unwrap(),
            &delete,
            false,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(
        outcome.error.is_none() && !outcome.outcome_unknown,
        "{:?}",
        outcome.error
    );
    rejected(&client.call("read_records", read.clone()).await);

    let replacement = format!(":write\n{table},site=alpha value=4i,replacement_only=40i");
    let outcome = target
        .execute(
            profile.network_credentials().unwrap(),
            &replacement,
            false,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(outcome.error.is_none(), "{:?}", outcome.error);
    check_fields(data(&client.call("describe_object", object.clone()).await));
    check_fields(data(
        &structure_client.call("describe_object", object).await,
    ));
    let result = data(&client.call("read_records", read.clone()).await);
    assert_eq!(
        result["rows"],
        json!([[{"type":"integer","value":"4"},
            {"type":"text","value":"alpha"},{"type":"integer","value":"4"}]])
    );
    assert!(result["nextCursor"].is_null());
    let mut ungranted = read.clone();
    ungranted["fields"] = json!(["replacement_only"]);
    rejected(&client.call("read_records", ungranted).await);
    rejected(&structure_client.call("read_records", read.clone()).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert_revoked(&mut client, &profile.id).await;
    rejected(&client.call("read_records", read).await);
    let cleanup = target
        .execute(
            profile.network_credentials().unwrap(),
            &delete,
            false,
            Default::default(),
        )
        .await
        .unwrap();
    assert!(cleanup.error.is_none() && !cleanup.outcome_unknown);
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires a Firebird 5 fixture reachable over TCP"]
async fn reads_firebird_records_over_stdio() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    support::allow_query_grants(&store);
    let host = std::env::var("DBSPOKE_TEST_FIREBIRD_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    let port = std::env::var("DBSPOKE_TEST_FIREBIRD_PORT")
        .unwrap_or_else(|_| "3050".into())
        .parse()
        .unwrap();
    let database = std::env::var("DBSPOKE_TEST_FIREBIRD_DATABASE").unwrap();
    let target = dbspoke_core::NetworkTarget {
        driver: Driver::Firebird,
        host,
        port,
        database: database.clone(),
        user: "SYSDBA".into(),
        tls: dbspoke_core::TlsMode::Disabled,
        ca_file: None,
        ssh: None,
        influx: None,
        server_name: None,
        hive_transport: None,
        hive_http_path: None,
    };
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "Firebird stdio fixture".into(),
                read_only: false,
                target: target.clone(),
                password: Some(
                    std::env::var("DBSPOKE_TEST_FIREBIRD_PASSWORD")
                        .expect("请从测试环境注入 DBSPOKE_TEST_FIREBIRD_PASSWORD"),
                ),
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let table = format!("DBS_{}", uuid::Uuid::new_v4().simple()).to_uppercase();
    let execute = |sql: String| {
        let target = target.clone();
        let credentials = profile.network_credentials().unwrap();
        async move {
            target
                .execute(credentials, &sql, false, Default::default())
                .await
        }
    };
    let setup = format!(
        "CREATE TABLE {table} (ID INT NOT NULL PRIMARY KEY, PUBLIC_NOTE VARCHAR(40), PRIVATE_NOTE VARCHAR(40))"
    );
    assert!(execute(setup.clone()).await.unwrap().error.is_none());
    for (id, note, private) in [(1, "alpha", "x"), (2, "beta", "y"), (3, "alpha", "z")] {
        let insert = format!("INSERT INTO {table} VALUES ({id}, '{note}', '{private}')");
        assert!(execute(insert).await.unwrap().error.is_none());
    }
    let scope = |query| ObjectGrant {
        name: table.clone(),
        schema: Some(database.clone()),
        fields: vec!["ID".into(), "PUBLIC_NOTE".into()],
        query,
    };
    let denied = store
        .pair_agent(
            "Firebird query".into(),
            profile.id.clone(),
            vec![scope(true)],
        )
        .await
        .err()
        .unwrap();
    assert!(denied.to_string().contains("同名替换"), "{denied}");
    let pairing = store
        .pair_agent_with_binding(
            "Firebird query".into(),
            profile.id.clone(),
            vec![scope(true)],
            true,
        )
        .await
        .unwrap();
    let (_child, mut client) = start_client(&workspace, &pairing).await;
    let connections = data(&client.call("list_connections", json!({})).await);
    assert_eq!(connections["connections"][0]["driver"], "firebird");
    assert_eq!(connections["connections"][0]["query"], true);
    let object = json!({"connection":profile.id,"schema":database,"object":table});
    let described = data(&client.call("describe_object", object.clone()).await);
    assert_eq!(described["fields"].as_array().unwrap().len(), 2);
    let read = json!({"connection":profile.id,"schema":database,"object":table,
        "fields":["ID","PUBLIC_NOTE"],
        "equals":[{"field":"PUBLIC_NOTE","value":{"type":"text","value":"alpha"}}],
        "sort":[{"field":"ID","descending":true}],
        "limit":1
    });
    let page = data(&client.call("read_records", read.clone()).await);
    assert_eq!(
        page["rows"],
        json!([[{"type":"integer","value":"3"},{"type":"text","value":"alpha"}]])
    );
    assert!(page["nextCursor"].is_string());
    assert_eq!(page["truncated"], false);
    let mut next = read.clone();
    next["cursor"] = page["nextCursor"].clone();
    let last = data(&client.call("read_records", next).await);
    assert_eq!(
        last["rows"],
        json!([[{"type":"integer","value":"1"},{"type":"text","value":"alpha"}]])
    );
    assert!(last["nextCursor"].is_null());
    assert_eq!(last["truncated"], false);
    let mut hidden = read.clone();
    hidden["fields"] = json!(["PRIVATE_NOTE"]);
    rejected(&client.call("read_records", hidden).await);
    let mut hidden_filter = read.clone();
    hidden_filter["equals"] = json!([{"field":"PRIVATE_NOTE","value":{"type":"text","value":"x"}}]);
    rejected(&client.call("read_records", hidden_filter).await);
    store.revoke_agent(&pairing.grant.id).unwrap();
    rejected(&client.call("read_records", read).await);
    let cleanup = format!("DROP TABLE {table}");
    assert!(execute(cleanup).await.unwrap().error.is_none());
    store.delete(&profile.id).unwrap();
}
