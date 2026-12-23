use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dbspoke_core::{
    Cell, Driver, Error, NetworkInput, NetworkSession, Profile, QueryOutput, SshAuth, SshTarget,
    Store, apply_network_changes, parse_network_dsn,
};
use futures_util::FutureExt;
use serde_json::json;
use zeroize::Zeroizing;

// Separate test cases let the test runner collect all failures and limit parallelism.
macro_rules! sources {
    ($($name:ident => $driver:ident),+ $(,)?) => {
        $(
            #[tokio::test]
            #[ignore = "requires a dedicated relational database with table creation privileges"]
            async fn $name() {
                workbench(stringify!($name), Driver::$driver).await;
            }
        )+
    };
}

sources! {
    postgres => Postgres,
    kwdb_relational => Kwdb,
    mysql => Mysql,
    mariadb => Mariadb,
    kingbase => Kingbase,
    highgo => Highgo,
    vastbase => Vastbase,
    opengauss => Opengauss,
    gaussdb => Gaussdb,
    gbase8c => Gbase8c,
    goldendb => Goldendb,
    gbase8a => Gbase8a,
    cache => Cache,
}

#[tokio::test]
#[ignore = "requires openGauss with a private CA and a certificate valid only for localhost"]
async fn opengauss_tls_identity() {
    check_tls_identity("OPENGAUSS", Driver::Opengauss).await;
}

#[tokio::test]
#[ignore = "requires GBase 8c with a private CA and a certificate valid only for localhost"]
async fn gbase8c_tls_identity() {
    check_tls_identity("GBASE8C", Driver::Gbase8c).await;
}

#[tokio::test]
#[ignore = "requires Vastbase with a private CA and a certificate valid only for localhost"]
async fn vastbase_tls_identity() {
    check_tls_identity("VASTBASE", Driver::Vastbase).await;
}

