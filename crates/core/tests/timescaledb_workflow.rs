mod support;

use dbspoke_core::{
    AdapterId, Change, NetworkInput, Store,
    agent::{ObjectGrant, RecordsRequest, Session},
    apply_network_changes, parse_network_dsn,
};

#[tokio::test]
#[ignore = "requires an isolated TimescaleDB 2.x database and system credential storage"]
async fn timescaledb_hypertable_grid_edits_across_chunks() {
    let fixture = std::env::var("DBSPOKE_TEST_TIMESCALEDB_DSN").expect("set the fixture DSN");
    let imported = parse_network_dsn(&fixture, Some(dbspoke_core::Driver::Timescaledb)).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let target = imported.target;
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "TimescaleDB fixture".into(),
                read_only: false,
                target: target.clone(),
                password: imported.password,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(profile.adapter().id, AdapterId::Timescaledb);
    let table = format!("dbspoke_{}", uuid::Uuid::new_v4().simple());
    let setup = format!(
        "CREATE TABLE public.{table} (
            sampled_at timestamptz, sensor text, value numeric(8, 2),
            PRIMARY KEY (sampled_at, sensor)
        );
        SELECT create_hypertable('public.{table}', 'sampled_at', chunk_time_interval => interval '1 day');
        INSERT INTO public.{table} VALUES
            ('2026-01-01 00:00:00.123456+00', '室内', 10.25),
            ('2026-01-03 00:00:00.654321+00', '室内', 20.50)"
    );
    let query = |sql: String| {
        let target = &target;
        let profile = &profile;
        async move {
            let result = target
                .execute(
                    profile.network_credentials().unwrap(),
                    &sql,
                    false,
                    Default::default(),
                )
                .await
                .unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
            result
        }
    };
    query(setup).await;

    let catalog = target
        .schemas(profile.network_credentials().unwrap())
        .await
        .unwrap();
    assert!(catalog.iter().any(|schema| schema == "public"));
    assert!(
        catalog
            .iter()
            .all(|schema| !schema.starts_with("_timescaledb_"))
    );
    let browse = |read_only| {
        target.browse(
            profile.network_credentials().unwrap(),
            "public",
            &table,
            0,
            read_only,
        )
    };
    let page = serde_json::to_value(browse(false).await.unwrap()).unwrap();
    assert_eq!(page["editable"], true);
    assert_eq!(page["columns"][0]["primaryKey"], true);
    assert_eq!(page["columns"][1]["primaryKey"], true);
    assert_eq!(page["rows"].as_array().unwrap().len(), 2);
    assert!(
        page["rows"][0][0]["value"]
            .as_str()
            .unwrap()
            .contains(".123456")
    );
    assert_eq!(
        serde_json::to_value(browse(true).await.unwrap()).unwrap()["editable"],
        false
    );

    let fields = ["sampled_at", "sensor", "value"].map(str::to_owned);
    let changes: Vec<Change> = serde_json::from_value(serde_json::json!([
        {"kind":"update", "original":page["rows"][0], "values":[
            {"column":2, "value":{"type":"decimal", "value":"32.75"}}
        ]},
        {"kind":"delete", "original":page["rows"][1]},
        {"kind":"insert", "values":[
            {"column":0, "value":{"type":"text", "value":"2026-01-05 12:00:00.000001+08"}},
            {"column":1, "value":{"type":"text", "value":"室外"}},
            {"column":2, "value":{"type":"decimal", "value":"42.50"}}
        ]}
    ]))
    .unwrap();
    assert_eq!(
        apply_network_changes(&profile, "public", &table, &fields, changes)
            .await
            .unwrap(),
        3
    );
    let result = query(format!(
        "SELECT value FROM public.{table} WHERE sampled_at >= '2026-01-01T00:00:00Z' ORDER BY sampled_at"
    )).await;
    let values: Vec<_> = result.results[0]
        .rows
        .iter()
        .map(|row| row[0].display())
        .collect();
    assert_eq!(values, ["32.75", "42.50"]);
    let ordinary = format!("{table}_ordinary");
    query(format!(
        "CREATE TABLE public.{ordinary} (id int PRIMARY KEY, value numeric(8, 2), secret text);
         INSERT INTO public.{ordinary} VALUES (1, 2.25, 'fixture'), (2, 3.50, 'fixture');
         CREATE TABLE public.{ordinary}_child () INHERITS (public.{ordinary});
         INSERT INTO public.{ordinary}_child VALUES (3, 4.75, 'fixture')"
    ))
    .await;
    let scope = |name: &str, query| ObjectGrant {
        name: name.to_owned(),
        schema: Some("public".into()),
        fields: vec!["value".into()],
        query,
    };
    let child = format!("{table}_child");
    let reader_role = format!("{table}_reader");
    query(format!(
        "CREATE ROLE {reader_role} LOGIN PASSWORD 'dbspoke-timescale-fixture-only';
         GRANT USAGE ON SCHEMA public TO {reader_role};
         GRANT SELECT (sampled_at, sensor, value) ON public.{table} TO {reader_role};
         ALTER TABLE public.{table} ENABLE ROW LEVEL SECURITY;
         CREATE POLICY dbspoke_reader ON public.{table} FOR SELECT TO {reader_role}
             USING (value > 40 AND current_setting('transaction_read_only') = 'on')"
    ))
    .await;
    query(format!(
        "CREATE TABLE public.{child} () INHERITS (public.{table});
         INSERT INTO public.{child} VALUES ('2026-01-02 00:00:00+00', '其他来源', 99.99)"
    ))
    .await;
    let pairing = store
        .pair_agent(
            "TimescaleDB reader".into(),
            profile.id.clone(),
            vec![scope(&ordinary, true), scope(&table, true)],
        )
        .await
        .unwrap();
    let grant_id = pairing.grant.id.clone();
    let agent = Session::new(store.clone(), pairing.grant.id, pairing.token.into());
    let fields = agent
        .describe(&profile.id, Some("public"), &table)
        .await
        .unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].name, "value");
    let mut request = RecordsRequest {
        connection: profile.id.clone(),
        schema: Some("public".into()),
        object: ordinary.clone(),
        fields: vec!["value".into()],
        equals: vec![],
        sort: vec![],
        limit: Some(1),
        cursor: None,
    };
    for (offset, expected) in [(0, "2.25"), (1, "3.50")] {
        let page = agent.read(&request, offset).await.unwrap();
        assert_eq!(page.rows[0][0].display(), expected);
    }
    assert!(agent.read(&request, 2).await.unwrap().rows.is_empty());
    request.fields = vec!["secret".into()];
    assert!(agent.read(&request, 0).await.is_err());
    request.fields = vec!["value".into()];
    let mut hypertable_request = RecordsRequest {
        object: table.clone(),
        ..request.clone()
    };
    for (offset, expected) in [(0, "32.75"), (1, "42.50")] {
        let page = agent.read(&hypertable_request, offset).await.unwrap();
        assert_eq!(page.rows[0][0].display(), expected);
    }
    assert!(
        agent
            .read(&hypertable_request, 2)
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    hypertable_request.fields = vec!["sensor".into()];
    assert!(agent.read(&hypertable_request, 0).await.is_err());
    let mut reader_target = target.clone();
    reader_target.user = reader_role.clone();
    let reader = store
        .save_network(
            None,
            NetworkInput {
                name: "TimescaleDB restricted fixture".into(),
                target: reader_target,
                password: Some("dbspoke-timescale-fixture-only".into()),
                read_only: true,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let restricted = store
        .pair_agent(
            "TimescaleDB column grants".into(),
            reader.id.clone(),
            vec![scope(&table, true)],
        )
        .await
        .unwrap();
    let restricted_agent =
        Session::new(store.clone(), restricted.grant.id, restricted.token.into());
    let restricted_request = RecordsRequest {
        connection: reader.id.clone(),
        object: table.clone(),
        ..request.clone()
    };
    let visible = restricted_agent.read(&restricted_request, 0).await.unwrap();
    assert_eq!(visible.rows.len(), 1);
    assert_eq!(visible.rows[0][0].display(), "42.50");
    assert!(
        restricted_agent
            .read(&restricted_request, 1)
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    query(format!("DROP TABLE public.{child}")).await;
    query(format!(
        "REVOKE SELECT (value) ON public.{table} FROM {reader_role}"
    ))
    .await;
    assert!(restricted_agent.read(&restricted_request, 0).await.is_err());
    store.delete(&reader.id).unwrap();
    let convertible = format!("{table}_convertible");
    query(format!(
        "CREATE TABLE public.{convertible} (sampled_at timestamptz PRIMARY KEY, value int)"
    ))
    .await;
    let converted = store
        .pair_agent(
            "Table conversion".into(),
            profile.id.clone(),
            vec![scope(&convertible, true)],
        )
        .await
        .unwrap();
    let conversion_agent = Session::new(store.clone(), converted.grant.id, converted.token.into());
    let converted_request = RecordsRequest {
        object: convertible.clone(),
        ..request.clone()
    };
    assert!(
        conversion_agent
            .read(&converted_request, 0)
            .await
            .unwrap()
            .rows
            .is_empty()
    );
    query(format!("SELECT create_hypertable('public.{convertible}', 'sampled_at', create_default_indexes => false)")).await;
    assert!(conversion_agent.read(&converted_request, 0).await.is_err());
    query(format!("DROP TABLE public.{convertible}")).await;
    query(format!(
        "DROP TABLE public.{ordinary}_child, public.{ordinary};
         CREATE TABLE public.{ordinary} (id int PRIMARY KEY, value numeric(8, 2));
         INSERT INTO public.{ordinary} VALUES (1, 9.25)"
    ))
    .await;
    assert!(agent.read(&request, 0).await.is_err());
    store.revoke_agent(&grant_id).unwrap();
    assert!(
        agent
            .describe(&profile.id, Some("public"), &table)
            .await
            .is_err()
    );
    query(format!("DROP TABLE public.{ordinary}")).await;
    query(format!("DROP TABLE public.{table} CASCADE")).await;
    query(format!(
        "DROP OWNED BY {reader_role}; DROP ROLE {reader_role}"
    ))
    .await;
    store.delete(&profile.id).unwrap();
}
