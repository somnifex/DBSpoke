use dbspoke_core::{
    FileDriver, ProfileInput, Store,
    agent::{
        RecordsRequest, Session,
        decision::{Mode, Read, Rule, Selection},
    },
};
use rusqlite::Connection;
use serde_json::json;
use uuid::Uuid;
fn rule() -> Rule {
    Rule {
        client: None,
        kind: "global".into(),
        id: String::new(),
        visible: None,
        operate: None,
        read: Some(Read::Query),
        deny: false,
        by_name: true,
        future_fields: false,
        confirm_target: false,
    }
}
fn apply(store: &Store, rule: Rule) {
    let revision = store.agent_rules().unwrap().revision;
    store.change_agent_rule(rule, revision, true).unwrap();
}
fn key(store: &Store, name: &str) -> (Session, String) {
    let k = store
        .issue_agent_key(name, None, &Uuid::new_v4().to_string())
        .unwrap();
    (
        Session::new(store.clone(), k.id.clone(), k.token.into()),
        k.id,
    )
}
fn input(path: &std::path::Path, name: &str) -> ProfileInput {
    ProfileInput {
        name: name.into(),
        path: path.to_string_lossy().into_owned(),
        read_only: true,
        file_driver: FileDriver::Sqlite,
    }
}
fn selection(mode: Mode) -> Selection {
    Selection {
        mode,
        connections: vec![],
        groups: vec![],
    }
}

#[tokio::test]
async fn dynamic_objects_follow_new_connections_but_not_new_fields_or_replaced_targets() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.sqlite");
    let second = dir.path().join("b.sqlite");
    let db = Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY, label TEXT, api_key TEXT);INSERT INTO items VALUES(1,'ok','private'); CREATE TABLE hidden_key(password INTEGER PRIMARY KEY,label TEXT);").unwrap();
    Connection::open(&second)
        .unwrap()
        .execute_batch("CREATE TABLE other(id INTEGER PRIMARY KEY)")
        .unwrap();
    let workspace = dir.path().join("workspace");
    let store = Store::open(workspace.clone()).unwrap();
    apply(&store, rule());
    let (session, id) = key(&store, "first");
    let (other, _) = key(&store, "second");
    let profile = store.save(None, input(&path, "a")).unwrap();
    let a = &profile.id;
    assert_eq!(
        session.connections(true).await.unwrap(),
        json!({"connections":[],"complete":cfg!(windows)})
    );
    assert_eq!(
        session.connection().await.unwrap()["connections"][0]["id"],
        *a
    );
    let query = |object: &str, field: &str| -> RecordsRequest {
        serde_json::from_value(json!({"object":object,"connection":a,"fields":[field]})).unwrap()
    };
    assert_eq!(
        session
            .read(&query("items", "label"), 0)
            .await
            .unwrap()
            .rows
            .len(),
        1
    );
    assert!(session.read(&query("items", "api_key"), 0).await.is_err());
    assert!(
        session
            .read(&query("hidden_key", "label"), 0)
            .await
            .is_err()
    );
    db.execute_batch(
        "ALTER TABLE items ADD COLUMN future TEXT; CREATE TABLE later(id INTEGER PRIMARY KEY)",
    )
    .unwrap();
    assert!(session.read(&query("items", "future"), 0).await.is_err());
    apply(
        &store,
        Rule {
            future_fields: true,
            ..rule()
        },
    );
    assert!(
        session.read(&query("items", "future"), 0).await.is_ok(),
        "显式开启后允许读取新字段"
    );
    assert!(
        session.read(&query("items", "api_key"), 0).await.is_err(),
        "允许未来字段不应开放敏感字段"
    );
    apply(&store, rule());
    assert!(
        session.read(&query("items", "future"), 0).await.is_err(),
        "关闭后恢复首次发现的字段范围"
    );
    assert_eq!(session.describe(a, None, "later").await.unwrap().len(), 1);
    let before = session.read_permit(a).unwrap();
    let hide = Rule {
        client: Some(id),
        kind: "connection".into(),
        id: a.clone(),
        deny: true,
        read: None,
        by_name: false,
        ..rule()
    };
    let revision = store.agent_rules().unwrap().revision;
    let preview = store
        .change_agent_rule(hide.clone(), revision, false)
        .unwrap();
    assert_eq!(preview.decisions.iter().filter(|d| d.visible).count(), 1);
    assert_eq!(session.read_permit(a).unwrap(), before);
    apply(&store, hide.clone());
    assert!(
        store
            .change_agent_rule(hide.clone(), revision, true)
            .is_err()
    );
    assert_eq!(
        session.connection().await.unwrap()["connections"],
        json!([])
    );
    assert!(other.read_permit(a).is_ok());
    apply(
        &store,
        Rule {
            deny: false,
            ..hide
        },
    );
    assert_ne!(session.read_permit(a).unwrap(), before);
    let copy = store.duplicate(a).await.unwrap();
    assert!(other.read_permit(&copy.id).is_err());
    store.save(Some(a.clone()), input(&second, "b")).unwrap();
    store.save(Some(a.clone()), input(&path, "a")).unwrap();
    assert!(session.read_permit(a).is_err());
    let state = Connection::open(workspace).unwrap();
    assert_eq!(
        state
            .query_row(
                "SELECT epoch FROM agent_targets WHERE connection=?",
                [a],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        3
    );
    apply(
        &store,
        Rule {
            kind: "connection".into(),
            id: a.clone(),
            read: None,
            confirm_target: true,
            ..rule()
        },
    );
    assert_ne!(session.read_permit(a).unwrap(), before);
    drop(db);
    std::fs::rename(&path, dir.path().join("moved")).unwrap();
    assert_eq!(
        session.connection().await.unwrap()["connections"][0]["id"],
        *a
    );
    assert!(session.objects(a).await.is_err());
    assert!(!path.exists());

    // 保留移走的原文件，确保相同路径和表名下的文件身份已改变。
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE items(id INTEGER PRIMARY KEY,label TEXT,api_key TEXT);
         INSERT INTO items VALUES (1,'replacement','private')",
        )
        .unwrap();
    assert!(
        session.objects(a).await.is_err(),
        "同路径替换后不应沿用旧文件的许可"
    );
    store.save(Some(a.clone()), input(&path, "a")).unwrap();
    assert!(session.read_permit(a).is_err());
    assert!(other.read_permit(a).is_err());
    let (epoch, blocked, bindings): (i64, bool, i64) = state
        .query_row(
            "SELECT epoch,blocked,(SELECT count(*) FROM agent_bindings WHERE connection=?1)
         FROM agent_targets WHERE connection=?1",
            [a],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!((epoch, blocked, bindings), (4, true, 0));
    apply(
        &store,
        Rule {
            kind: "connection".into(),
            id: a.clone(),
            read: None,
            confirm_target: true,
            ..rule()
        },
    );
    assert!(session.objects(a).await.is_ok());
}

