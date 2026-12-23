mod support;

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use dbspoke_core::{
    Cell, Change, NetworkCredentials, NetworkInput, NetworkSession, Store, TlsMode,
    agent::{ObjectGrant, RecordsRequest, Session},
    apply_network_changes, parse_network_dsn, parse_network_uri,
};

#[tokio::test]
#[ignore = "requires Oracle TLS fixture and private test CA"]
async fn verifies_tls_trust() {
    let mut target = parse_network_uri("oracle://dbspoke@127.0.0.1:31523/FREEPDB1")
        .unwrap()
        .target;
    target.tls = TlsMode::Verified;
    let ca = std::env::var_os("DBSPOKE_TEST_ORACLE_CA").unwrap();
    let credentials =
        NetworkCredentials::from_password(&std::env::var("DBSPOKE_ORACLE_PASSWORD").unwrap());
    target.ca_file = Some(ca.into());
    target.test(&credentials).await.unwrap();
    target.ca_file = None;
    assert!(target.test(&credentials).await.is_err());
    target.ca_file = Some(std::env::var_os("DBSPOKE_TEST_ORACLE_CA").unwrap().into());
    target.host = "localhost".into();
    assert!(target.test(&credentials).await.is_err());
}

#[tokio::test]
#[ignore = "requires a dedicated Oracle Free fixture and the Oracle Thin worker"]
async fn connects_browses_edits_and_cancels() {
    oracle_workbench(
        concat!(
            "(DESCRIPTION=(ADDRESS_LIST=(ADDRESS=(PROTOCOL=TCP)(HOST=127.0.0.1)(PORT=31521)))",
            "(CONNECT_DATA=(SERVICE_NAME=FREEPDB1)))?user=dbspoke",
        ),
        "DBSPOKE_ORACLE_PASSWORD",
        true,
    )
    .await;
}

#[tokio::test]
#[ignore = "requires a dedicated OceanBase Oracle tenant with a TNS listener"]
async fn oceanbase_tns_workbench() {
    let uri = std::env::var("DBSPOKE_TEST_OCEANBASE_TNS_URI").unwrap();
    assert_eq!(
        parse_network_uri(&uri).unwrap().target.driver,
        dbspoke_core::Driver::OceanbaseOracle
    );
    oracle_workbench(&uri, "DBSPOKE_TEST_OCEANBASE_TNS_PASSWORD", false).await;
}

