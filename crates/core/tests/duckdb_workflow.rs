use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use dbspoke_core::{Cell, FileDriver, ProfileInput, Store, duck};
use tempfile::tempdir;

#[tokio::test]
async fn verifies_duckdb_file_catalog_queries_grid_transactions_and_read_only() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("测试.duckdb");
    duck::initialize_file(&path).unwrap();
    assert!(path.is_file());
    let fixture = duckdb::Connection::open(&path).unwrap();
    fixture
        .execute_batch(
            "CREATE SCHEMA work;
        CREATE TABLE work.items (id INTEGER PRIMARY KEY, name VARCHAR, payload BLOB,
            cost DECIMAL(38, 6), upper_name VARCHAR GENERATED ALWAYS AS (upper(name)));
        CREATE INDEX item_name ON work.items (name);
        INSERT INTO work.items (id, name, payload, cost) VALUES
            (1, '甲', from_hex('00ff'), 123456789012345678901234.012345),
            (2, NULL, NULL, NULL);
        CREATE VIEW work.visible AS SELECT id, name FROM work.items;",
        )
        .unwrap();
    drop(fixture);
    let workspace = directory.path().join("workspace.sqlite3");
    let store = Store::open(workspace.clone()).unwrap();
    let input = ProfileInput {
        name: "DuckDB fixture".into(),
        path: path.to_string_lossy().into_owned(),
        read_only: false,
        file_driver: FileDriver::Duckdb,
    };
    store.test(&input).unwrap();
    let profile = store.save(None, input).unwrap();
    let store = Store::open(workspace).unwrap();
    assert_eq!(
        store.get(&profile.id).unwrap().file_driver,
        FileDriver::Duckdb
    );
    let duplicate = store.duplicate(&profile.id).await.unwrap();
    assert_eq!(duplicate.file_driver, FileDriver::Duckdb);
    assert!(
        duck::schemas(&profile)
            .unwrap()
            .contains(&"work".to_owned())
    );
    assert_eq!(duck::objects(&profile, Some("work")).unwrap().len(), 2);
    assert_eq!(duck::describe(&profile, "work", "items").unwrap().len(), 5);
    assert_eq!(duck::indexes(&profile, "work", "items").unwrap().len(), 2);
    assert!(
        duck::catalog(&profile)
            .unwrap()
            .fields
            .iter()
            .any(|field| field.name == "upper_name")
    );

    let mut session = duck::Session::open(&profile).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let run = |session: &mut duck::Session, sql| {
        session
            .execute(sql, Arc::clone(&stop), &mut |_, _, _| {})
            .unwrap()
    };
    let output = run(
        &mut session,
        "SELECT '甲;乙' AS name;\r\nSELECT 42 AS n; -- comment",
    );
    assert_eq!(output.error, None);
    assert_eq!(output.results.len(), 2);
    assert_eq!(output.results[0].rows[0][0].display(), "甲;乙");
    assert_eq!(output.results[1].rows[0][0].display(), "42");
    let prefix = format!("BEGIN; {}", "SELECT 1;".repeat(63));
    let output = run(&mut session, prefix.as_str());
    assert_eq!(output.error, None);
    assert!(!output.results_truncated);
    assert_eq!(output.results.len(), 64);
    session.rollback().unwrap();
    let script = format!(
        "{prefix} CREATE TABLE work.late_insert (id BIGINT); INSERT INTO work.late_insert VALUES (7) RETURNING id; COMMIT;"
    );
    let output = run(&mut session, script.as_str());
    assert_eq!(output.error, None);
    assert!(output.results_truncated);
    assert_eq!(output.results.len(), 64);
    assert_eq!(output.completed_statements, Some(67));
    assert_eq!(output.stopped_at_statement, None);
    assert!(!session.in_transaction());
    let mut observer = duck::Session::open(&duplicate).unwrap();
    assert_eq!(
        run(&mut observer, "SELECT id FROM work.late_insert").results[0].rows[0][0].display(),
        "7"
    );
    drop(observer);
    let output = run(
        &mut session,
        "SELECT NULL, repeat('a', 8), 123456789012345678901234.012345,
            340282366920938463463374607431768211455::UHUGEINT; SELECT * FROM range(6000)",
    );
    assert_eq!(output.error, None);
    assert!(matches!(output.results[0].rows[0][0], Cell::Null));
    assert_eq!(
        output.results[0].rows[0][2].display(),
        "123456789012345678901234.012345"
    );
    assert!(matches!(
        &output.results[0].rows[0][3],
        Cell::Integer(value) if value == "340282366920938463463374607431768211455"
    ));
    assert_eq!(output.results[1].rows.len(), 5000);
    assert!(output.results[1].truncated);
    let output = run(
        &mut session,
        "BEGIN; UPDATE work.items SET name = '临时' WHERE id = 1",
    );
    assert_eq!(output.error, None);
    assert!(session.in_transaction());
    let mut observer = duck::Session::open(&duplicate).unwrap();
    assert_eq!(
        run(&mut observer, "SELECT name FROM work.items WHERE id = 1").results[0].rows[0][0]
            .display(),
        "甲"
    );
    assert_eq!(
        run(&mut session, "SELECT name FROM work.items WHERE id = 1").results[0].rows[0][0]
            .display(),
        "临时"
    );
    session.rollback().unwrap();
    assert!(!session.in_transaction());
    assert_eq!(
        run(&mut session, "SELECT name FROM work.items WHERE id = 1").results[0].rows[0][0]
            .display(),
        "甲"
    );
    let output = run(
        &mut session,
        "BEGIN; UPDATE work.items SET name = '待回滚' WHERE id = 1;
         INSERT INTO work.items (id) VALUES (1);",
    );
    assert!(output.error.is_some());
    assert_eq!(output.completed_statements, Some(2));
    assert_eq!(output.stopped_at_statement, Some(3));
    assert!(session.in_transaction());
    assert!(session.transaction_aborted());
    let commit = run(&mut session, "-- 提交前的注释\nEND TRANSACTION;");
    assert_eq!(
        commit.error.as_deref(),
        Some("DuckDB 事务已中止，请先回滚事务。")
    );
    assert!(session.in_transaction());
    session.rollback().unwrap();
    assert!(!session.in_transaction());
    assert!(!session.transaction_aborted());
    assert_eq!(
        run(&mut session, "SELECT name FROM work.items WHERE id = 1").results[0].rows[0][0]
            .display(),
        "甲"
    );
    let output = run(
        &mut session,
        "CREATE TABLE bulk (id BIGINT);
        INSERT INTO bulk SELECT * FROM range(5100) RETURNING id; SELECT count(*) FROM bulk",
    );
    assert_eq!(output.error, None);
    assert!(output.results[1].truncated);
    assert_eq!(output.results[2].rows[0][0].display(), "5100");
    assert_eq!(
        run(&mut observer, "SELECT count(*) FROM bulk").results[0].rows[0][0].display(),
        "5100"
    );
    drop(observer);

    std::thread::scope(|scope| {
        let stop = Arc::clone(&stop);
        scope.spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(80));
            stop.store(true, Ordering::Relaxed);
        });
        let output = run(
            &mut session,
            "SELECT sum(a.i * b.i) FROM range(10000000) AS a(i), range(1000000) AS b(i); DELETE FROM work.items",
        );
        assert!(output.cancelled, "{:?}", output.error);
        assert_eq!(output.completed_statements, Some(0));
        assert_eq!(output.stopped_at_statement, Some(1));
    });
    stop.store(false, Ordering::Relaxed);
    assert_eq!(
        run(&mut session, "SELECT count(*) FROM work.items").results[0].rows[0][0].display(),
        "2"
    );
    drop(session);

    let page = duck::browse(&profile, "work", "items", 0).unwrap();
    let page = serde_json::to_value(page).unwrap();
    assert_eq!(page["editable"], true);
    assert_eq!(page["columns"][4]["writable"], false);
    assert_eq!(page["rows"][0][2]["value"], "0x00ff");
    let columns = ["id", "name", "payload", "cost", "upper_name"].map(str::to_owned);
    let changes = serde_json::from_value(serde_json::json!([
        {"kind": "update", "original": page["rows"][0], "values": [{"column": 1, "value": {"type": "text", "value": "改"}}]},
        {"kind": "delete", "original": page["rows"][1]},
        {"kind": "insert", "values": [{"column": 0, "value": {"type": "integer", "value": "3"}}]}
    ])).unwrap();
    assert_eq!(
        duck::apply_changes(&profile, "work", "items", &columns, changes).unwrap(),
        3
    );
    let changes = serde_json::from_value(serde_json::json!([
        {"kind": "insert", "values": [{"column": 0, "value": {"type": "integer", "value": "4"}}]},
        {"kind": "delete", "original": page["rows"][0]}
    ]))
    .unwrap();
    assert!(matches!(
        duck::apply_changes(&profile, "work", "items", &columns, changes),
        Err(dbspoke_core::Error::GridChange { index: 1, .. })
    ));
    let fresh = serde_json::to_value(duck::browse(&profile, "work", "items", 0).unwrap()).unwrap();
    assert_eq!(fresh["rows"][0][1]["value"], "改");
    assert_eq!(fresh["rows"][1][0]["value"], "3");
    assert_eq!(fresh["rows"].as_array().unwrap().len(), 2);

    let input = ProfileInput {
        name: "只读".into(),
        path: profile.path,
        read_only: true,
        file_driver: FileDriver::Duckdb,
    };
    let profile = store.save(None, input).unwrap();
    let mut session = duck::Session::open(&profile).unwrap();
    assert!(run(&mut session, "DELETE FROM work.items").error.is_some());
    assert!(
        run(&mut session, "SELECT count(*) FROM work.items")
            .error
            .is_none()
    );
    assert!(duck::apply_changes(&profile, "work", "items", &columns, Vec::new()).is_err());
}

