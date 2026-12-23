use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dbspoke_core::{
    Cell, Profile, ProfileInput, SqliteCatalog, SqliteSession, Store, execute, objects,
    sql_catalog, sqlite_current_statement, sqlite_indexes, write_csv,
};
use rusqlite::Connection;
use serde_json::json;

#[test]
fn sqlite_catalog_releases_snapshots_and_checks_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.db");
    let db = Connection::open(&path).unwrap();
    db.busy_timeout(Duration::ZERO).unwrap();
    db.execute_batch("CREATE TABLE a(id INTEGER); CREATE TABLE b(label TEXT);")
        .unwrap();
    let profile = Profile::sqlite(
        "1".into(),
        "测试".into(),
        path.to_string_lossy().into(),
        false,
    );
    let mut reader = SqliteCatalog::open(&profile).unwrap();
    let tables = ["b".into(), "a".into()];
    let columns = reader.describe(&profile, &tables).unwrap();
    assert_eq!(columns[0][0].name, "label");
    assert_eq!(columns[1][0].name, "id");
    db.execute_batch("ALTER TABLE a ADD COLUMN newer TEXT;")
        .unwrap();
    assert_eq!(
        reader.describe(&profile, &tables).unwrap()[1][1].name,
        "newer"
    );
    assert!(
        reader
            .describe(&profile, &["a".into(), "missing".into()])
            .is_err()
    );
    db.execute_batch("ALTER TABLE b ADD COLUMN extra TEXT;")
        .unwrap();
    assert_eq!(
        reader.describe(&profile, &tables).unwrap()[0][1].name,
        "extra"
    );
    assert!(reader.describe(&profile, &[]).is_err());
    assert!(reader.describe(&profile, &vec!["a".into(); 21]).is_err());
    let mut other = profile.clone();
    other.id = "2".into();
    assert!(reader.describe(&other, &tables).is_err());
    other = profile.clone();
    other.path.push_str(".new");
    assert!(reader.describe(&other, &tables).is_err());
    drop(db);
    let old = dir.path().join("old.db");
    #[cfg(windows)]
    {
        assert!(std::fs::rename(&path, &old).is_err());
        drop(reader);
        std::fs::rename(&path, &old).unwrap();
    }
    #[cfg(unix)]
    {
        std::fs::rename(&path, &old).unwrap();
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE a(replaced INTEGER)")
            .unwrap();
        let result = reader.describe(&profile, &tables[1..]);
        assert!(
            matches!(result, Err(dbspoke_core::Error::Invalid(reason)) if reason.contains("文件已变化"))
        );
        let mut fresh = SqliteCatalog::open(&profile).unwrap();
        assert_eq!(
            fresh.describe(&profile, &tables[1..]).unwrap()[0][0].name,
            "replaced"
        );
    }
}