async fn check_tls_identity(source: &str, driver: Driver) {
    let prefix = format!("DBSPOKE_TEST_{source}");
    let uri = Zeroizing::new(std::env::var(format!("{prefix}_URI")).unwrap());
    let imported = parse_network_dsn(&uri, Some(driver)).unwrap();
    let password = Zeroizing::new(std::env::var(format!("{prefix}_PASSWORD")).unwrap());
    let credentials = dbspoke_core::NetworkCredentials::from_password(&password);
    let target = imported.target;
    assert_eq!(target.host, "localhost");
    assert!(target.ca_file.is_some());
    target.test(&credentials).await.unwrap();
    let mut wrong_host = target.clone();
    wrong_host.host = "127.0.0.1".into();
    let mut untrusted = target;
    untrusted.ca_file = None;
    for (invalid, reason) in [
        (wrong_host, "主机名不匹配"),
        (untrusted, "颁发机构不受信任"),
    ] {
        let error = invalid.test(&credentials).await.unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
}

async fn workbench(source: &str, driver: Driver) {
    let prefix = format!("DBSPOKE_TEST_{}", source.to_ascii_uppercase());
    let uri = Zeroizing::new(std::env::var(format!("{prefix}_URI")).expect("缺少测试库 URI"));
    let imported = parse_network_dsn(&uri, Some(driver)).unwrap();
    assert_eq!(imported.target.driver, driver);
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    let mut input = NetworkInput {
        name: format!("{source} fixture"),
        read_only: false,
        target: imported.target,
        password: std::env::var(format!("{prefix}_PASSWORD"))
            .ok()
            .or(imported.password),
        ssh_secret: None,
    };
    if let Ok(port) = std::env::var(format!("{prefix}_SSH_PORT")) {
        input.target.ssh = Some(SshTarget {
            host: "127.0.0.1".into(),
            port: port.parse().unwrap(),
            user: "fixture".into(),
            host_fingerprint: std::env::var("DBSPOKE_TEST_SSH_FINGERPRINT").unwrap(),
            auth: SshAuth::Password,
        });
        input.ssh_secret = Some(std::env::var("DBSPOKE_TEST_SSH_PASSWORD").unwrap());
    }
    let saved = store.save_network(None, input).await.unwrap();
    let check = async {
        let profile = Store::open(path).unwrap().get(&saved.id).unwrap();
        let target = profile.network.as_ref().unwrap();
        assert_eq!(target.driver, driver);
        target
            .test(&profile.network_credentials().unwrap())
            .await
            .unwrap();
        let table = format!("dbs_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
        let relation = if driver == Driver::Cache {
            format!("SQLUser.{table}")
        } else {
            table.clone()
        };
        // Keep the GBase 8a SQL fixture independent of primary-key support.
        let key = if driver == Driver::Gbase8a {
            ""
        } else {
            " PRIMARY KEY"
        };
        let create = format!("CREATE TABLE {relation} (id INT{key}, label VARCHAR(40))");
        sql(&profile, &create).await;
        let outcome = std::panic::AssertUnwindSafe(check_rows(&store, &profile, &table, &relation))
            .catch_unwind()
            .await;
        sql(&profile, &format!("DROP TABLE {relation}")).await;
        if let Err(error) = outcome {
            std::panic::resume_unwind(error);
        }
    };
    let outcome = std::panic::AssertUnwindSafe(check).catch_unwind().await;
    store.delete(&saved.id).unwrap();
    if let Err(error) = outcome {
        std::panic::resume_unwind(error);
    }
}

async fn sql(profile: &Profile, statement: &str) -> QueryOutput {
    let target = profile.network.as_ref().unwrap();
    let credentials = profile.network_credentials().unwrap();
    let output = target
        .execute(credentials, statement, false, Arc::default())
        .await
        .unwrap();
    assert!(
        !output.cancelled && !output.outcome_unknown,
        "请核对 {statement}"
    );
    assert!(output.error.is_none(), "{statement}: {:?}", output.error);
    output
}

async fn check_rows(store: &Store, profile: &Profile, table: &str, relation: &str) {
    let target = profile.network.as_ref().unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let objects = target.objects(credentials()).await.unwrap();
    let object = objects
        .iter()
        .find(|entry| entry.kind == "table" && entry.name.eq_ignore_ascii_case(table))
        .expect("新表在目录中不可见");
    let schema = object.schema.as_deref().unwrap();
    assert!(
        target
            .schemas(credentials())
            .await
            .unwrap()
            .iter()
            .any(|name| name == schema)
    );
    let scoped = target
        .schema_objects(credentials(), Some(schema))
        .await
        .unwrap();
    assert!(
        scoped
            .iter()
            .all(|entry| entry.schema.as_deref() == Some(schema))
    );
    assert!(scoped.iter().any(|entry| entry.name == object.name));
    let fields = target
        .describe(credentials(), schema, &object.name)
        .await
        .unwrap();
    assert_eq!(fields.len(), 2);
    assert!(fields[0].name.eq_ignore_ascii_case("id"));
    assert!(fields[1].name.eq_ignore_ascii_case("label"));
    let adapter = profile.adapter();
    if adapter.agent_structure && !adapter.agent_query {
        super::verify_agent_structure(store, &profile.id, schema, &object.name, &fields[0].name)
            .await;
    }
    let select = format!("SELECT label FROM {relation} WHERE id = 1");
    sql(
        profile,
        &format!("INSERT INTO {relation} (id, label) VALUES (1, 'first')"),
    )
    .await;
    let preview = target
        .browse(credentials(), schema, &object.name, 0, false)
        .await
        .unwrap();
    let page = serde_json::to_value(preview).unwrap();
    assert_eq!(page["rows"][0][1]["value"], "first");
    if target.driver == Driver::Gbase8a {
        sql(
            profile,
            &format!("UPDATE {relation} SET label = 'edited' WHERE id = 1"),
        )
        .await;
    } else {
        assert_eq!(page["editable"], true, "{:?}", page["readOnlyReason"]);
        assert_eq!(page["writeMode"], "atomic");
        let readonly = target
            .browse(credentials(), schema, &object.name, 0, true)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(readonly).unwrap()["editable"], false);
        let indexes = target
            .indexes(credentials(), schema, &object.name)
            .await
            .unwrap();
        assert!(indexes.iter().any(|key| key.primary_key && key.unique));
        let columns = fields
            .into_iter()
            .map(|field| field.name)
            .collect::<Vec<_>>();
        let apply =
            |changes| apply_network_changes(profile, schema, &object.name, &columns, changes);
        let update = || {
            serde_json::from_value(json!({
                "kind":"update", "original":page["rows"][0],
                "values":[{"column":1,"value":{"type":"text","value":"edited"}}]
            }))
            .unwrap()
        };
        let insert = || {
            serde_json::from_value(json!({
                "kind":"insert", "values":[
                    {"column":0,"value":{"type":"integer","value":"2"}},
                    {"column":1,"value":{"type":"null"}}
                ]
            }))
            .unwrap()
        };
        if target.driver.uses_postgres()
            || matches!(target.driver, Driver::Vastbase | Driver::Gbase8c)
        {
            let overlong = serde_json::from_value(json!({
                "kind":"update", "original":page["rows"][0],
                "values":[{"column":1,"value":{"type":"text","value":"x".repeat(41)}}]
            }))
            .unwrap();
            let error = apply(vec![insert(), overlong]).await.unwrap_err();
            assert!(
                matches!(error, Error::GridChange { index: 1, .. }),
                "{error}"
            );
        }
        assert_eq!(apply(vec![update(), insert()]).await.unwrap(), 2);
        let rows = target
            .browse(credentials(), schema, &object.name, 0, false)
            .await
            .unwrap();
        let rows = serde_json::to_value(rows).unwrap();
        assert_eq!(rows["rows"][1][1]["type"], "null");
        let delete = || {
            serde_json::from_value(json!({"kind":"delete", "original":rows["rows"][1]})).unwrap()
        };
        let conflict = apply(vec![delete(), update()]).await.unwrap_err();
        assert!(
            matches!(conflict, Error::GridChange { index: 1, .. }),
            "{conflict}"
        );
        assert_eq!(apply(vec![delete()]).await.unwrap(), 1);
        check_transaction(profile, schema, relation).await;
    }
    let read = sql(profile, &select).await;
    assert_eq!(read.results[0].rows[0][0].display(), "edited");
    sql(profile, &format!("DELETE FROM {relation} WHERE id = 1")).await;
    assert!(sql(profile, &select).await.results[0].rows.is_empty());
    if target.driver.uses_postgres() || matches!(target.driver, Driver::Vastbase | Driver::Gbase8c)
    {
        check_postgres_originals(profile, schema, relation).await;
    }
    match target.driver {
        Driver::Kwdb => check_kwdb_keys(profile, schema, relation).await,
        Driver::Postgres => check_postgres_keys(profile, schema, relation).await,
        _ => {}
    }
}

async fn check_postgres_originals(profile: &Profile, schema: &str, table: &str) {
    let target = profile.network.as_ref().unwrap();
    sql(profile, &format!("DROP TABLE {table}")).await;
    sql(
        profile,
        &format!("CREATE TABLE {table} (id CHAR(6) PRIMARY KEY, label VARCHAR(10), flag BOOLEAN, code CHAR(5))"),
    )
    .await;
    sql(
        profile,
        &format!(
            "INSERT INTO {table} VALUES ('a','a',TRUE,'xy'), ('b','b',FALSE,'x'), ('c','c',NULL,NULL)"
        ),
    )
    .await;
    let data = target
        .browse(
            profile.network_credentials().unwrap(),
            schema,
            table,
            0,
            false,
        )
        .await
        .unwrap();
    let page = serde_json::to_value(data).unwrap();
    let columns = ["id", "label", "flag", "code"].map(str::to_owned);
    let apply = |changes| apply_network_changes(profile, schema, table, &columns, changes);
    let delete = |index: usize| {
        serde_json::from_value(json!({
            "kind":"delete", "original":page["rows"][index]
        }))
        .unwrap()
    };
    sql(
        profile,
        &format!("UPDATE {table} SET flag=FALSE WHERE id='a'"),
    )
    .await;
    assert!(matches!(
        apply(vec![delete(0)]).await,
        Err(Error::GridChange { index: 0, .. })
    ));
    sql(
        profile,
        &format!("UPDATE {table} SET flag=TRUE WHERE id='a'"),
    )
    .await;
    assert_eq!(
        apply(vec![delete(0), delete(1), delete(2)]).await.unwrap(),
        3
    );
}

async fn check_postgres_keys(profile: &Profile, schema: &str, table: &str) {
    let version = sql(profile, "SHOW server_version_num").await;
    let version: u32 = version.results[0].rows[0][0].display().parse().unwrap();
    let identity = if version >= 100_000 {
        "GENERATED ALWAYS AS IDENTITY"
    } else {
        "DEFAULT 1"
    };
    let include = if version >= 110_000 {
        "INCLUDE (note)"
    } else {
        ""
    };
    let computed = if version >= 120_000 {
        "GENERATED ALWAYS AS (n + 1) STORED"
    } else {
        "DEFAULT 8"
    };
    sql(profile, &format!("DROP TABLE {table}")).await;
    sql(
        profile,
        &format!(
            "CREATE TABLE {table} (id INT {identity}, note TEXT, n INT, z INT {computed},
         PRIMARY KEY (id, n) {include})"
        ),
    )
    .await;
    sql(profile, &format!("INSERT INTO {table} (n) VALUES (7)")).await;
    let target = profile.network.as_ref().unwrap();
    let data = target
        .browse(
            profile.network_credentials().unwrap(),
            schema,
            table,
            0,
            false,
        )
        .await
        .unwrap();
    let page = serde_json::to_value(data).unwrap();
    let columns = ["id", "note", "n", "z"].map(str::to_owned);
    let apply = |changes| apply_network_changes(profile, schema, table, &columns, changes);
    for (index, writable) in [version < 100_000, true, true, version < 120_000]
        .into_iter()
        .enumerate()
    {
        let column = &page["columns"][index];
        assert_eq!(column["primaryKey"], matches!(index, 0 | 2));
        assert_eq!(column["writable"], writable);
        if !writable {
            let change = serde_json::from_value(json!({
                "kind":"update", "original":page["rows"][0],
                "values":[{"column":index,"value":{"type":"integer","value":"9"}}]
            }))
            .unwrap();
            let error = apply(vec![change]).await.unwrap_err();
            assert!(error.to_string().contains("字段不可编辑"), "{error}");
        }
    }
    // INCLUDE 列允许为 NULL，不能参与主键的非空检查。
    let change = serde_json::from_value(json!({
        "kind":"update", "original":page["rows"][0],
        "values":[{"column":1,"value":{"type":"text","value":"ok"}}]
    }))
    .unwrap();
    assert_eq!(apply(vec![change]).await.unwrap(), 1);
    let read = sql(profile, &format!("SELECT note, z FROM {table}")).await;
    assert_eq!(read.results[0].rows[0][0].display(), "ok");
    assert_eq!(read.results[0].rows[0][1].display(), "8");
}