#[tokio::test]
async fn sparse_rules_scale_and_hard_scopes_intersect() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.sqlite");
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY)")
        .unwrap();
    let ws = dir.path().join("workspace");
    let store = Store::open(ws.clone()).unwrap();
    let (session, id) = key(&store, "first");
    let (other, _) = key(&store, "second");
    let group = store.create_agent_group("sales").unwrap();
    let selected = Selection {
        groups: vec![group.id.clone()],
        ..selection(Mode::Selected)
    };
    apply(
        &store,
        Rule {
            visible: Some(selected),
            operate: Some(selection(Mode::None)),
            ..rule()
        },
    );
    let mut ids = vec![];
    for n in 0..110 {
        let p = store.save(None, input(&path, &format!("db{n}"))).unwrap();
        store.assign_profile_group(&p.id, Some(&group.id)).unwrap();
        ids.push(p.id);
    }
    let count = |list: serde_json::Value| list["connections"].as_array().unwrap().len();
    assert_eq!(count(session.connection().await.unwrap()), 110);
    assert!(session.objects(&ids[0]).await.is_err());
    let db = Connection::open(&ws).unwrap();
    for table in ["agent_grants", "agent_scope_policies", "agent_bindings"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    store.assign_profile_group(&ids[0], None).unwrap();
    assert_eq!(count(session.connection().await.unwrap()), 109);
    let revision = store.agent_rules().unwrap().revision;
    for kind in ["key", "group", "connection"] {
        let invalid = Rule {
            kind: kind.into(),
            client: Some(id.clone()),
            id: match kind {
                "group" => group.id.clone(),
                "connection" => ids[1].clone(),
                _ => String::new(),
            },
            ..rule()
        };
        assert!(store.change_agent_rule(invalid, revision, true).is_err());
    }
    assert!(serde_json::from_str::<Mode>(r#""connected""#).is_err());
    let group_rule = Rule {
        kind: "group".into(),
        id: group.id.clone(),
        read: Some(Read::List),
        ..rule()
    };
    apply(&store, group_rule.clone());
    apply(
        &store,
        Rule {
            kind: "connection".into(),
            id: ids[1].clone(),
            ..rule()
        },
    );
    // 连接读取例外不能越过全局操作范围。
    assert!(session.objects(&ids[1]).await.is_err());
    apply(
        &store,
        Rule {
            visible: Some(Selection {
                groups: vec![group.id.clone()],
                ..selection(Mode::Selected)
            }),
            ..rule()
        },
    );
    for reader in [&session, &other] {
        assert!(reader.objects(&ids[1]).await.is_ok());
        assert!(reader.objects(&ids[2]).await.is_err());
    }
    apply(
        &store,
        Rule {
            read: None,
            ..group_rule
        },
    );
    assert!(other.objects(&ids[2]).await.is_ok());
    assert_eq!(count(session.connection().await.unwrap()), 109);
    assert_eq!(count(other.connection().await.unwrap()), 109);
    apply(
        &store,
        Rule {
            kind: "group".into(),
            id: group.id,
            read: None,
            deny: true,
            ..rule()
        },
    );
    assert_eq!(count(other.connection().await.unwrap()), 0);
}

#[tokio::test]
async fn duckdb_dynamic_scope_separates_schemas_and_rejects_file_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.duckdb");
    let store = Store::open(dir.path().join("workspace")).unwrap();
    let setup = "CREATE SCHEMA sales; CREATE TABLE sales.items(id INTEGER PRIMARY KEY,label VARCHAR,api_key VARCHAR); INSERT INTO sales.items VALUES (1,'ok','private');";
    duckdb::Connection::open(&path).unwrap().execute_batch(&format!("{setup} CREATE TABLE main.items(id INTEGER PRIMARY KEY,other VARCHAR); CREATE VIEW sales.report AS SELECT * FROM sales.items;")).unwrap();
    let config = || ProfileInput {
        file_driver: FileDriver::Duckdb,
        ..input(&path, "duck")
    };
    let p = store.save(None, config()).unwrap();
    let (session, client) = key(&store, "Reader");
    apply(&store, rule());
    let query = |schema: &str, field: &str| -> RecordsRequest {
        serde_json::from_value(
            json!({"connection":p.id,"object":"items","schema":schema,"fields":[field]}),
        )
        .unwrap()
    };
    assert_eq!(session.namespaces(&p.id).await.unwrap(), ["main", "sales"]);
    assert_eq!(session.objects(&p.id).await.unwrap().len(), 2);
    assert_eq!(
        session
            .read(&query("sales", "label"), 0)
            .await
            .unwrap()
            .rows
            .len(),
        1
    );
    assert!(session.read(&query("sales", "api_key"), 0).await.is_err());
    assert_eq!(session.connections(true).await.unwrap()["complete"], false);
    let hidden = Rule {
        client: Some(client),
        kind: "connection".into(),
        id: p.id.clone(),
        deny: true,
        read: None,
        by_name: false,
        ..rule()
    };
    apply(&store, hidden.clone());
    assert_eq!(
        session.connections(true).await.unwrap(),
        json!({"connections":[],"complete":true})
    );
    apply(
        &store,
        Rule {
            deny: false,
            ..hidden
        },
    );
    duckdb::Connection::open(&path)
        .unwrap()
        .execute_batch("ALTER TABLE main.items ADD COLUMN label VARCHAR;")
        .unwrap();
    assert!(session.read(&query("main", "label"), 0).await.is_err());
    std::fs::rename(&path, dir.path().join("old.duckdb")).unwrap();
    duckdb::Connection::open(&path)
        .unwrap()
        .execute_batch(setup)
        .unwrap();
    assert!(session.read(&query("sales", "label"), 0).await.is_err());
    store.save(Some(p.id.clone()), config()).unwrap();
    assert!(session.read_permit(&p.id).is_err());
}

#[tokio::test]
async fn deleted_connection_cannot_reuse_a_selected_id() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("workspace")).unwrap();
    let path = dir.path().join("original.sqlite");
    let other = dir.path().join("other.sqlite");
    for file in [&path, &other] {
        Connection::open(file)
            .unwrap()
            .execute_batch("CREATE TABLE items(id INTEGER PRIMARY KEY)")
            .unwrap();
    }
    let (session, _) = key(&store, "selected");
    let id = store.save(None, input(&path, "original")).unwrap().id;
    let mut selected = selection(Mode::Selected);
    selected.connections.push(id.clone());
    apply(
        &store,
        Rule {
            visible: Some(selected),
            ..rule()
        },
    );
    assert!(session.read_permit(&id).is_ok());
    store.delete(&id).unwrap();
    let stale = serde_json::from_value(json!({"id": id})).unwrap();
    assert!(
        store
            .save_with(stale, input(&other, "replacement"))
            .is_err()
    );
    let replacement = store.save(None, input(&other, "replacement")).unwrap();
    assert_ne!(replacement.id, id);
    assert_eq!(
        session.connection().await.unwrap()["connections"],
        json!([])
    );
}

#[test]
fn old_workspace_is_never_upgraded_in_place() {
    let dir = tempfile::tempdir().unwrap();
    for version in [1, 2] {
        let path = dir.path().join(format!("workspace-{version}"));
        Connection::open(&path).unwrap().execute_batch(&format!("PRAGMA application_id=0x44425350;PRAGMA user_version={version};CREATE TABLE preserved(id INTEGER);")).unwrap();
        let original = std::fs::read(&path).unwrap();
        assert!(Store::open(path.clone()).is_err());
        assert!(Store::open_for_agent(path.clone()).is_err());
        assert_eq!(original, std::fs::read(path).unwrap());
    }
}