#[tokio::test]
#[ignore = "大型 SQLite 目录和 100 × 100 授权实测，使用临时文件"]
async fn large_sqlite_grant_scope() {
    use dbspoke_core::agent::{ObjectGrant, RecordsRequest, Session, policy::Access};
    use std::time::Instant;

    println!("SQLite {}", rusqlite::version());
    for count in [500, 1000] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("catalog.db");
        let mut db = Connection::open(&path).unwrap();
        let tx = db.transaction().unwrap();
        let names: Vec<_> = (0..200).map(|n| format!("field_{n:03}")).collect();
        let columns = names[1..].join(" TEXT, ");
        for n in 0..count {
            tx.execute_batch(&format!(
                "CREATE TABLE t{n:04}(field_000 INTEGER PRIMARY KEY, {columns} TEXT);"
            ))
            .unwrap();
        }
        tx.execute_batch("INSERT INTO t0099(field_000) VALUES (42)")
            .unwrap();
        tx.commit().unwrap();
        drop(db);
        let store = Store::open(dir.path().join("workspace.db")).unwrap();
        let profile = store
            .save(
                None,
                ProfileInput {
                    name: "宽表".into(),
                    path: path.to_string_lossy().into_owned(),
                    file_driver: dbspoke_core::FileDriver::Sqlite,
                    read_only: true,
                },
            )
            .unwrap();
        let mut policy = store.agent_policy().unwrap();
        policy.settings.default_access = Access::Query;
        store
            .change_agent_policy(&policy.settings, policy.revision, true)
            .unwrap();
        let start = Instant::now();
        let tables = objects(&profile).unwrap();
        assert_eq!(tables.len(), count);
        let catalog = start.elapsed();
        let tables: Vec<_> = tables.into_iter().map(|table| table.name).collect();
        let start = Instant::now();
        let mut reader = SqliteCatalog::open(&profile).unwrap();
        for group in tables.chunks(20) {
            let fields = reader.describe(&profile, group).unwrap();
            assert_eq!(fields.len(), group.len());
            assert!(
                fields
                    .iter()
                    .all(|cols| cols.len() == 200 && cols[199].name == names[199])
            );
        }
        drop(reader);
        let all_fields = start.elapsed();
        let mut scopes: Vec<_> = (0..101)
            .map(|n| ObjectGrant {
                name: format!("t{n:04}"),
                schema: None,
                fields: names[..100].to_vec(),
                query: true,
            })
            .collect();
        let pair = |objects| {
            store.pair_agent_with_binding("大库验收".into(), profile.id.clone(), objects, true)
        };
        assert!(pair(scopes.clone()).await.is_err());
        scopes.pop();
        scopes[0].fields.push(names[100].clone());
        assert!(pair(scopes.clone()).await.is_err());
        scopes[0].fields.pop();
        let mut stale = scopes.clone();
        stale[99].fields[99] = "missing".into();
        assert!(pair(stale).await.is_err());
        assert!(store.agent_grants().unwrap().is_empty());
        assert!(store.agent_clients().unwrap().is_empty());

        let start = Instant::now();
        let pairing = pair(scopes).await.unwrap();
        let save = start.elapsed();
        let start = Instant::now();
        let status = store.agent_grant_status().unwrap();
        assert_eq!(status.len(), 1);
        assert!(status[0].effective == Access::Query);
        let snapshot = start.elapsed();
        let id = pairing.grant.id;
        let session = Session::new(store.clone(), id.clone(), pairing.token.into());
        let start = Instant::now();
        assert_eq!(session.objects(&profile.id).await.unwrap().len(), 100);
        assert_eq!(
            session
                .describe(&profile.id, None, "t0099")
                .await
                .unwrap()
                .len(),
            100
        );
        let metadata = start.elapsed();
        let mut request: RecordsRequest = serde_json::from_value(json!({
            "connection": profile.id, "object":"t0099", "fields":["field_000"]
        }))
        .unwrap();
        let start = Instant::now();
        let result = session.read(&request, 0).await.unwrap();
        let read = start.elapsed();
        assert_eq!(result.rows.len(), 1);
        assert_eq!(
            serde_json::to_value(&result.rows).unwrap()[0][0]["value"],
            "42"
        );
        request.fields.push(names[100].clone());
        assert!(session.read(&request, 0).await.is_err());
        request.fields.pop();
        assert!(session.describe(&profile.id, None, "t0100").await.is_err());
        store.revoke_agent(&id).unwrap();
        assert!(session.read(&request, 0).await.is_err());
        println!(
            "{count} × 200，目录 {catalog:?}，全字段 {all_fields:?}，100 × 100 保存 {save:?}，权限快照 {snapshot:?}，列举与描述 {metadata:?}，单行 {read:?}"
        );
    }
}