async fn check_kwdb_keys(profile: &Profile, schema: &str, table: &str) {
    let target = profile.network.as_ref().unwrap();
    let preview = || async {
        let data = target
            .browse(
                profile.network_credentials().unwrap(),
                schema,
                table,
                0,
                false,
            )
            .await
            .unwrap();
        serde_json::to_value(data).unwrap()
    };
    sql(profile, &format!("DROP TABLE {table}")).await;
    sql(profile, &format!("CREATE TABLE {table} (v INT)")).await;
    let page = preview().await;
    assert_eq!(page["editable"], false);
    assert_eq!(page["columns"].as_array().unwrap().len(), 1);
    assert_eq!(
        target
            .describe(profile.network_credentials().unwrap(), schema, table)
            .await
            .unwrap()
            .len(),
        1
    );
    sql(profile, &format!("DROP TABLE {table}")).await;
    sql(
        profile,
        &format!(
            "CREATE TABLE {table} (k INT8, n INT, b VARBYTES, z INT AS (n+1) STORED,
         code STRING(5), label VARCHAR(20), PRIMARY KEY (k,code))"
        ),
    )
    .await;
    let columns = ["k", "n", "b", "z", "code", "label"].map(str::to_owned);
    let apply = |changes| apply_network_changes(profile, schema, table, &columns, changes);
    let insert = serde_json::from_value(json!({
        "kind":"insert", "values":[
            {"column":0,"value":{"type":"integer","value":"9007199254740993"}},
            {"column":1,"value":{"type":"integer","value":"7"}},
            {"column":2,"value":{"type":"blob","value":"0x00ff"}},
            {"column":4,"value":{"type":"text","value":"abc"}},
            {"column":5,"value":{"type":"text","value":r"a6263"}}
        ]
    }))
    .unwrap();
    assert_eq!(apply(vec![insert]).await.unwrap(), 1);
    let page = preview().await;
    assert_eq!(page["columns"][0]["primaryKey"], true);
    assert_eq!(page["columns"][4]["primaryKey"], true);
    assert_eq!(page["columns"][3]["writable"], false);
    let row = &page["rows"][0];
    assert_eq!(row[0]["value"], "9007199254740993");
    assert_eq!(row[2]["value"], "0x00ff");
    assert_eq!(row[3]["value"], "8");
    let generated = serde_json::from_value(json!({
        "kind":"update", "original":row, "values":[{"column":3,"value":{"type":"integer","value":"0"}}]
    })).unwrap();
    assert!(matches!(
        apply(vec![generated]).await,
        Err(Error::GridChange { index: 0, .. })
    ));
    let delete = |row: &serde_json::Value| {
        serde_json::from_value(json!({"kind":"delete", "original":row})).unwrap()
    };
    // 普通文本与十六进制转义字面量可能转换为相同的 bytes，原值判断必须区分。
    sql(profile, &format!("UPDATE {table} SET label='abc'")).await;
    assert!(matches!(
        apply(vec![delete(row)]).await,
        Err(Error::GridChange { index: 0, .. })
    ));
    let fresh = preview().await;
    assert_eq!(apply(vec![delete(&fresh["rows"][0])]).await.unwrap(), 1);
}

