use dbspoke::agent_http::LocalHttp;
use dbspoke_core::{
    FileDriver, ProfileInput, Store,
    agent::{
        ObjectGrant,
        decision::{Mode, Rule, Selection},
        policy::{Access, ClientAction, ConnectionRule, PairOptions, ScopePolicyUpdate},
    },
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

async fn request(port: u16, token: &str, extra: &str, body: Value) -> (u16, Value) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let data = body.to_string();
    let input = format!(
        "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra}Authorization: Bearer {token}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2025-11-25\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",
        data.len()
    );
    stream.write_all(input.as_bytes()).await.unwrap();
    let mut out = String::new();
    stream.read_to_string(&mut out).await.unwrap();
    let (header, body) = out.split_once("\r\n\r\n").unwrap();
    let status = header.split_whitespace().nth(1).unwrap().parse().unwrap();
    assert!(!out.contains(token));
    (
        status,
        if status == 200 {
            serde_json::from_str(body).unwrap_or_else(|_| panic!("{body}"))
        } else {
            Value::Null
        },
    )
}
fn tool(name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":args}})
}
fn rejected(value: &Value) -> bool {
    value.get("error").is_some() || value["result"]["isError"] == true
}

fn key_visibility(store: &Store, client: &str, mode: Option<Mode>) {
    let rule = Rule {
        client: Some(client.into()),
        kind: "key".into(),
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

#[test]
fn local_http_workflow() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_stack_size(8 * 1024 * 1024)
                .build()
                .unwrap()
                .block_on(workflow())
        })
        .unwrap()
        .join()
        .unwrap();
}