#[test]
fn exports_saved_connection_parameters_without_credential_references() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    let target = serde_json::json!({
        "driver": "postgres",
        "host": "database.example",
        "port": 5432,
        "database": "example",
        "user": "db_user",
        "tls": "verified",
        "caFile": "public-ca.pem",
        "ssh": {
            "host": "ssh.example",
            "port": 22,
            "user": "ssh_user",
            "hostFingerprint": "SHA256:test",
            "auth": {"method": "keyFile", "path": "private-key"}
        }
    });
    Connection::open(workspace)
        .unwrap()
        .execute(
            "INSERT INTO profiles (id, name, path, read_only, network, credential, ssh_credential)
             VALUES ('local-profile-id', '连接示例', '', 1, ?, 'database-secret-ref', 'ssh-secret-ref')",
            [target.to_string()],
        )
        .unwrap();

    let mut output = Vec::new();
    store
        .write_profile_export("local-profile-id", &mut output)
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&output).unwrap(),
        serde_json::json!({
            "version": 1,
            "adapter": "postgres",
            "name": "连接示例",
            "readOnly": true,
            "settings": {
                "host": "database.example",
                "port": 5432,
                "database": "example",
                "user": "db_user",
                "tls": "verified",
                "caFile": "public-ca.pem",
                "ssh": {
                    "host": "ssh.example",
                    "port": 22,
                    "user": "ssh_user",
                    "hostFingerprint": "SHA256:test",
                    "authMethod": "keyFile"
                }
            }
        })
    );
}

#[test]
fn exports_driver_settings_and_omits_rocketmq_access_keys() {
    let dir = tempfile::tempdir().unwrap();
    let workspace = dir.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    let db = Connection::open(workspace).unwrap();
    let check_export = |adapter: &str, settings: serde_json::Value| {
        let mut output = Vec::new();
        store.write_profile_export(adapter, &mut output).unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output).unwrap(),
            json!({"version": 1, "adapter": adapter, "name": "示例", "readOnly": true, "settings": settings})
        );
    };
    for (adapter, endpoint, options) in [
        ("meilisearch", "http://localhost:7700", json!({})),
        (
            "chroma",
            "https://example.org/",
            json!({"namespace": "tenant", "database": "docs", "user": "reader"}),
        ),
        (
            "rocketmq",
            "rocketmq://localhost:9876",
            json!({"namespace": "sample", "database": "rocketmq://localhost:8080"}),
        ),
    ] {
        let mut settings = options;
        settings["endpoint"] = json!(endpoint);
        settings["caFile"] = json!(null);
        let mut target = settings.clone();
        if adapter != "meilisearch" {
            target["engine"] = json!(adapter);
        }
        if adapter == "rocketmq" {
            target["user"] = json!("test-access-key");
        }
        db.execute(
            "INSERT INTO profiles (id, name, path, read_only, meilisearch, credential)
             VALUES (?, '示例', '', 1, ?, 'test-secret-ref')",
            [adapter, &target.to_string()],
        )
        .unwrap();
        check_export(adapter, settings);
    }
    for (adapter, mut settings) in [
        ("gbase8s", json!({"serverName": "gbaseserver"})),
        (
            "hive",
            json!({"hiveTransport": "http", "hiveHttpPath": "/sql"}),
        ),
        (
            "influxdb",
            json!({"influx": {"version": "2", "organization": "team"}}),
        ),
    ] {
        settings.as_object_mut().unwrap().extend([
            ("host".into(), json!("example.org")),
            ("port".into(), json!(8080)),
            ("user".into(), json!("reader")),
            ("database".into(), json!("db")),
            ("tls".into(), json!("disabled")),
            ("caFile".into(), json!(null)),
            ("ssh".into(), json!(null)),
        ]);
        let mut target = settings.clone();
        target["driver"] = json!(adapter);
        db.execute(
            "INSERT INTO profiles (id, name, path, read_only, network, credential)
             VALUES (?, '示例', '', 1, ?, 'test-secret-ref')",
            [adapter, &target.to_string()],
        )
        .unwrap();
        check_export(adapter, settings);
    }
}