async fn check_transaction(profile: &Profile, schema: &str, relation: &str) {
    let target = profile.network.as_ref().unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let mut tab = NetworkSession::open_in_schema(
        target.clone(),
        credentials(),
        false,
        Arc::default(),
        target.driver.supports_query_schema().then_some(schema),
    )
    .await
    .unwrap()
    .unwrap();
    let change = format!("UPDATE {relation} SET label = 'discard' WHERE id = 1");
    for statement in ["BEGIN", &change] {
        let result = tab.execute(statement, Arc::default()).await.unwrap();
        assert!(
            result.error.is_none() && tab.in_transaction() == (target.driver != Driver::Kwdb),
            "{:?}",
            result.error
        );
    }
    tab.close().await.unwrap();
    let denied = target
        .execute(credentials(), &change, true, Arc::default())
        .await;
    assert!(denied.is_err() || denied.unwrap().error.is_some());
    if !matches!(
        target.driver,
        Driver::Opengauss | Driver::Gaussdb | Driver::Gbase8c | Driver::Vastbase
    ) {
        return;
    }
    let catalog = target.sql_catalog(credentials()).await.unwrap();
    assert_eq!(catalog.default_schema.as_deref(), Some(schema));
    assert!(
        catalog.fields.iter().any(|column| column.schema == schema
            && column.table == relation
            && column.name == "id")
    );
    let mut tab = NetworkSession::open_in_schema(
        target.clone(),
        credentials(),
        true,
        Arc::default(),
        Some("public"),
    )
    .await
    .unwrap()
    .unwrap();
    let result = tab
        .execute(
            "SELECT current_schema(); SELECT NULL; SELECT 1/0; SELECT 4",
            Arc::default(),
        )
        .await
        .unwrap();
    assert!(result.error.is_some());
    assert_eq!(result.completed_statements, Some(2));
    assert_eq!(result.stopped_at_statement, Some(3));
    assert_eq!(result.results[0].rows[0][0].display(), "public");
    assert!(matches!(result.results[1].rows[0][0], Cell::Null));
    tab.close().await.unwrap();
    assert!(
        NetworkSession::open_in_schema(
            target.clone(),
            credentials(),
            false,
            Arc::default(),
            Some("dbs_missing_schema"),
        )
        .await
        .is_err()
    );
    let mut tab = NetworkSession::open(target.clone(), credentials(), false, Arc::default())
        .await
        .unwrap()
        .unwrap();
    let mut batches = Vec::new();
    let result = tab
        .execute_with_batches(
            "SELECT generate_series(1, 129); SELECT 0 WHERE false; SELECT generate_series(1, 128)",
            Arc::default(),
            &mut |index, _, range| batches.push((index, range)),
        )
        .await
        .unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(batches, [(0, 0..128), (0, 128..129), (2, 0..128)]);
    assert_eq!(result.results[0].rows.len(), 129);
    assert_eq!(result.results[0].rows[128][0].display(), "129");
    assert!(result.results[1].rows.is_empty());
    assert_eq!(result.results[2].rows.len(), 128);
    let result = tab
        .execute("SELECT generate_series(1, 5001); SELECT 6", Arc::default())
        .await
        .unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    assert!(result.results[0].truncated);
    assert_eq!(result.results[0].rows.len(), 5000);
    assert_eq!(result.results[0].rows[4999][0].display(), "5000");
    assert_eq!(result.results[1].rows[0][0].display(), "6");
    let stop = Arc::new(AtomicBool::new(false));
    let mut previews = Vec::new();
    let mut on_batch = |index, _: &dbspoke_core::ResultSet, range| {
        previews.push((index, range, stop.load(Ordering::Relaxed)));
    };
    let (result, ()) = tokio::join!(
        tab.execute_with_batches(
            "SELECT generate_series(1, 2048); SELECT pg_sleep(12); SELECT 3",
            stop.clone(),
            &mut on_batch,
        ),
        async {
            tokio::time::sleep(Duration::from_millis(600)).await;
            stop.store(true, Ordering::Relaxed);
        }
    );
    let result = result.unwrap();
    assert!(
        result.cancelled && !result.outcome_unknown && result.error.is_none(),
        "{:?}",
        result.error
    );
    assert_eq!(result.completed_statements, Some(1));
    assert_eq!(result.stopped_at_statement, Some(2));
    assert_eq!(previews.len(), 16);
    assert_eq!(previews[0], (0, 0..128, false));
    assert_eq!(previews[15].1, 1920..2048);
    assert_eq!(result.results.len(), 1);
    assert_eq!(result.results[0].rows.len(), 2048);
    let probe = tab.execute("SELECT 5", Arc::default()).await.unwrap();
    assert_eq!(probe.results[0].rows[0][0].display(), "5");
    tab.close().await.unwrap();
}