#[test]
fn query_sessions_resolve_tables_in_their_selected_duckdb_schema() {
    let directory = tempdir().unwrap();
    let path = directory.path().join("schema.duckdb");
    let fixture = duckdb::Connection::open(&path).unwrap();
    fixture
        .execute_batch(
            r#"CREATE SCHEMA "点.""号";
               CREATE TABLE main.items AS SELECT 'main' AS note;
               CREATE TABLE "点.""号".items AS SELECT 'selected' AS note;"#,
        )
        .unwrap();
    drop(fixture);
    let store = Store::open(directory.path().join("workspace.sqlite3")).unwrap();
    let profile = store
        .save(
            None,
            ProfileInput {
                name: "DuckDB schema fixture".into(),
                path: path.to_string_lossy().into_owned(),
                read_only: true,
                file_driver: FileDriver::Duckdb,
            },
        )
        .unwrap();

    let mut main = duck::Session::open(&profile).unwrap();
    let mut selected = duck::Session::open_in_schema(&profile, Some(r#"点."号"#)).unwrap();
    let note = |session: &mut duck::Session| {
        session
            .execute("SELECT note FROM items", Arc::default(), &mut |_, _, _| {})
            .unwrap()
            .results[0]
            .rows[0][0]
            .display()
            .to_owned()
    };
    assert_eq!(note(&mut selected), "selected");
    assert_eq!(note(&mut main), "main");
    assert!(duck::Session::open_in_schema(&profile, Some("missing")).is_err());
}