#[test]
fn csv_text_payload_preserves_cell_output() {
    let columns = ["n", "n", "金额", "小数", "数据", "说明", "空"].map(String::from);
    let cells = vec![
        Cell::Null,
        Cell::Integer("9223372036854775807".into()),
        Cell::Decimal("100.0000000000000001".into()),
        Cell::Real("-0.0".into()),
        Cell::Blob("00ff".into()),
        Cell::Text("汉字,\"引号\"\r\n下一行".into()),
        Cell::Text(String::new()),
    ];
    let values: Vec<String> = cells.iter().map(|cell| cell.display().to_owned()).collect();
    let mut typed = Vec::new();
    let mut compact = Vec::new();
    write_csv(&mut typed, &columns, &[cells]).unwrap();
    write_csv(&mut compact, &columns, &[values]).unwrap();
    assert_eq!(compact, typed);
    let mut reader = csv::Reader::from_reader(compact.as_slice());
    assert_eq!(
        reader.headers().unwrap().iter().collect::<Vec<_>>(),
        columns
    );
    let row = reader.records().next().unwrap().unwrap();
    assert_eq!(&row[5], "汉字,\"引号\"\r\n下一行");
    assert!(write_csv(Vec::new(), &columns, &[vec!["缺列"]]).is_err());
}

#[test]
fn selects_complete_sqlite_trigger_at_utf16_cursor() {
    let trigger = "CREATE TRIGGER log_insert AFTER INSERT ON items BEGIN
      INSERT INTO log VALUES ('中文😀;');
      UPDATE log SET note = note || ';';
    END;";
    let script = format!("SELECT '起点😀;';\n{trigger}\n/* 分号; */ SELECT 2\n-- 末尾;");
    let offset = |needle: &str| {
        script[..script.find(needle).unwrap()]
            .encode_utf16()
            .count()
    };

    assert_eq!(
        sqlite_current_statement(&script, offset("UPDATE")).unwrap(),
        trigger
    );
    assert_eq!(
        sqlite_current_statement(&script, offset("SELECT 2")).unwrap(),
        "/* 分号; */ SELECT 2\n-- 末尾;"
    );
    assert_eq!(
        sqlite_current_statement("SELECT 1;; -- 末尾;", 999).unwrap(),
        "SELECT 1;"
    );

    let db = Connection::open_in_memory().unwrap();
    db.execute_batch("CREATE TABLE items (id INTEGER); CREATE TABLE log (note TEXT);")
        .unwrap();
    db.execute_batch(&sqlite_current_statement(&script, offset("UPDATE")).unwrap())
        .unwrap();
    db.execute_batch("INSERT INTO items VALUES (1);").unwrap();
    assert_eq!(
        db.query_row("SELECT note FROM log", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "中文😀;;"
    );
}

#[tokio::test]
async fn verifies_saved_connections_queries_exports_and_write_protection() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite3");
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
         INSERT INTO items VALUES (1, 'one');
         CREATE VIEW names AS SELECT name FROM items;
         CREATE TABLE \"目录.项目\" (\"字\"\"段\" TEXT);
         CREATE UNIQUE INDEX \"字.索引\" ON \"目录.项目\" (\"字\"\"段\");",
        )
        .unwrap();
    let store = Store::open(dir.path().join("workspace.sqlite3")).unwrap();
    let profile = store
        .save(
            None,
            ProfileInput {
                name: "Example".into(),
                path: path.to_string_lossy().into_owned(),
                read_only: false,
                file_driver: dbspoke_core::FileDriver::Sqlite,
            },
        )
        .unwrap();
    assert_eq!(store.list().unwrap()[0].id, profile.id);
    let duplicate = store.duplicate(&profile.id).await.unwrap();
    assert_ne!(duplicate.id, profile.id);
    assert_eq!(duplicate.path, profile.path);
    assert_eq!(duplicate.read_only, profile.read_only);
    store.delete(&duplicate.id).unwrap();
    assert_eq!(store.get(&profile.id).unwrap().path, profile.path);
    assert!(
        objects(&profile)
            .unwrap()
            .iter()
            .any(|object| object.kind == "view")
    );
    let catalog = sql_catalog(&profile).unwrap();
    assert_eq!(catalog.default_schema.as_deref(), Some("main"));
    assert!(catalog.fields.iter().any(|field| {
        field.schema == "main" && field.table == "目录.项目" && field.name == "字\"段"
    }));
    let indexes = sqlite_indexes(&profile, "目录.项目").unwrap();
    assert_eq!(indexes.len(), 1);
    assert_eq!(indexes[0].name, "字.索引");
    assert!(indexes[0].unique && !indexes[0].primary_key);
    let out = execute(
        &profile,
        "UPDATE items SET name = 'a,b' WHERE id = 1;
         SELECT name AS field, 9223372036854775807 AS field, NULL FROM items;",
        Arc::default(),
    )
    .unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    assert_eq!(out.results[0].affected, Some(1));
    let result = &out.results[1];
    assert_eq!(result.columns, ["field", "field", "NULL"]);
    assert!(matches!(&result.rows[0][1], Cell::Integer(value) if value == "9223372036854775807"));
    assert!(matches!(result.rows[0][2], Cell::Null));
    let mut csv = Vec::new();
    write_csv(&mut csv, &result.columns, &result.rows).unwrap();
    assert_eq!(
        String::from_utf8(csv).unwrap(),
        "field,field,NULL\n\"a,b\",9223372036854775807,\n"
    );

    let rollback = execute(&profile, "BEGIN; DELETE FROM items;", Arc::default()).unwrap();
    assert!(rollback.rolled_back);
    let mut read_only = profile;
    read_only.read_only = true;
    let rejected = execute(&read_only, "DELETE FROM items;", Arc::default()).unwrap();
    assert!(rejected.error.is_some());
    let check = execute(&read_only, "SELECT name FROM names;", Arc::default()).unwrap();
    assert!(matches!(&check.results[0].rows[0][0], Cell::Text(value) if value == "a,b"));
    store.delete(&read_only.id).unwrap();
    assert!(store.get(&read_only.id).is_err());
}