async fn workflow() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open(temp.path().join("ws.sqlite")).unwrap();
    let mut http = LocalHttp::restore(store.clone()).await.unwrap();
    assert!(!http.status(false).await.running);
    let port = http.configure(true, 0).await.unwrap().port;
    assert!(http.status(true).await.checked);
    let occupied = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    assert!(
        http.configure(true, occupied.local_addr().unwrap().port())
            .await
            .is_err()
    );
    assert!(http.status(true).await.checked);
    assert_eq!(store.agent_http_config().unwrap(), (true, port));
    let key = store
        .issue_agent_key("local", None, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    let message = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    assert_eq!(
        request(port, "invalid-token", "", message.clone()).await.0,
        401
    );
    assert_eq!(
        request(
            port,
            &key.token,
            "Origin: https://example.invalid\r\n",
            message.clone()
        )
        .await
        .0,
        403
    );
    let (code, list) = request(port, &key.token, "", message.clone()).await;
    assert_eq!(code, 200);
    let tools = list["result"]["tools"].as_array().unwrap();
    let mut names: Vec<_> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "cancel_write_request",
            "describe_object",
            "list_connections",
            "list_namespaces",
            "list_objects",
            "read_records",
            "write_records",
            "write_request_status"
        ]
    );
    assert!(store.agent_audit().unwrap().is_empty());
    for args in [
        json!({}),
        json!({"view":"saved"}),
        json!({"view":"connected"}),
    ] {
        let (code, response) = request(port, &key.token, "", tool("list_connections", args)).await;
        assert_eq!(code, 200);
        assert!(!rejected(&response));
        let list = &response["result"]["structuredContent"];
        assert_eq!(list["connections"], json!([]));
        assert_eq!(list["complete"], true);
    }
    for name in ["write_request_status", "cancel_write_request"] {
        let id = uuid::Uuid::new_v4().to_string();
        let (code, response) =
            request(port, &key.token, "", tool(name, json!({"requestId":id}))).await;
        assert_eq!(code, 200);
        business_error(&response);
        let (_, old) = request(port, &key.token, "", tool(name, json!({"request_id":id}))).await;
        assert!(rejected(&old), "{old}");
        assert_ne!(
            old["result"]["structuredContent"],
            response["result"]["structuredContent"]
        );
    }
    let mut policy = store.agent_policy().unwrap();
    policy.settings.default_access = Access::Query;
    policy.settings.sensitive_terms = vec!["内部标记".into()];
    store
        .change_agent_policy(&policy.settings, policy.revision, true)
        .unwrap();
    let mut invalid = store.agent_policy().unwrap();
    assert_eq!(invalid.settings.sensitive_terms, ["内部标记"]);
    invalid.settings.sensitive_terms = vec!["a".repeat(65)];
    assert!(
        store
            .change_agent_policy(&invalid.settings, invalid.revision, true)
            .is_err()
    );
    let other = store
        .issue_agent_key("other", None, &uuid::Uuid::new_v4().to_string())
        .unwrap();
    let mut ids = vec![];
    for (i, name) in ["A", "B", "C"].iter().enumerate() {
        let path = temp.path().join(format!("{name}.db"));
        rusqlite::Connection::open(&path).unwrap().execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, note TEXT); INSERT INTO items VALUES (1,'one'),(2,'two')").unwrap();
        if i == 1 {
            rusqlite::Connection::open(&path).unwrap().execute_batch("UPDATE items SET note=printf('%0700d',id); INSERT INTO items VALUES (3,printf('%01100d',3))").unwrap();
        }
        let p = store
            .save(
                None,
                ProfileInput {
                    name: name.to_string(),
                    path: path.to_string_lossy().into_owned(),
                    file_driver: FileDriver::Sqlite,
                    read_only: true,
                },
            )
            .unwrap();
        for client in store.agent_clients().unwrap() {
            if (i == 1 && client.id == other.id) || (i == 2 && client.id == key.id) {
                continue;
            }
            store
                .create_pairing(
                    client.name,
                    p.id.clone(),
                    vec![ObjectGrant {
                        name: "items".into(),
                        schema: None,
                        fields: if i == 1 {
                            vec!["id".into(), "note".into()]
                        } else {
                            vec!["id".into()]
                        },
                        query: true,
                    }],
                    true,
                    p.revision(),
                    PairOptions {
                        client: Some(client.id),
                        generation: Some(client.generation),
                        page_limit: Some(if i == 0 { 1 } else { 100 }),
                        page_kib: (i == 1).then_some(1),
                        timeout_seconds: (i == 1).then_some(4),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
        }
        ids.push(p.id);
    }
    let (_, saved) = request(
        port,
        &key.token,
        "",
        tool("list_connections", json!({"view":"saved"})),
    )
    .await;
    let visible = saved["result"]["structuredContent"]["connections"]
        .as_array()
        .unwrap();
    assert_eq!(visible.len(), 2);
    for id in &ids[..2] {
        assert!(visible.iter().any(|entry| entry["id"] == *id));
    }
    let (_, namespaces) = request(
        port,
        &key.token,
        "",
        tool("list_namespaces", json!({"connection":ids[0]})),
    )
    .await;
    assert_eq!(
        namespaces["result"]["structuredContent"]["namespaces"],
        json!([])
    );
    for name in ["list_namespaces", "list_objects"] {
        let (_, hidden) = request(
            port,
            &key.token,
            "",
            tool(name, json!({"connection":ids[2]})),
        )
        .await;
        let (_, missing) = request(
            port,
            &key.token,
            "",
            tool(name, json!({"connection":uuid::Uuid::new_v4().to_string()})),
        )
        .await;
        assert_eq!(business_error(&hidden), business_error(&missing));
    }
    let mut wide = json!({"connection":ids[1],"object":"items","fields":["id","note"]});
    for expected in ["1", "2"] {
        let response = request(port, &key.token, "", tool("read_records", wide.clone()))
            .await
            .1;
        let result = &response["result"]["structuredContent"];
        assert_eq!(result["rows"][0][0]["value"], expected);
        assert_eq!(result["rows"].as_array().unwrap().len(), 1);
        assert!(serde_json::to_vec(&result["rows"]).unwrap().len() <= 1024);
        assert!(result["nextCursor"].is_string());
        wide["cursor"] = result["nextCursor"].clone();
    }
    assert!(rejected(
        &request(port, &key.token, "", tool("read_records", wide))
            .await
            .1
    ));
    let audit = serde_json::to_value(store.agent_audit().unwrap()).unwrap();
    assert_eq!(audit[0]["succeeded"], false);
    assert_eq!(audit[0]["returnedRows"], Value::Null);
    assert_eq!(audit[1]["returnedRows"], 1);
    let (_, connected) = request(
        port,
        &key.token,
        "",
        tool("list_connections", json!({"view":"connected"})),
    )
    .await;
    let state = &connected["result"]["structuredContent"];
    assert_eq!(state["connections"], json!([]), "MCP 读取不产生桌面连接");
    assert_eq!(state["complete"], cfg!(windows));
    #[cfg(windows)]
    {
        use dbspoke_core::agent::desktop;
        let profile = store.get(&ids[0]).unwrap();
        let mut desktop = Box::pin(desktop::Session::open(
            &store,
            &profile.id,
            profile.revision().unwrap(),
        ))
        .await
        .unwrap()
        .unwrap();
        let lease = desktop.activate(&store, "http-window").unwrap();
        let connected = || {
            request(
                port,
                &key.token,
                "",
                tool("list_connections", json!({"view":"connected"})),
            )
        };
        let (_, online) = connected().await;
        let state = &online["result"]["structuredContent"];
        assert_eq!(state["complete"], cfg!(windows));
        assert_eq!(state["connections"].as_array().unwrap().len(), 1);
        assert_eq!(state["connections"][0]["id"], profile.id);
        lease.failed(&store).unwrap();
        let (_, unknown) = connected().await;
        let state = &unknown["result"]["structuredContent"];
        assert_eq!(state["connections"], json!([]));
        assert_eq!(state["complete"], false);
        desktop::disconnect(&store, "http-window", None).unwrap();
    }
    let grants = store.agent_grants().unwrap();
    let limited = grants.iter().find(|g| g.connection == ids[1]).unwrap();
    assert_eq!((limited.page_kib, limited.timeout_seconds), (1, 4));
    let changes = serde_json::to_string(
        &store
            .filtered_agent_audit(
                None,
                dbspoke_core::agent::AuditFilter {
                    changes: true,
                    ..Default::default()
                },
            )
            .unwrap()
            .entries,
    )
    .unwrap();
    assert!(
        changes.contains("2 个字段") && !changes.contains("note") && !changes.contains("items")
    );
    let change_log = || {
        let page = store
            .filtered_agent_audit(
                None,
                dbspoke_core::agent::AuditFilter {
                    changes: true,
                    client: Some(key.id.clone()),
                    connection: Some(ids[1].clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        serde_json::to_value(page.entries).unwrap()
    };
    let before_clear = change_log();
    assert!(before_clear.as_array().unwrap().iter().any(|row| {
        row["createdAt"].as_i64().is_some_and(|time| time > 0)
            && row["grantId"] == key.id
            && row["connection"] == ids[1]
            && row["operation"]
                .as_str()
                .is_some_and(|op| op.contains("2 个字段"))
    }));
    for private in [
        &key.token[..],
        &other.token[..],
        "内部标记",
        "00000000000000000000000000000000",
    ] {
        assert!(!changes.contains(private));
    }
    store.clear_agent_audit().unwrap();
    assert!(store.agent_audit().unwrap().is_empty());
    assert_eq!(change_log(), before_clear);
    let mut args = json!({"connection":ids[0],"object":"items","fields":["id"],"limit":1});
    let mut capped = args.clone();
    capped["limit"] = json!(2);
    assert!(rejected(
        &request(port, &key.token, "", tool("read_records", capped.clone()))
            .await
            .1
    ));
    capped["limit"] = Value::Null;
    let bounded = request(port, &key.token, "", tool("read_records", capped))
        .await
        .1;
    assert_eq!(
        bounded["result"]["structuredContent"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    for (who, i) in [(&key, 2), (&other, 1)] {
        assert!(rejected(
            &request(
                port,
                &who.token,
                "",
                tool("list_objects", json!({"connection":ids[i]}))
            )
            .await
            .1
        ));
        assert!(rejected(
            &request(
                port,
                &who.token,
                "",
                tool(
                    "read_records",
                    json!({"connection":ids[0],"object":"items","fields":["note"]})
                )
            )
            .await
            .1
        ));
    }
    let first = request(port, &key.token, "", tool("read_records", args.clone()))
        .await
        .1;
    let next = first["result"]["structuredContent"]["nextCursor"].clone();
    assert!(next.is_string(), "{first}");
    args["cursor"] = next;
    let page = tool("read_records", args);
    assert!(rejected(
        &request(port, &other.token, "", page.clone()).await.1
    ));
    assert_eq!(
        request(port, &key.token, "", page.clone()).await.1["result"]["structuredContent"]["rows"]
            [0][0]["value"],
        "2"
    );
    let generation = || {
        store
            .agent_clients()
            .unwrap()
            .into_iter()
            .find(|c| c.id == key.id)
            .unwrap()
            .generation
    };
    // 可见范围改变不重置凭据。恢复后只允许重新读取首页，不能复用旧许可。
    let original_generation = generation();
    key_visibility(&store, &key.id, Some(Mode::None));
    let (code, empty) = request(port, &key.token, "", tool("list_connections", json!({}))).await;
    assert_eq!(code, 200);
    assert!(!rejected(&empty));
    assert_eq!(
        empty["result"]["structuredContent"]["connections"],
        json!([])
    );
    assert_eq!(empty["result"]["structuredContent"]["complete"], true);
    business_error(&request(port, &key.token, "", page.clone()).await.1);
    key_visibility(&store, &key.id, None);
    assert_eq!(generation(), original_generation);
    business_error(&request(port, &key.token, "", page.clone()).await.1);
    let mut page = page;
    let args = &mut page["params"]["arguments"];
    args.as_object_mut().unwrap().remove("cursor");
    let (_, first) = request(port, &key.token, "", tool("read_records", args.clone())).await;
    args["cursor"] = first["result"]["structuredContent"]["nextCursor"].clone();
    assert!(args["cursor"].is_string());
    assert_eq!(
        request(port, &key.token, "", page.clone()).await.1["result"]["structuredContent"]["rows"]
            [0][0]["value"],
        "2"
    );
    store
        .manage_agent_client(&key.id, generation(), ClientAction::Pause, None)
        .unwrap();
    let overview = store.agent_grant_status().unwrap();
    assert_eq!(
        overview
            .iter()
            .filter(|g| g.effective == Access::Deny)
            .count(),
        2
    );
    assert_eq!(
        overview
            .iter()
            .filter(|g| g.effective == Access::Query)
            .count(),
        2
    );
    let changes = store
        .filtered_agent_audit(
            None,
            dbspoke_core::agent::AuditFilter {
                changes: true,
                client: Some(key.id.clone()),
                search: "暂停".into(),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(changes.entries.len(), 1);
    assert_eq!(
        store
            .filtered_agent_audit(
                None,
                dbspoke_core::agent::AuditFilter {
                    succeeded: Some(false),
                    client: Some(other.id.clone()),
                    ..Default::default()
                }
            )
            .unwrap()
            .entries
            .len(),
        3
    );
    assert_eq!(request(port, &key.token, "", page.clone()).await.0, 401);
    store
        .manage_agent_client(&key.id, generation(), ClientAction::Resume, None)
        .unwrap();
    business_error(&request(port, &key.token, "", page).await.1);
    let target = store.get(&ids[0]).unwrap();
    let original = store
        .agent_grants()
        .unwrap()
        .into_iter()
        .find(|g| g.client == key.id && g.connection == ids[0])
        .unwrap();
    let replace = |expiry, limit| {
        store.create_pairing(
            original.name.clone(),
            ids[0].clone(),
            original.objects.clone(),
            true,
            target.revision(),
            PairOptions {
                client: Some(key.id.clone()),
                generation: Some(generation()),
                replace: Some(original.id.clone()),
                grant_expires_at: Some(expiry),
                page_limit: Some(limit),
                ..Default::default()
            },
        )
    };
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    };
    let before = generation();
    assert!(replace(now() - 1, 10).await.is_err());
    assert!(replace(now() + 60, 101).await.is_err());
    assert!(replace(now() + 60, 0).await.is_err());
    assert_eq!(generation(), before);
    // 一把密钥先到期，另一把密钥仅此连接的授权先到期。
    let expiry = now() + 4;
    let short = store
        .issue_agent_key("short", Some(expiry), &uuid::Uuid::new_v4().to_string())
        .unwrap();
    let generation_short = || {
        store
            .agent_clients()
            .unwrap()
            .into_iter()
            .find(|client| client.id == short.id)
            .unwrap()
            .generation
    };
    store
        .create_pairing(
            "short".into(),
            ids[0].clone(),
            original.objects.clone(),
            true,
            target.revision(),
            PairOptions {
                client: Some(short.id.clone()),
                generation: Some(generation_short()),
                grant_expires_at: Some(expiry + 60),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let list_objects = tool("list_objects", json!({"connection":ids[0]}));
    let (code, response) = request(port, &short.token, "", list_objects.clone()).await;
    assert_eq!(code, 200);
    assert!(!rejected(&response));
    replace(expiry, 10).await.unwrap();
    let connections = || request(port, &key.token, "", tool("list_connections", json!({})));
    assert_eq!(
        connections().await.1["result"]["structuredContent"]["connections"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let before = generation();
    tokio::time::sleep(std::time::Duration::from_secs(
        (expiry - now()).max(0) as u64
    ))
    .await;
    assert_eq!(request(port, &short.token, "", list_objects).await.0, 401);
    store
        .manage_agent_client(&short.id, generation_short(), ClientAction::Revoke, None)
        .unwrap();
    assert_eq!(generation(), before);
    let list = connections().await.1;
    let visible = list["result"]["structuredContent"]["connections"]
        .as_array()
        .unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0]["id"], ids[1]);
    let expired = tool("list_objects", json!({"connection":ids[0]}));
    assert!(rejected(
        &request(port, &key.token, "", expired.clone()).await.1
    ));
    assert!(!rejected(&request(port, &other.token, "", expired).await.1));
    assert_eq!(
        store
            .agent_grant_status()
            .unwrap()
            .iter()
            .filter(|g| g.effective == Access::Deny)
            .count(),
        1
    );
    // 默认跟随。显式固定两把 Key 的查询策略，再只让第一把恢复跟随。
    for (client, targets) in [(&key.id, [0, 1]), (&other.id, [0, 2])] {
        for i in targets {
            let id = &ids[i];
            let snapshot = store.agent_scope_policy(client, "connection", id).unwrap();
            assert!(snapshot.follows_parent);
            assert_eq!(snapshot.settings.default_access, Access::Query);
            store
                .change_agent_scope_policy(
                    client,
                    "connection",
                    id,
                    &ScopePolicyUpdate {
                        settings: snapshot.settings,
                        revision: snapshot.revision,
                        follows_parent: false,
                        parent_revision: snapshot.parent_revision,
                        parent_scope_id: snapshot.parent_scope_id,
                        target_revision: store.get(id).unwrap().revision().map(str::to_owned),
                    },
                )
                .unwrap();
        }
    }
    let mut base = store.agent_policy().unwrap();
    base.settings.default_access = Access::Structure;
    store
        .change_agent_policy(&base.settings, base.revision, true)
        .unwrap();
    for id in &ids[..2] {
        let profile = store.get(id).unwrap();
        let snapshot = store.agent_scope_policy(&key.id, "connection", id).unwrap();
        assert_eq!(snapshot.settings.default_access, Access::Query);
        assert_eq!(snapshot.parent_settings.default_access, Access::Structure);
        let revision = store
            .change_agent_scope_policy(
                &key.id,
                "connection",
                id,
                &ScopePolicyUpdate {
                    settings: snapshot.parent_settings,
                    revision: snapshot.revision,
                    follows_parent: true,
                    parent_revision: snapshot.parent_revision,
                    parent_scope_id: snapshot.parent_scope_id,
                    target_revision: profile.revision().map(str::to_owned),
                },
            )
            .unwrap();
        assert!(revision > snapshot.revision);
        let updated = store.agent_scope_policy(&key.id, "connection", id).unwrap();
        assert!(updated.follows_parent);
    }
    let untouched = store
        .agent_scope_policy(&key.id, "connection", &ids[2])
        .unwrap();
    assert!(untouched.follows_parent);
    assert_eq!(untouched.settings.default_access, Access::Structure);
    let independent = store
        .agent_scope_policy(&other.id, "connection", &ids[2])
        .unwrap();
    assert!(!independent.follows_parent);
    assert_eq!(independent.settings.default_access, Access::Query);
    let (_, restricted) = request(
        port,
        &key.token,
        "",
        tool(
            "read_records",
            json!({"connection":ids[1],"object":"items","fields":["id"]}),
        ),
    )
    .await;
    business_error(&restricted);
    let (_, allowed) = request(
        port,
        &other.token,
        "",
        tool(
            "read_records",
            json!({"connection":ids[2],"object":"items","fields":["id"]}),
        ),
    )
    .await;
    assert_eq!(
        allowed["result"]["structuredContent"]["rows"][0][0]["value"],
        "1"
    );
    let grants = store.agent_grants().unwrap();
    assert_eq!(grants.iter().filter(|g| g.client == key.id).count(), 2);
    assert_eq!(grants.iter().filter(|g| g.client == other.id).count(), 2);
    assert!(
        grants
            .iter()
            .filter(|g| g.client == key.id)
            .all(|grant| grant.objects[0].query)
    );
    assert!(
        grants
            .iter()
            .filter(|g| g.client == other.id)
            .all(|grant| grant.objects[0].query)
    );
    store
        .manage_agent_client(&key.id, generation(), ClientAction::Revoke, None)
        .unwrap();
    assert_eq!(request(port, &key.token, "", message.clone()).await.0, 401);
    check_selective_restore(&store, &ids);
    drop(http);
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    let mut restored = LocalHttp::restore(store.clone()).await.unwrap();
    assert!(restored.status(true).await.checked);
    assert_eq!(request(port, &other.token, "", message).await.0, 200);
    restored.configure(false, port).await.unwrap();
    assert!(TcpStream::connect(("127.0.0.1", port)).await.is_err());
    assert!(
        !LocalHttp::restore(store)
            .await
            .unwrap()
            .status(false)
            .await
            .enabled
    );
}

// 三个全局例外只恢复两个。预览不改设置，提交不能同时新增例外或改默认权限。
fn check_selective_restore(store: &Store, ids: &[String]) {
    let change = |id: &str, access| {
        let profile = store.get(id).unwrap();
        store
            .change_connection_rule(
                id,
                profile.revision().unwrap(),
                &ConnectionRule {
                    revision: store.agent_policy().unwrap().state_revision,
                    access: Some(access),
                },
                true,
            )
            .unwrap();
    };
    for id in ids {
        change(id, Access::Query);
    }
    let before = store.agent_policy().unwrap();
    assert_eq!(before.settings.overrides.len(), 3);
    let mut selected = before.settings.clone();
    selected.overrides.remove(&ids[0]);
    selected.overrides.remove(&ids[1]);
    store
        .change_agent_policy(&selected, before.revision, false)
        .unwrap();
    let mut mixed = selected.clone();
    mixed.default_access = Access::Query;
    assert!(
        store
            .change_agent_policy(&mixed, before.revision, true)
            .is_err()
    );
    assert_eq!(
        store.agent_policy().unwrap().settings.overrides,
        before.settings.overrides
    );
    change(&ids[2], Access::Structure);
    assert!(
        store
            .change_agent_policy(&selected, before.revision, true)
            .is_err()
    );
    let refreshed = store.agent_policy().unwrap();
    assert_eq!(refreshed.settings.overrides.len(), 3);
    let mut restored = refreshed.settings.clone();
    restored.overrides.retain(|id, _| id == &ids[2]);
    store
        .change_agent_policy(&restored, refreshed.revision, true)
        .unwrap();
    let after = store.agent_policy().unwrap();
    assert_eq!(after.settings.overrides.len(), 1);
    assert_eq!(after.settings.overrides[&ids[2]], Access::Structure);
    assert!(
        store
            .change_agent_policy(&refreshed.settings, after.revision, true)
            .is_err()
    );
    assert_eq!(
        store.agent_policy().unwrap().settings.overrides,
        after.settings.overrides
    );
}