async fn oracle_workbench(uri: &str, password_env: &str, verify_agent: bool) {
    let target = parse_network_dsn(uri, None).unwrap().target;
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    support::allow_query_grants(&store);
    let input = NetworkInput {
        name: "Oracle fixture".into(),
        read_only: false,
        target: target.clone(),
        password: Some(std::env::var(password_env).unwrap()),
        ssh_secret: None,
    };
    let saved = store.save_network(None, input).await.unwrap();
    let profile = Store::open(path.clone()).unwrap().get(&saved.id).unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let schema = target
        .sql_catalog(credentials())
        .await
        .unwrap()
        .default_schema
        .expect("Oracle fixture has a current schema");
    let execute = |sql| target.execute(credentials(), sql, false, Arc::default());
    let table = format!("DBS_{}", uuid::Uuid::new_v4().simple()).to_uppercase();
    let count = format!("SELECT COUNT(*) FROM {table}");
    let setup = format!(
        "CREATE TABLE {table} (ID NUMBER(22,3) PRIMARY KEY, NOTE VARCHAR2(100), BYTES RAW(16), MEMO CLOB, CONTENT BLOB)"
    );
    let prefix = "SELECT 1 FROM DUAL;".repeat(64);
    let script = format!("{prefix} INSERT INTO {table} (ID) VALUES (9); COMMIT;");
    let cleanup = format!("DELETE FROM {table} WHERE ID = 9; COMMIT;");
    let change_row = |value: serde_json::Value| serde_json::from_value::<Change>(value).unwrap();
    let out = execute(&setup).await.unwrap();
    assert!(out.error.is_none(), "{:?}", out.error);
    let outcome = async {
        assert!(
            target
                .schemas(credentials())
                .await
                .unwrap()
                .contains(&schema)
        );
        assert!(
            target
                .schema_objects(credentials(), Some(&schema))
                .await
                .unwrap()
                .iter()
                .any(|object| object.name == table)
        );
        assert_eq!(
            target
                .describe(credentials(), &schema, &table)
                .await
                .unwrap()
                .len(),
            5
        );
        assert!(
            target
                .indexes(credentials(), &schema, &table)
                .await
                .unwrap()[0]
                .primary_key
        );
        assert!(
            target
                .sql_catalog(credentials())
                .await
                .unwrap()
                .fields
                .iter()
                .any(|field| field.table == table)
        );

        let result = execute(
            "SELECT LEVEL AS N FROM DUAL CONNECT BY LEVEL <= 275; SELECT q'[中文;]' FROM DUAL;",
        )
        .await
        .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(result.results.len(), 2);
        assert_eq!(result.results[0].rows.len(), 275);
        for (index, row) in result.results[0].rows.iter().enumerate() {
            assert_eq!(row[0].display(), (index + 1).to_string());
        }
        assert_eq!(result.results[1].rows[0][0].display(), "中文;");

        let result = execute(&prefix).await.unwrap();
        assert_eq!(result.error, None);
        assert!(!result.results_truncated);
        assert_eq!(result.results.len(), 64);
        let result = execute(&script).await.unwrap();
        assert_eq!(result.error, None);
        assert!(result.results_truncated);
        assert_eq!(result.results.len(), 64);
        assert_eq!(
            execute(&count).await.unwrap().results[0].rows[0][0].display(),
            "1"
        );
        assert_eq!(execute(&cleanup).await.unwrap().error, None);

        let names = ["ID", "NOTE", "BYTES", "MEMO", "CONTENT"].map(str::to_owned);
        let changes = vec![change_row(serde_json::json!({"kind":"insert","values":[
            {"column":0,"value":{"type":"decimal","value":"9007199254740993.001"}},
            {"column":1,"value":{"type":"text","value":"中文"}},
            {"column":2,"value":{"type":"blob","value":"0x00ff"}},
            {"column":3,"value":{"type":"text","value":"备注"}},
            {"column":4,"value":{"type":"blob","value":"0xcafe"}}
        ]}))];
        assert_eq!(
            apply_network_changes(&profile, &schema, &table, &names, changes)
                .await
                .unwrap(),
            1
        );
        let browse = || target.browse(credentials(), &schema, &table, 0, false);
        let page = serde_json::to_value(browse().await.unwrap()).unwrap();
        assert_eq!(page["editable"], true);
        assert_eq!(page["rows"][0][0]["value"], "9007199254740993.001");
        assert_eq!(page["rows"][0][1]["value"], "中文");
        assert_eq!(page["rows"][0][2]["value"], "0x00ff");
        assert_eq!(page["rows"][0][3]["value"], "备注");
        assert_eq!(page["rows"][0][4]["value"], "0xcafe");
        let original = &page["rows"][0];
        let update = change_row(
            serde_json::json!({"kind":"update","original":original,"values":[
                {"column":1,"value":{"type":"text","value":"已编辑"}}
            ]}),
        );
        assert_eq!(
            apply_network_changes(&profile, &schema, &table, &names, vec![update])
                .await
                .unwrap(),
            1
        );
        let delete = |row: &serde_json::Value| {
            change_row(serde_json::json!({"kind":"delete","original":row}))
        };
        let conflict =
            apply_network_changes(&profile, &schema, &table, &names, vec![delete(original)])
                .await
                .unwrap_err();
        assert!(conflict.to_string().contains("行已变化"));
        let page = serde_json::to_value(browse().await.unwrap()).unwrap();
        assert_eq!(page["rows"][0][1]["value"], "已编辑");
        assert_eq!(
            apply_network_changes(
                &profile,
                &schema,
                &table,
                &names,
                vec![delete(&page["rows"][0])]
            )
            .await
            .unwrap(),
            1
        );

        let mut writer = NetworkSession::open(target.clone(), credentials(), false, Arc::default())
            .await
            .unwrap()
            .unwrap();
        let out = writer
            .execute("SET TRANSACTION READ WRITE", Arc::default())
            .await
            .unwrap();
        assert!(out.error.is_none(), "{:?}", out.error);
        assert!(writer.in_transaction());
        let insert = format!("INSERT INTO {table} (ID) VALUES (1)");
        for (terminal, expected) in [("ROLLBACK", "0"), ("COMMIT", "1")] {
            let out = writer.execute(&insert, Arc::default()).await.unwrap();
            assert!(out.error.is_none(), "{:?}", out.error);
            assert!(writer.in_transaction());
            assert_eq!(
                execute(&count).await.unwrap().results[0].rows[0][0].display(),
                "0"
            );
            let out = writer.execute(terminal, Arc::default()).await.unwrap();
            assert!(out.error.is_none(), "{:?}", out.error);
            assert!(!writer.in_transaction());
            assert_eq!(
                execute(&count).await.unwrap().results[0].rows[0][0].display(),
                expected
            );
        }
        let stop: Arc<std::sync::atomic::AtomicBool> = Arc::default();
        let sleep = format!(
            "SELECT SUM(SQRT(LEVEL)) FROM DUAL CONNECT BY LEVEL <= 1000000000; DELETE FROM {table}"
        );
        let (out, ()) = tokio::join!(writer.execute(&sleep, Arc::clone(&stop)), async {
            tokio::time::sleep(Duration::from_millis(400)).await;
            stop.store(true, Ordering::Relaxed);
        });
        let out = out.unwrap();
        assert!(
            out.cancelled,
            "Oracle cancellation: {:?}, state unknown: {}",
            out.error, out.outcome_unknown
        );
        assert_eq!(
            writer
                .execute(&count, Arc::default())
                .await
                .unwrap()
                .results[0]
                .rows[0][0]
                .display(),
            "1"
        );
        writer.close().await.unwrap();
        let read = target
            .execute(
                credentials(),
                &format!("SELECT 1 FROM DUAL; DELETE FROM {table}"),
                true,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(read.error.is_some() && read.results.is_empty());
        let read = target
            .execute(credentials(), &count, true, Arc::default())
            .await
            .unwrap();
        assert!(matches!(
            read.results[0].rows[0][0],
            Cell::Decimal(_) | Cell::Integer(_)
        ));

        if !verify_agent {
            return;
        }
        let pair = store
            .pair_agent(
                "Oracle fixture".into(),
                saved.id.clone(),
                vec![ObjectGrant {
                    name: table.clone(),
                    schema: Some(schema.clone()),
                    fields: vec!["ID".into()],
                    query: true,
                }],
            )
            .await
            .unwrap();
        let session = Session::new(
            Store::open(path.clone()).unwrap(),
            pair.grant.id.clone(),
            pair.token.into(),
        );
        let request =
            |value: serde_json::Value| serde_json::from_value::<RecordsRequest>(value).unwrap();
        let mut allowed = serde_json::json!({"connection":saved.id,"schema":schema,"object":table,"fields":["ID"],"limit":1});
        let page = session.read(&request(allowed.clone()), 0).await.unwrap();
        assert_eq!(page.rows[0][0].display(), "1");
        for (key, value) in [
            ("fields", serde_json::json!(["NOTE"])),
            (
                "equals",
                serde_json::json!([{"field":"NOTE","value":{"type":"null"}}]),
            ),
            ("sort", serde_json::json!([{"field":"NOTE"}])),
        ] {
            let mut denied = allowed.clone();
            denied[key] = value;
            assert!(session.read(&request(denied), 0).await.is_err());
        }
        allowed["equals"] =
            serde_json::json!([{"field":"ID","value":{"type":"integer","value":"1"}}]);
        assert_eq!(
            session
                .read(&request(allowed.clone()), 0)
                .await
                .unwrap()
                .rows
                .len(),
            1
        );
        let replaced = format!("DROP TABLE {table} PURGE; {setup}; {insert}; COMMIT");
        let out = target
            .execute(credentials(), &replaced, false, Arc::default())
            .await
            .unwrap();
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(
            execute(&count).await.unwrap().results[0].rows[0][0].display(),
            "1"
        );
        let error = session
            .read(&request(allowed.clone()), 0)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("结构已变更，请重新配对"));
        store.revoke_agent(&pair.grant.id).unwrap();
        assert!(session.read(&request(allowed), 0).await.is_err());
    };
    // 即使本地断言失败，也在独立会话清理夹具对象和保存的凭据。
    use futures_util::FutureExt;
    let outcome = std::panic::AssertUnwindSafe(outcome).catch_unwind().await;
    let cleanup = format!("DROP TABLE {table} PURGE");
    let cleaned = execute(&cleanup).await.unwrap();
    store.delete(&saved.id).unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(cleaned.error.is_none(), "{:?}", cleaned.error);
}