#[test]
fn cancels_long_queries_and_caps_returned_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("data.sqlite3");
    Connection::open(&path).unwrap();
    let profile = Profile::sqlite(
        "1".into(),
        "Example".into(),
        path.to_string_lossy().into_owned(),
        true,
    );
    let stop = Arc::new(AtomicBool::new(false));
    std::thread::scope(|scope| {
        let started = Arc::clone(&stop);
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            started.store(true, Ordering::Relaxed);
        });
        let out = execute(
            &profile,
            "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n) SELECT sum(i) FROM n;",
            stop,
        )
        .unwrap();
        assert!(out.cancelled, "{:?}", out.error);
        assert!(out.error.is_none());
    });
    let mut session = SqliteSession::open(&profile).unwrap();
    let mut received = 0;
    let capped = session
        .execute_with_batches(
            "WITH RECURSIVE n(i) AS (VALUES(0) UNION ALL SELECT i+1 FROM n WHERE i<5001) SELECT i FROM n;",
            Arc::default(),
            &mut |index, result, range| {
                assert_eq!(index, 0);
                assert_eq!(range.start, received);
                assert!(range.len() <= 128);
                received = range.end;
                assert_eq!(received, result.rows.len());
            },
        )
        .unwrap();
    assert!(capped.results[0].truncated);
    assert_eq!(received, 5_000);
    assert_eq!(capped.results[0].rows.len(), 5_000);
}

#[test]
fn sqlite_script_commits_after_the_result_set_limit() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("script.sqlite3");
    let observer = Connection::open(&path).unwrap();
    observer
        .execute("CREATE TABLE items (id INTEGER)", [])
        .unwrap();
    let profile = Profile::sqlite(
        "1".into(),
        "Example".into(),
        path.to_string_lossy().into_owned(),
        false,
    );
    let mut session = SqliteSession::open(&profile).unwrap();
    let prefix = format!("BEGIN; {}", "SELECT 1;".repeat(63));
    let at_limit = session.execute(&prefix, Arc::default()).unwrap();
    assert_eq!(at_limit.error, None);
    assert!(!at_limit.results_truncated);
    assert_eq!(at_limit.results.len(), 64);
    assert_eq!(at_limit.completed_statements, Some(64));
    assert_eq!(at_limit.stopped_at_statement, None);
    session.execute("ROLLBACK", Arc::default()).unwrap();

    let script = format!("{prefix} INSERT INTO items VALUES (1) RETURNING id; COMMIT;");
    let output = session.execute(&script, Arc::default()).unwrap();
    assert_eq!(output.error, None);
    assert!(output.results_truncated);
    assert_eq!(output.results.len(), 64);
    assert_eq!(output.completed_statements, Some(66));
    assert_eq!(output.stopped_at_statement, None);
    assert_eq!(
        observer
            .query_row("SELECT id FROM items", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );

    let script = format!(
        "{} SELECT abs(-9223372036854775808); INSERT INTO items VALUES (2);",
        "SELECT 1;".repeat(64)
    );
    let output = session.execute(&script, Arc::default()).unwrap();
    assert!(
        output
            .error
            .as_deref()
            .is_some_and(|error| error.contains("integer overflow"))
    );
    assert_eq!(output.completed_statements, Some(64));
    assert_eq!(output.stopped_at_statement, Some(65));
    assert!(output.results_truncated);
    assert_eq!(
        observer
            .query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn sqlite_transactions_span_runs_and_release_uncommitted_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("transactions.sqlite3");
    let observer = Connection::open(&path).unwrap();
    observer
        .execute_batch("CREATE TABLE items (id INTEGER PRIMARY KEY)")
        .unwrap();
    let profile = Profile::sqlite(
        "one".into(),
        "Test".into(),
        path.to_str().unwrap().into(),
        false,
    );
    let mut session = SqliteSession::open(&profile).unwrap();
    let run = |session: &mut SqliteSession, sql: &str| {
        let result = session.execute(sql, Arc::default()).unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        result
    };
    let persisted = || {
        observer
            .query_row("SELECT count(*) FROM items", [], |row| row.get::<_, i64>(0))
            .unwrap()
    };

    run(&mut session, "BEGIN; INSERT INTO items VALUES (1)");
    assert!(session.in_transaction());
    assert_eq!(persisted(), 0);
    assert!(
        session
            .execute("INSERT INTO items VALUES (1)", Arc::default())
            .unwrap()
            .error
            .is_some()
    );
    assert!(session.in_transaction());
    let local = run(&mut session, "SELECT id FROM items");
    assert!(matches!(&local.results[0].rows[0][0], Cell::Integer(id) if id == "1"));
    run(&mut session, "COMMIT");
    assert!(!session.in_transaction());
    assert_eq!(persisted(), 1);

    run(&mut session, "BEGIN; INSERT INTO items VALUES (2)");
    let cancelled = session
        .execute(
            "INSERT INTO items VALUES (3)",
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    assert!(cancelled.cancelled);
    assert_eq!(cancelled.completed_statements, Some(0));
    assert_eq!(cancelled.stopped_at_statement, Some(1));
    assert!(session.in_transaction());
    session.rollback().unwrap();
    assert!(!session.in_transaction());
    assert_eq!(persisted(), 1);

    run(&mut session, "SAVEPOINT pending; DELETE FROM items");
    assert!(session.in_transaction());
    drop(session);
    assert_eq!(persisted(), 1);
}
