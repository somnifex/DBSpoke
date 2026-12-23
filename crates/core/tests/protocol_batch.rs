mod support;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dbspoke_core::{
    Change, Driver, NetworkCredentials, NetworkInput, NetworkSession, SearchInput, SshAuth,
    SshTarget, Store,
    agent::{ObjectGrant, RecordsRequest, Session},
    apply_network_changes,
    meilisearch::{Search, SearchClient, SearchEngine, Target},
    parse_network_dsn,
};
use serde_json::{Value, json};
use zeroize::Zeroizing;

#[path = "protocol_batch/relational_batch.rs"]
mod relational_batch;

fn seed_target(uri: &str) -> Target {
    let dbspoke_core::ImportedCustom::Search(mut imported) =
        dbspoke_core::parse_custom_uri(uri).unwrap()
    else {
        panic!("未识别多地址协议")
    };
    let target = &mut imported.target;
    let ca = match target.engine {
        SearchEngine::Mongodb => "DBSPOKE_TEST_MONGO_CA",
        SearchEngine::Kafka => {
            if let Ok(mechanism) = std::env::var("DBSPOKE_TEST_KAFKA_SASL") {
                target.database = mechanism;
            }
            "DBSPOKE_TEST_KAFKA_CA"
        }
        SearchEngine::Zookeeper => "DBSPOKE_TEST_ZOOKEEPER_CA",
        _ => panic!("未识别多地址协议"),
    };
    target.ca_file = std::env::var_os(ca).map(Into::into);
    imported.target
}

async fn reopen_seed_list(uri: &str, password: Option<String>, read_only: bool) -> SearchClient {
    let target = seed_target(uri);
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "seed list".into(),
                target: target.clone(),
                api_key: password.clone(),
                read_only,
            },
        )
        .await
        .unwrap();
    drop(store);
    let store = Store::open(path).unwrap();
    let saved = store.get(&profile.id).unwrap();
    assert_eq!(saved.meilisearch.as_ref(), Some(&target));
    let mut export = Vec::new();
    store.write_profile_export(&saved.id, &mut export).unwrap();
    let exported = String::from_utf8(export).unwrap();
    assert!(exported.contains(&target.endpoint));
    if let Some(secret) = password {
        assert!(!exported.contains(&secret));
    }
    let client = SearchClient::from_profile(&saved, false).unwrap();
    store.delete(&saved.id).unwrap();
    client.test().await.unwrap();
    client
}

#[tokio::test]
#[ignore = "requires the three isolated seed lists in the verification guide"]
async fn seed_list_mongodb() {
    let uri = std::env::var("DBSPOKE_TEST_MONGO_SEEDS").unwrap();
    let password = std::env::var("DBSPOKE_TEST_MONGO_READER_PASSWORD").unwrap();
    let client = reopen_seed_list(&uri, Some(password), true).await;
    let (index, columns) = client.index_structure("records").await.unwrap();
    assert!(!index.created_at.is_empty());
    assert!(columns.iter().any(|column| column.name == "visible"));
}

#[tokio::test]
#[ignore = "requires disposable ZooKeeper on the second seed"]
async fn seed_list_zookeeper() {
    let uri = std::env::var("DBSPOKE_TEST_ZOOKEEPER_SEEDS").unwrap();
    let password = std::env::var("DBSPOKE_TEST_ZOOKEEPER_PASSWORD").ok();
    let client = reopen_seed_list(&uri, password.clone(), false).await;
    let reader = SearchClient::new(
        &seed_target(&uri),
        password.unwrap_or_default().into(),
        true,
    )
    .unwrap();
    binary_workbench_clients(SearchEngine::Zookeeper, "/", client, reader).await;
}

#[tokio::test]
#[ignore = "requires a disposable plaintext ZooKeeper ensemble with an open root"]
async fn zookeeper_does_not_repeat_an_update_after_lost_ack() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    async fn frame(socket: &mut TcpStream) -> Vec<u8> {
        let size = socket.read_u32().await.unwrap() as usize;
        assert!(size <= 65536);
        let mut bytes = vec![0; size];
        socket.read_exact(&mut bytes).await.unwrap();
        bytes
    }

    let uri = std::env::var("DBSPOKE_TEST_ZOOKEEPER_SEEDS").unwrap();
    let mut target = dbspoke_core::meilisearch::import_uri(&uri, SearchEngine::Zookeeper)
        .unwrap()
        .target;
    let direct = SearchClient::new(&target, Zeroizing::default(), false).unwrap();
    let upstream = target
        .endpoint
        .strip_prefix("zookeeper://")
        .unwrap()
        .split(',')
        .next()
        .unwrap()
        .to_owned();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let standby = TcpListener::bind("127.0.0.1:0").await.unwrap();
    target.endpoint = format!(
        "zookeeper://{},{}",
        proxy.local_addr().unwrap(),
        standby.local_addr().unwrap()
    );
    let writer = SearchClient::new(&target, Zeroizing::default(), false).unwrap();
    let path = format!("/dbspoke_{}", uuid::Uuid::new_v4().simple());
    let mut node = json!({"path":path,"value":{"encoding":"utf8","value":"before"}});
    direct
        .edit_sync_document("/", None, Some(node.clone()))
        .await
        .unwrap();
    let original = direct.document("/", &path).await.unwrap();
    node["value"] = json!({"encoding":"utf8","value":"after"});

    let relay = async {
        let (mut client, _) = proxy.accept().await.unwrap();
        let mut server = TcpStream::connect(upstream).await.unwrap();
        let mut handshake = true;
        loop {
            let request = frame(&mut client).await;
            server.write_u32(request.len() as u32).await.unwrap();
            server.write_all(&request).await.unwrap();
            let reply = frame(&mut server).await;
            // ZooKeeper RequestHeader 的第二个 i32 为操作码，5 表示 setData。
            if !handshake && request[4..8] == 5_i32.to_be_bytes() {
                assert_eq!(reply[..4], request[..4]);
                assert_eq!(reply[12..16], 0_i32.to_be_bytes());
                client.shutdown().await.unwrap();
                break;
            }
            handshake = false;
            client.write_u32(reply.len() as u32).await.unwrap();
            client.write_all(&reply).await.unwrap();
        }
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(12), async {
        tokio::join!(
            writer.edit_sync_document("/", Some(&original), Some(node.clone())),
            relay
        )
    })
    .await
    .unwrap();
    let current = direct.document("/", &path).await.unwrap();
    direct
        .edit_sync_document("/", Some(&current), None)
        .await
        .unwrap();
    assert!(
        matches!(result, Err(dbspoke_core::Error::SearchWriteUnknown)),
        "{result:?}"
    );
    assert_eq!(current["value"], node["value"]);
    assert_eq!(current["czxid"], original["czxid"]);
    assert_eq!(current["version"], 1);
}

#[tokio::test]
#[ignore = "requires Kafka with a two-partition disposable topic on the second seed"]
async fn seed_list_kafka() {
    let uri = std::env::var("DBSPOKE_TEST_KAFKA_SEEDS").unwrap();
    let password = std::env::var("DBSPOKE_TEST_KAFKA_PASSWORD").ok();
    let client = reopen_seed_list(&uri, password, false).await;
    kafka_publish_and_sample(&client).await;
}

#[tokio::test]
#[ignore = "requires the authenticated MongoDB fixture in the verification guide"]
async fn mongodb_agent_pins_collection_uuid() {
    use mongodb::bson::doc;

    let reader_password = std::env::var("DBSPOKE_TEST_MONGO_READER_PASSWORD").unwrap();
    let root_password = std::env::var("DBSPOKE_TEST_MONGO_ROOT_PASSWORD").unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let target = Target {
        engine: SearchEngine::Mongodb,
        endpoint: "mongodb://127.0.0.1:37017".into(),
        namespace: String::new(),
        database: "dbspoke_agent".into(),
        user: "dbspoke-reader".into(),
        ca_file: None,
    };
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "MongoDB fixture".into(),
                read_only: true,
                target,
                api_key: Some(reader_password),
            },
        )
        .await
        .unwrap();
    let scope = |name: &str| {
        vec![ObjectGrant {
            schema: None,
            name: name.into(),
            fields: vec!["visible".into()],
            query: true,
        }]
    };
    for name in ["hidden", "records_view"] {
        assert!(
            store
                .pair_agent("Denied".into(), profile.id.clone(), scope(name))
                .await
                .is_err()
        );
    }
    let pairing = store
        .pair_agent("Read".into(), profile.id.clone(), scope("records"))
        .await
        .unwrap();
    let session = Session::new(store.clone(), pairing.grant.id, pairing.token.into());
    let objects = session.objects(&profile.id).await.unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].kind, "collection");
    let columns = session
        .describe(&profile.id, None, "records")
        .await
        .unwrap();
    assert_eq!(
        columns
            .iter()
            .map(|column| column.name.as_str())
            .collect::<Vec<_>>(),
        ["visible"]
    );
    let mut request: RecordsRequest = serde_json::from_value(json!({
        "connection":profile.id, "object":"records", "fields":["visible"], "limit":1,
        "equals":[{"field":"visible","value":{"type":"text","value":"alpha"}}],
        "sort":[{"field":"visible"}],
    }))
    .unwrap();
    let first = session.read(&request, 0).await.unwrap();
    assert!(first.has_more);
    assert_eq!(
        serde_json::to_value(&first.rows).unwrap(),
        json!([[{"type":"text","value":"alpha"}]])
    );
    let next = session
        .read_at_revision(&request, 1, first.source_revision.as_deref())
        .await
        .unwrap();
    assert!(!next.has_more);
    assert_eq!(
        serde_json::to_value(next.rows).unwrap(),
        serde_json::to_value(first.rows).unwrap()
    );
    request.sort[0].field = "private".into();
    assert!(session.read(&request, 0).await.is_err());
    request.sort.clear();
    request.fields = vec!["private".into()];
    assert!(session.read(&request, 0).await.is_err());
    request.fields = vec!["visible".into()];

    let mut options = mongodb::options::ClientOptions::parse("mongodb://127.0.0.1:37017")
        .await
        .unwrap();
    options.credential = Some(
        mongodb::options::Credential::builder()
            .username("root".to_owned())
            .password(root_password.clone())
            .source("admin".to_owned())
            .build(),
    );
    let admin = mongodb::Client::with_options(options).unwrap();
    let collection = admin.database("dbspoke_agent").collection("records");
    let target = Target {
        user: "root".into(),
        endpoint: "mongodb://127.0.0.1:37017/?authSource=admin".into(),
        ..profile.meilisearch.clone().unwrap()
    };
    let writer = SearchClient::new(&target, root_password.into(), false).unwrap();
    let (index, _) = writer.index_structure("records").await.unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    let draft =
        json!({"collectionRevision":index.created_at,"document":{"_id":id,"visible":"new"}});
    writer
        .edit_sync_document("records", None, Some(draft.clone()))
        .await
        .unwrap();
    assert!(
        writer
            .edit_sync_document("records", None, Some(draft.clone()))
            .await
            .is_err()
    );
    let key = serde_json::to_string(&id).unwrap();
    let reader = SearchClient::from_profile(&profile, false).unwrap();
    let original = reader.document("records", &key).await.unwrap();
    assert!(
        reader
            .edit_sync_document("records", Some(&original), None)
            .await
            .is_err()
    );
    let mut updated = original.clone();
    updated["document"]["visible"] = json!("updated");
    writer
        .edit_sync_document("records", Some(&original), Some(updated))
        .await
        .unwrap();
    assert!(
        writer
            .edit_sync_document("records", Some(&original), None)
            .await
            .is_err()
    );
    let current = reader.document("records", &key).await.unwrap();
    assert_eq!(current["document"]["visible"], "updated");
    writer
        .edit_sync_document("records", Some(&current), None)
        .await
        .unwrap();
    assert!(reader.document("records", &key).await.is_err());
    let documents = collection.find(doc! {}).await.unwrap();
    use futures_util::TryStreamExt;
    let originals: Vec<mongodb::bson::Document> = documents.try_collect().await.unwrap();
    collection.drop().await.unwrap();
    collection.insert_many(originals).await.unwrap();
    assert!(
        writer
            .edit_sync_document("records", None, Some(draft))
            .await
            .is_err()
    );
    assert!(writer.document("records", &key).await.is_err());
    assert!(session.objects(&profile.id).await.unwrap().is_empty());
    assert!(
        session
            .describe(&profile.id, None, "records")
            .await
            .is_err()
    );
    assert!(session.read(&request, 0).await.is_err());
    assert!(
        session
            .read_at_revision(&request, 1, first.source_revision.as_deref())
            .await
            .is_err()
    );
    let new_pairing = store
        .pair_agent("New".into(), profile.id.clone(), scope("records"))
        .await
        .unwrap();
    let new_session = Session::new(
        store.clone(),
        new_pairing.grant.id,
        new_pairing.token.into(),
    );
    assert_eq!(new_session.read(&request, 0).await.unwrap().rows.len(), 1);
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires local Elasticsearch and OpenSearch fixtures"]
async fn elastic_family_agent_pins_index_uuid() {
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    for (engine, port) in [
        (SearchEngine::Elasticsearch, 39200),
        (SearchEngine::Opensearch, 39201),
    ] {
        let endpoint = format!("http://127.0.0.1:{port}");
        let index = format!("dbspoke-agent-{}", uuid::Uuid::new_v4().simple());
        let index_url = format!("{endpoint}/{index}");
        let mapping = json!({"mappings":{"properties": {
            "visible": {"type":"keyword"}, "hidden": {"type":"text"}, "rank": {"type":"long"}
        }}});
        let target = Target {
            engine,
            endpoint,
            namespace: String::new(),
            database: String::new(),
            user: String::new(),
            ca_file: None,
        };
        let client = SearchClient::new(&target, Zeroizing::default(), true).unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let create_index = || http.put(&index_url).json(&mapping).send();
        create_index().await.unwrap().error_for_status().unwrap();
        for (id, hidden, rank) in [("one", "private-one", 1), ("two", "private-two", 2)] {
            http.put(format!("{index_url}/_doc/{id}"))
                .json(&json!({"visible":"alpha", "hidden":hidden, "rank":rank}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        http.post(format!("{index_url}/_refresh"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let profile = store
            .save_search(
                None,
                SearchInput {
                    name: format!("{engine:?} fixture"),
                    read_only: true,
                    target,
                    api_key: None,
                },
            )
            .await
            .unwrap();
        let scope = |name: &str| ObjectGrant {
            schema: None,
            name: name.into(),
            fields: vec!["visible".into(), "rank".into()],
            query: false,
        };
        let alias = format!("{index}-alias");
        http.put(format!("{index_url}/_alias/{alias}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(
            store
                .pair_agent(
                    "Alias denied".into(),
                    profile.id.clone(),
                    vec![scope(&alias)]
                )
                .await
                .is_err()
        );
        let pairing = store
            .pair_agent(
                "Structure fixture".into(),
                profile.id.clone(),
                vec![scope(&index)],
            )
            .await
            .unwrap();
        let agent = Session::new(
            store.clone(),
            pairing.grant.id.clone(),
            pairing.token.into(),
        );
        let objects = agent.objects(&profile.id).await.unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].name, index);
        let columns = agent.describe(&profile.id, None, &index).await.unwrap();
        assert_eq!(columns.len(), 2);
        let visible = columns
            .iter()
            .find(|column| column.name == "visible")
            .unwrap();
        assert_eq!(visible.declared_type, "keyword");
        assert!(columns.iter().any(|column| column.name == "rank"));
        assert!(!columns.iter().any(|column| column.name == "hidden"));
        assert!(
            store
                .pair_agent(
                    "Query denied".into(),
                    profile.id.clone(),
                    vec![ObjectGrant {
                        query: true,
                        ..scope(&index)
                    }],
                )
                .await
                .is_err()
        );
        assert!(agent.describe(&profile.id, None, &alias).await.is_err());
        assert_eq!(client.index_structure(&index).await.unwrap().1.len(), 3);
        http.delete(&index_url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert!(agent.objects(&profile.id).await.unwrap().is_empty());
        create_index().await.unwrap().error_for_status().unwrap();
        assert!(agent.objects(&profile.id).await.unwrap().is_empty());
        assert!(agent.describe(&profile.id, None, &index).await.is_err());
        store.revoke_agent(&pairing.grant.id).unwrap();
        assert!(agent.objects(&profile.id).await.is_err());
        store.delete(&profile.id).unwrap();
        http.delete(&index_url)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "requires the Elasticsearch index metadata role fixture on port 39202"]
async fn elastic_metadata_role_can_save_and_pair() {
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "Index metadata fixture".into(),
                read_only: true,
                target: Target {
                    engine: SearchEngine::Elasticsearch,
                    endpoint: "http://127.0.0.1:39202".into(),
                    namespace: String::new(),
                    database: String::new(),
                    user: "dbspoke_metadata".into(),
                    ca_file: None,
                },
                api_key: Some("dbspoke-local-fixture-reader".into()),
            },
        )
        .await
        .unwrap();
    let client = SearchClient::from_profile(&profile, true).unwrap();
    let indexes = client.indexes(0, 100).await.unwrap();
    assert_eq!(indexes.total, 1);
    assert_eq!(indexes.results[0].uid, "dbspoke_batch");
    assert_eq!(
        client
            .index_structure("dbspoke_batch")
            .await
            .unwrap()
            .1
            .len(),
        2
    );
    let scope = |name: &str| {
        vec![ObjectGrant {
            schema: None,
            name: name.into(),
            fields: vec!["visible".into()],
            query: false,
        }]
    };
    assert!(
        store
            .pair_agent(
                "Out of scope".into(),
                profile.id.clone(),
                scope("dbspoke_other")
            )
            .await
            .is_err()
    );
    let pairing = store
        .pair_agent(
            "Metadata".into(),
            profile.id.clone(),
            scope("dbspoke_batch"),
        )
        .await
        .unwrap();
    let session = Session::new(
        store.clone(),
        pairing.grant.id.clone(),
        pairing.token.into(),
    );
    assert_eq!(
        session.objects(&profile.id).await.unwrap()[0].name,
        "dbspoke_batch"
    );
    let fields = session
        .describe(&profile.id, None, "dbspoke_batch")
        .await
        .unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].name, "visible");
    store.revoke_agent(&pairing.grant.id).unwrap();
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated Milvus instance on 127.0.0.1:39530"]
async fn milvus_agent_pins_collection_id() {
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let endpoint = "http://127.0.0.1:39530";
    let name = format!("dbspoke_{}", uuid::Uuid::new_v4().simple());
    let target = Target {
        engine: SearchEngine::Milvus,
        endpoint: endpoint.into(),
        namespace: String::new(),
        database: String::new(),
        user: String::new(),
        ca_file: None,
    };
    SearchClient::new(&target, Zeroizing::default(), true).unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let collection = async |action: &str| {
        let mut body = json!({"collectionName": name});
        if action == "create" {
            body["dimension"] = json!(2);
        }
        let result: Value = http
            .post(format!("{endpoint}/v2/vectordb/collections/{action}"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(result["code"], 0, "{action}: {result}");
        result
    };
    let create = async || {
        collection("create").await;
        let info = collection("describe").await;
        let id = info["data"]["collectionID"].as_i64().unwrap();
        assert!(id > 0);
        id
    };
    let original = create().await;
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "Milvus fixture".into(),
                read_only: true,
                api_key: None,
                target,
            },
        )
        .await
        .unwrap();
    let pair = async |label: &str| {
        let pairing = store
            .pair_agent(
                label.into(),
                profile.id.clone(),
                vec![ObjectGrant {
                    schema: None,
                    name: name.clone(),
                    fields: vec!["id".into()],
                    query: false,
                }],
            )
            .await
            .unwrap();
        Session::new(store.clone(), pairing.grant.id, pairing.token.into())
    };
    let previous = pair("original").await;
    assert_eq!(previous.objects(&profile.id).await.unwrap().len(), 1);
    previous.describe(&profile.id, None, &name).await.unwrap();
    collection("drop").await;
    assert!(previous.objects(&profile.id).await.unwrap().is_empty());
    assert_ne!(create().await, original);
    let current = pair("replacement").await;
    current.describe(&profile.id, None, &name).await.unwrap();
    assert!(previous.objects(&profile.id).await.unwrap().is_empty());
    assert!(previous.describe(&profile.id, None, &name).await.is_err());
    collection("drop").await;
}

#[tokio::test]
#[ignore = "requires a local Chroma v2 fixture on port 38000"]
async fn chroma_agent_pins_collection_uuid() {
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let endpoint = "http://127.0.0.1:38000";
    let name = format!("dbspoke-{}", uuid::Uuid::new_v4().simple());
    let collections =
        format!("{endpoint}/api/v2/tenants/default_tenant/databases/default_database/collections");
    SearchClient::new(
        &Target {
            engine: SearchEngine::Chroma,
            endpoint: endpoint.into(),
            namespace: String::new(),
            database: String::new(),
            user: String::new(),
            ca_file: None,
        },
        Zeroizing::default(),
        true,
    )
    .unwrap();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let create = || async {
        let info: Value = http
            .post(&collections)
            .json(&json!({"name": name}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        info["id"].as_str().unwrap().to_owned()
    };
    let delete = || http.delete(format!("{collections}/{name}")).send();
    let seed = |id: String, document: &'static str| {
        http.post(format!("{collections}/{id}/upsert"))
            .json(&json!({"ids": ["id-1"], "documents": [document], "embeddings": [[0.1, 0.2]]}))
            .send()
    };
    let original = create().await;
    seed(original.clone(), "original")
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "Chroma fixture".into(),
                read_only: true,
                api_key: None,
                target: Target {
                    engine: SearchEngine::Chroma,
                    endpoint: endpoint.into(),
                    namespace: String::new(),
                    database: String::new(),
                    user: String::new(),
                    ca_file: None,
                },
            },
        )
        .await
        .unwrap();
    let pairing = store
        .pair_agent(
            "Chroma fixture".into(),
            profile.id.clone(),
            vec![ObjectGrant {
                schema: None,
                name: name.clone(),
                fields: vec!["document".into()],
                query: true,
            }],
        )
        .await
        .unwrap();
    let agent = Session::new(store.clone(), pairing.grant.id, pairing.token.into());
    let request = RecordsRequest {
        connection: profile.id.clone(),
        object: name.clone(),
        schema: None,
        fields: vec!["document".into()],
        equals: Vec::new(),
        sort: Vec::new(),
        limit: Some(1),
        cursor: None,
    };
    let page = agent.read(&request, 0).await.unwrap();
    assert_eq!(page.rows[0][0].display(), "original");
    delete().await.unwrap().error_for_status().unwrap();
    assert!(agent.objects(&profile.id).await.unwrap().is_empty());
    let replacement = create().await;
    assert_ne!(replacement, original);
    seed(replacement, "replacement")
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert!(agent.objects(&profile.id).await.unwrap().is_empty());
    assert!(agent.describe(&profile.id, None, &name).await.is_err());
    assert!(agent.read(&request, 0).await.is_err());
    assert!(
        agent
            .read_at_revision(&request, 0, page.source_revision.as_deref())
            .await
            .is_err()
    );
    delete().await.unwrap().error_for_status().unwrap();
}

#[tokio::test]
#[ignore = "requires the seven search and vector fixtures in the verification guide"]
async fn search_workbench_reads_and_edits_records_in_batch() {
    let id = uuid::Uuid::new_v4().to_string();
    let numeric_id = i64::from(uuid::Uuid::new_v4().as_u128() as u32) + 1;
    let mut failures = Vec::new();
    for (engine, port, name) in [
        (SearchEngine::Elasticsearch, 39200, "dbspoke_batch"),
        (SearchEngine::Opensearch, 39201, "dbspoke_batch"),
        (SearchEngine::Typesense, 38108, "dbspoke_batch"),
        (SearchEngine::Chroma, 38000, "dbspoke_batch"),
        (SearchEngine::Qdrant, 36333, "dbspoke_batch"),
        (SearchEngine::Milvus, 39530, "dbspoke_batch"),
        (SearchEngine::Weaviate, 38081, "DbspokeBatch"),
    ] {
        let (key, field) = match engine {
            SearchEngine::Elasticsearch | SearchEngine::Opensearch => {
                (id.clone(), "/_source/visible")
            }
            SearchEngine::Chroma => (id.clone(), "/document"),
            SearchEngine::Qdrant => (id.clone(), "/payload/visible"),
            SearchEngine::Milvus => (numeric_id.to_string(), "/visible"),
            SearchEngine::Weaviate => (id.clone(), "/properties/visible"),
            _ => (id.clone(), "/visible"),
        };
        let record = |value| match engine {
            SearchEngine::Elasticsearch | SearchEngine::Opensearch => {
                json!({"_id":id,"_source":{"visible":value}})
            }
            SearchEngine::Chroma => json!({"id":id,"document":value,"embedding":[0.6,0.8]}),
            SearchEngine::Qdrant => json!({"id":id,"payload":{"visible":value},"vector":[1,0]}),
            SearchEngine::Milvus => json!({"id":numeric_id,"visible":value,"vector":[1,0]}),
            SearchEngine::Weaviate => {
                json!({"id":id,"properties":{"visible":value},"vector":[1,0]})
            }
            _ => json!({"id":id,"visible":value,"hidden":"fixture"}),
        };
        let result: dbspoke_core::Result<()> = async {
            let target = Target {
                engine,
                endpoint: format!("http://127.0.0.1:{port}"),
                namespace: String::new(),
                database: String::new(),
                user: String::new(),
                ca_file: None,
            };
            let token = if engine == SearchEngine::Typesense {
                "dbspoke-fixture-only"
            } else {
                ""
            };
            let client = SearchClient::new(&target, Zeroizing::new(token.into()), false)?;
            let at = |step, error| dbspoke_core::Error::Invalid(format!("{step}: {error}"));
            client.test().await.map_err(|error| at("connect", error))?;
            let (_, columns) = client
                .index_structure(name)
                .await
                .map_err(|error| at("structure", error))?;
            assert!(!columns.is_empty(), "{engine:?}");
            client
                .edit_sync_document(name, None, Some(record("first")))
                .await
                .map_err(|error| at("insert", error))?;
            let original = client
                .document(name, &key)
                .await
                .map_err(|error| at("get insert", error))?;
            assert_eq!(original.pointer(field), Some(&json!("first")), "{engine:?}");
            let page = client
                .search(
                    name,
                    Search {
                        text: String::new(),
                        filter: None,
                        fields: None,
                        offset: 0,
                        limit: 20,
                    },
                )
                .await
                .map_err(|error| at("search", error))?;
            assert!(!page.hits.is_empty(), "{engine:?}");
            client
                .edit_sync_document(name, Some(&original), Some(record("second")))
                .await
                .map_err(|error| at("update", error))?;
            let current = client
                .document(name, &key)
                .await
                .map_err(|error| at("get update", error))?;
            assert_eq!(current.pointer(field), Some(&json!("second")), "{engine:?}");
            assert!(
                client
                    .edit_sync_document(name, Some(&original), Some(record("stale")))
                    .await
                    .is_err(),
                "{engine:?} stale update"
            );
            client
                .edit_sync_document(name, Some(&current), None)
                .await
                .map_err(|error| at("delete", error))?;
            assert!(
                client.document(name, &key).await.is_err(),
                "{engine:?} deleted document"
            );
            Ok(())
        }
        .await;
        match result {
            Ok(()) => eprintln!("{engine:?}: read and edit passed"),
            Err(error) => failures.push(format!("{engine:?}: {error}")),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
#[ignore = "requires an independent CockroachDB database"]
async fn postgres_wire_cockroachdb() {
    let uri = std::env::var("DBSPOKE_TEST_COCKROACHDB_URI").unwrap();
    let imported = parse_network_dsn(&uri, Some(Driver::Cockroachdb)).unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let target = imported.target;
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "CockroachDB fixture".into(),
                read_only: false,
                target: target.clone(),
                password: imported.password,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    let mut session = NetworkSession::open(target.clone(), credentials(), false, Arc::default())
        .await
        .unwrap()
        .unwrap();
    for (sql, in_transaction) in [
        (
            format!(
                "CREATE TABLE {table} (id BIGINT PRIMARY KEY, amount DECIMAL(24, 3), label STRING, private_col STRING)"
            ),
            false,
        ),
        ("BEGIN".into(), true),
        (
            format!("INSERT INTO {table} VALUES (1, 9007199254740993.001, 'alpha', 'secret')"),
            true,
        ),
        ("ROLLBACK".into(), false),
        ("BEGIN".into(), true),
        (
            format!("INSERT INTO {table} VALUES (1, 9007199254740993.001, 'alpha', 'secret')"),
            true,
        ),
        ("COMMIT".into(), false),
    ] {
        let output = session.execute(&sql, Arc::default()).await.unwrap();
        assert!(output.error.is_none(), "{sql}: {:?}", output.error);
        assert_eq!(session.in_transaction(), in_transaction, "{sql}");
    }
    assert!(
        target
            .schemas(credentials())
            .await
            .unwrap()
            .contains(&"public".into())
    );
    assert!(
        target
            .schema_objects(credentials(), Some("public"))
            .await
            .unwrap()
            .iter()
            .any(|object| object.name == table && object.kind == "table")
    );
    let preview = target
        .browse(credentials(), "public", &table, 0, false)
        .await
        .unwrap();
    let page = serde_json::to_value(preview).unwrap();
    assert_eq!(page["editable"], true);
    assert_eq!(page["rows"][0][1]["value"], "9007199254740993.001");
    let edit = || {
        serde_json::from_value::<Change>(json!({
            "kind": "update", "original": page["rows"][0],
            "values": [{"column": 1, "value": {"type": "decimal", "value": "9007199254740993.002"}}]
        }))
        .unwrap()
    };
    let columns = [
        "id".into(),
        "amount".into(),
        "label".into(),
        "private_col".into(),
    ];
    assert_eq!(
        apply_network_changes(&profile, "public", &table, &columns, vec![edit()])
            .await
            .unwrap(),
        1
    );
    assert!(
        apply_network_changes(&profile, "public", &table, &columns, vec![edit()])
            .await
            .is_err()
    );
    let second_insert = session
        .execute(
            &format!("INSERT INTO {table} VALUES (2, 3.001, 'zeta', 'secret')"),
            Arc::default(),
        )
        .await
        .unwrap();
    assert!(second_insert.error.is_none(), "{:?}", second_insert.error);
    let scope = ObjectGrant {
        schema: Some("public".into()),
        name: table.clone(),
        fields: vec!["id".into(), "amount".into(), "label".into()],
        query: true,
    };
    let pairing = store
        .pair_agent(
            "Cockroach structured query".into(),
            profile.id.clone(),
            vec![scope],
        )
        .await
        .unwrap();
    let grant_id = pairing.grant.id.clone();
    let agent = Session::new(store.clone(), grant_id.clone(), pairing.token.into());
    let request = RecordsRequest {
        connection: profile.id.clone(),
        schema: Some("public".into()),
        object: table.clone(),
        fields: vec!["amount".into()],
        equals: vec![dbspoke_core::agent::Equality {
            field: "id".into(),
            value: dbspoke_core::agent::FilterValue::Integer("1".into()),
        }],
        sort: vec![dbspoke_core::agent::Sort {
            field: "id".into(),
            descending: false,
        }],
        limit: Some(1),
        cursor: None,
    };
    let mut second_row = request.clone();
    second_row.equals.clear();
    second_row.sort = vec![dbspoke_core::agent::Sort {
        field: "label".into(),
        descending: false,
    }];
    let first_page = agent.read(&second_row, 0).await.unwrap();
    assert_eq!(first_page.rows[0][0].display(), "9007199254740993.002");
    assert!(first_page.has_more);
    let next_page = agent.read(&second_row, 1).await.unwrap();
    assert_eq!(next_page.rows.len(), 1);
    assert_eq!(next_page.rows[0][0].display(), "3.001");
    let filtered = agent.read(&request, 0).await.unwrap();
    assert_eq!(filtered.rows.len(), 1);
    assert_eq!(filtered.rows[0][0].display(), "9007199254740993.002");
    let mut denied_request = request.clone();
    denied_request.fields = vec!["private_col".into()];
    assert!(agent.read(&denied_request, 0).await.is_err());
    let mut replacement =
        NetworkSession::open(target.clone(), credentials(), false, Arc::default())
            .await
            .unwrap()
            .unwrap();
    for sql in [
        format!("DROP TABLE {table}"),
        format!(
            "CREATE TABLE {table} (id BIGINT PRIMARY KEY, amount DECIMAL(24, 3), label STRING, private_col STRING)"
        ),
    ] {
        let output = replacement.execute(&sql, Arc::default()).await.unwrap();
        assert!(output.error.is_none(), "{sql}: {:?}", output.error);
    }
    assert!(agent.read(&request, 0).await.is_err());
    store.revoke_agent(&grant_id).unwrap();
    assert!(agent.read(&request, 0).await.is_err());
    let updated = target
        .browse(credentials(), "public", &table, 0, true)
        .await
        .unwrap();
    let updated = serde_json::to_value(updated).unwrap();
    assert_eq!(updated["editable"], false);
    assert!(updated["rows"].as_array().unwrap().is_empty());
    let output = session
        .execute(&format!("DROP TABLE {table}"), Arc::default())
        .await
        .unwrap();
    assert!(output.error.is_none(), "{:?}", output.error);
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires an independent HighGo instance configured for SM3 authentication"]
async fn postgres_wire_highgo_sm3() {
    use futures_util::FutureExt;

    let uri = Zeroizing::new(std::env::var("DBSPOKE_TEST_HIGHGO_URI").unwrap());
    let imported = parse_network_dsn(&uri, Some(Driver::Highgo)).unwrap();
    let target = imported.target;
    let password = std::env::var("DBSPOKE_TEST_HIGHGO_PASSWORD")
        .ok()
        .or(imported.password);
    let credentials = || NetworkCredentials::from_password(password.as_deref().unwrap_or_default());
    let mut session = NetworkSession::open(target.clone(), credentials(), false, Arc::default())
        .await
        .unwrap()
        .unwrap();
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    let outcome = std::panic::AssertUnwindSafe(async {
        let setup =
            format!("CREATE TABLE {table} (id BIGINT PRIMARY KEY, label VARCHAR(32) NOT NULL)");
        let created = session.execute(&setup, Arc::default()).await.unwrap();
        assert!(created.error.is_none(), "{:?}", created.error);

        let inserted = session
            .execute(
                &format!("INSERT INTO {table} VALUES (1, 'highgo-sm3')"),
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(inserted.error.is_none(), "{:?}", inserted.error);

        let selected = session
            .execute(
                &format!("SELECT label FROM {table} WHERE id = 1"),
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(selected.error.is_none(), "{:?}", selected.error);
        assert_eq!(selected.results.len(), 1);
        assert_eq!(selected.results[0].rows.len(), 1);
        assert_eq!(selected.results[0].rows[0][0].display(), "highgo-sm3");
    })
    .catch_unwind()
    .await;
    let cleanup = target
        .execute(
            credentials(),
            &format!("DROP TABLE {table}"),
            false,
            Arc::default(),
        )
        .await
        .unwrap();
    assert!(cleanup.error.is_none(), "{:?}", cleanup.error);
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
#[ignore = "requires an independent KWDB time-series database"]
async fn postgres_wire_kwdb() {
    let uri = std::env::var("DBSPOKE_TEST_KWDB_URI").unwrap();
    let imported = parse_network_dsn(&uri, Some(Driver::Kwdb)).unwrap();
    let target = imported.target;
    let credentials =
        || NetworkCredentials::from_password(imported.password.as_deref().unwrap_or_default());
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "KWDB fixture".into(),
                read_only: false,
                target: target.clone(),
                password: imported.password.clone(),
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let mut session = NetworkSession::open_in_schema(
        target.clone(),
        credentials(),
        false,
        Arc::default(),
        Some("public"),
    )
    .await
    .unwrap()
    .unwrap();
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    let setup = format!(
        "CREATE TABLE {table} (ts TIMESTAMP NOT NULL, amount INT4, payload VARBYTES)
         ATTRIBUTES (device VARCHAR NOT NULL) PRIMARY TAGS (device)"
    );
    let created = session.execute(&setup, Arc::default()).await.unwrap();
    assert!(created.error.is_none(), "{:?}", created.error);
    let outcome = std::panic::AssertUnwindSafe(async {
        let insert = format!("INSERT INTO {table} VALUES (1786111110000, 7, b'x', 'd1')");
        let schemas = target.schemas(credentials()).await.unwrap();
        assert_eq!(schemas, ["public"]);
        let objects = target.schema_objects(credentials(), None).await.unwrap();
        assert!(
            objects
                .iter()
                .any(|object| object.name == table && object.kind == "table")
        );
        assert!(
            objects
                .iter()
                .all(|object| object.schema.as_deref() != Some("kwdb_internal"))
        );
        let columns = target
            .describe(credentials(), "public", &table)
            .await
            .unwrap();
        assert_eq!(
            columns
                .iter()
                .map(|column| column.name.as_str())
                .collect::<Vec<_>>(),
            ["ts", "amount", "payload", "device"]
        );
        verify_agent_structure(&store, &profile.id, "public", &table, "amount").await;
        let indexes = target
            .indexes(credentials(), "public", &table)
            .await
            .unwrap();
        assert!(indexes.iter().any(|index| index.primary_key));
        let catalog = target.sql_catalog(credentials()).await.unwrap();
        assert!(
            catalog
                .fields
                .iter()
                .any(|field| field.table == table && field.name == "device")
        );
        assert!(
            catalog
                .fields
                .iter()
                .all(|field| field.schema != "kwdb_internal")
        );
        let preview = target
            .browse(credentials(), "public", &table, 0, true)
            .await
            .unwrap();
        let preview = serde_json::to_value(preview).unwrap();
        assert!(preview["rows"].as_array().unwrap().is_empty());

        let result = session.execute(&insert, Arc::default()).await.unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert!(!session.in_transaction());
        let preview = target
            .browse(credentials(), "public", &table, 0, false)
            .await
            .unwrap();
        let preview = serde_json::to_value(preview).unwrap();
        assert_eq!(preview["editable"], false);
        assert_eq!(preview["rows"][0][1]["value"], "7");
        assert_eq!(preview["rows"][0][2]["value"], "0x78");
        assert_eq!(preview["rows"][0][3]["value"], "d1");
        let delete =
            serde_json::from_value(json!({"kind":"delete", "original":preview["rows"][0]}))
                .unwrap();
        let names = columns
            .iter()
            .map(|column| column.name.clone())
            .collect::<Vec<_>>();
        let denied = apply_network_changes(&profile, "public", &table, &names, vec![delete])
            .await
            .unwrap_err();
        assert!(
            denied.to_string().contains("KWDB 网格提交要求关系库"),
            "{denied}"
        );
        let read = target
            .execute(
                credentials(),
                &format!("SELECT amount FROM public.{table}"),
                true,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(read.error.is_none(), "{:?}", read.error);
        assert_eq!(read.results[0].rows[0][0].display(), "7");
        assert!(matches!(
            target
                .execute(credentials(), &insert, true, Arc::default())
                .await,
            Err(dbspoke_core::Error::Invalid(_))
        ));

        let read_samples = format!("SELECT amount, device FROM {table} ORDER BY device");
        for sql in [
            format!("INSERT INTO {table} VALUES (1786111110000, 8, b'y', 'd2')"),
            format!("INSERT INTO {table} VALUES (1786111110000, 9, b'z', 'd1')"),
        ] {
            let report = session.execute(&sql, Arc::default()).await.unwrap();
            assert!(report.error.is_none(), "{:?}", report.error);
        }
        let report = session
            .execute(&read_samples, Arc::default())
            .await
            .unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);
        let rows = &report.results[0].rows;
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0][0].display(), rows[0][1].display()), ("9", "d1"));
        assert_eq!((rows[1][0].display(), rows[1][1].display()), ("8", "d2"));

        let delete =
            format!("DELETE FROM {table} WHERE device = 'd1' AND ts = '2026-08-07 13:58:30+00'");
        assert!(matches!(
            target
                .execute(credentials(), &delete, true, Arc::default())
                .await,
            Err(dbspoke_core::Error::Invalid(_))
        ));
        let report = session.execute(&delete, Arc::default()).await.unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);
        let report = session
            .execute(&read_samples, Arc::default())
            .await
            .unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);
        let rows = &report.results[0].rows;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0][0].display(), rows[0][1].display()), ("8", "d2"));

        let samples = (1..=101)
            .rev()
            .map(|index| format!("(1786111112000, {index}, b'x', 'page-{index}')"))
            .collect::<Vec<_>>()
            .join(", ");
        let report = session
            .execute(
                &format!("INSERT INTO {table} VALUES {samples}"),
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);

        let mut amounts = Vec::new();
        for (offset, expected_len, expected_more) in [(0, 100, true), (100, 2, false)] {
            let page = target
                .browse(credentials(), "public", &table, offset, true)
                .await
                .unwrap();
            let page = serde_json::to_value(page).unwrap();
            let rows = page["rows"].as_array().unwrap();
            assert_eq!(rows.len(), expected_len);
            assert_eq!(page["hasMore"], expected_more);
            assert_eq!(page["editable"], false);
            amounts.extend(
                rows.iter()
                    .map(|row| row[1]["value"].as_str().unwrap().to_owned()),
            );
        }
        let expected: Vec<_> = std::iter::once(8)
            .chain(1..=101)
            .map(|value| value.to_string())
            .collect();
        assert_eq!(amounts, expected);
        let range = dbspoke_core::TimeRange {
            start: "2026-08-07T21:58:30.000000001+08:00".into(),
            stop: "2026-08-07T13:58:32.000000001Z".into(),
        };
        for (offset, count, first, more) in [(0, 100, "1", true), (100, 1, "101", false)] {
            let page = target
                .browse_with_time_range(credentials(), "public", &table, offset, true, Some(&range))
                .await
                .unwrap();
            let page = serde_json::to_value(page).unwrap();
            assert_eq!(page["supportsTimeRange"], true);
            assert_eq!(page["rows"].as_array().unwrap().len(), count);
            assert_eq!(page["rows"][0][1]["value"], first);
            assert_eq!(page["hasMore"], more);
        }
    });
    use futures_util::FutureExt;
    let outcome = outcome.catch_unwind().await;
    let cleanup = target
        .execute(
            credentials(),
            &format!("DROP TABLE public.{table}"),
            false,
            Arc::default(),
        )
        .await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(cleanup.unwrap().error.is_none());
}

#[tokio::test]
#[ignore = "requires an independent KWDB time-series database"]
async fn postgres_wire_kwdb_fractional_preview() {
    use futures_util::FutureExt;

    let uri = Zeroizing::new(std::env::var("DBSPOKE_TEST_KWDB_URI").unwrap());
    let imported = parse_network_dsn(&uri, Some(Driver::Kwdb)).unwrap();
    let target = imported.target;
    let credentials =
        || NetworkCredentials::from_password(imported.password.as_deref().unwrap_or_default());
    let run = async |sql: String| {
        let report = target
            .execute(credentials(), &sql, false, Arc::default())
            .await
            .unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);
    };
    for (precision, fractional) in [(6, "00000"), (9, "00000000")] {
        let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
        run(format!(
            r#"CREATE TABLE public.{table} ("event time" TIMESTAMP({precision}) NOT NULL, reading INT4)
             ATTRIBUTES (device VARCHAR NOT NULL) PRIMARY TAGS (device)"#
        )).await;
        let outcome = std::panic::AssertUnwindSafe(async {
            let at = |tick| format!("2026-08-01T00:00:00.{fractional}{tick}Z");
            let values = (1..=3)
                .map(|tick| format!("('{}', {tick}, 'd1')", at(tick)))
                .collect::<Vec<_>>()
                .join(", ");
            run(format!("INSERT INTO public.{table} VALUES {values}")).await;
            let range = dbspoke_core::TimeRange {
                start: at(2),
                stop: at(3),
            };
            let page = target
                .browse_with_time_range(credentials(), "public", &table, 0, true, Some(&range))
                .await
                .unwrap();
            let page = serde_json::to_value(page).unwrap();
            assert_eq!(page["supportsTimeRange"], true);
            assert_eq!(page["rows"].as_array().unwrap().len(), 1);
            assert_eq!(page["rows"][0][1]["value"], "2");
        })
        .catch_unwind()
        .await;
        run(format!("DROP TABLE public.{table}")).await;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }
}

#[tokio::test]
#[ignore = "requires an independent QuestDB instance"]
async fn postgres_wire_questdb() {
    let uri = Zeroizing::new(std::env::var("DBSPOKE_TEST_QUESTDB_URI").unwrap());
    let imported = parse_network_dsn(&uri, Some(Driver::Questdb)).unwrap();
    let target = imported.target;
    let password = std::env::var("DBSPOKE_TEST_QUESTDB_PASSWORD")
        .ok()
        .or(imported.password);
    let credentials = || NetworkCredentials::from_password(password.as_deref().unwrap_or_default());
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "QuestDB fixture".into(),
                read_only: false,
                target: target.clone(),
                password: password.clone(),
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let mut session = NetworkSession::open(target.clone(), credentials(), false, Arc::default())
        .await
        .unwrap()
        .unwrap();
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    let setup = format!(
        "CREATE TABLE {table} (id LONG, ts TIMESTAMP, note VARCHAR) TIMESTAMP(ts) PARTITION BY DAY WAL"
    );
    let result = session.execute(&setup, Arc::default()).await.unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    let outcome = std::panic::AssertUnwindSafe(async {
        let insert = format!(
            "INSERT INTO {table} (id, ts) SELECT x, timestamp_sequence('2026-08-01', 1000) FROM long_sequence(101)"
        );
        let result = session.execute(&insert, Arc::default()).await.unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(target.schemas(credentials()).await.unwrap(), ["public"]);
        assert!(
            target
                .schema_objects(credentials(), Some("public"))
                .await
                .unwrap()
                .iter()
                .any(|object| object.name == table)
        );
        assert_eq!(
            target
                .describe(credentials(), "public", &table)
                .await
                .unwrap()[0]
                .name,
            "id"
        );
        assert!(
            target
                .indexes(credentials(), "public", &table)
                .await
                .unwrap()
                .is_empty()
        );
        verify_agent_structure(&store, &profile.id, "public", &table, "id").await;
        let count_sql = format!("SELECT count() FROM {table}");
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let result = session.execute(&count_sql, Arc::default()).await.unwrap();
                assert!(result.error.is_none(), "{:?}", result.error);
                if result.results[0].rows[0][0].display() == "101" {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("QuestDB WAL rows did not become visible");
        for (offset, count, more) in [(0, 100, true), (100, 1, false)] {
            let page = target
                .browse(credentials(), "public", &table, offset, false)
                .await
                .unwrap();
            let page = serde_json::to_value(page).unwrap();
            assert_eq!(page["rows"].as_array().unwrap().len(), count);
            assert_eq!(page["hasMore"], more);
            assert_eq!(page["rows"][0][0]["value"], (101 - offset).to_string());
        }
        let range = dbspoke_core::TimeRange {
            start: "2026-08-01T08:00:00.001000001+08:00".into(),
            stop: "2026-08-01T00:00:00.004Z".into(),
        };
        for (offset, expected) in [(0, vec!["4", "3"]), (1, vec!["3"]), (2, vec![])] {
            let page = target
                .browse_with_time_range(credentials(), "public", &table, offset, true, Some(&range))
                .await
                .unwrap();
            let page = serde_json::to_value(page).unwrap();
            let ids = page["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row[0]["value"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(ids, expected);
            assert_eq!(page["hasMore"], false);
        }
        assert!(matches!(
            target
                .execute(credentials(), &insert, true, Arc::default())
                .await,
            Err(dbspoke_core::Error::Invalid(_))
        ));
        let result = session
            .execute(&format!("SELECT count() FROM {table}"), Arc::default())
            .await
            .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(result.results[0].rows[0][0].display(), "101");

        let update = format!("UPDATE {table} SET note = 'updated' WHERE id = 1");
        let delete_partition = format!("ALTER TABLE {table} DROP PARTITION LIST '2026-08-01'");
        for statement in [&update, &delete_partition] {
            assert!(matches!(
                target
                    .execute(credentials(), statement, true, Arc::default())
                    .await,
                Err(dbspoke_core::Error::Invalid(_))
            ));
        }
        let second_partition =
            format!("INSERT INTO {table} VALUES (102, '2026-08-02T00:00:00Z', 'keep')");
        for statement in [&second_partition, &update] {
            let report = session.execute(statement, Arc::default()).await.unwrap();
            assert!(report.error.is_none(), "{:?}", report.error);
        }
        let selective = format!("SELECT id, note FROM {table} WHERE note IS NOT NULL ORDER BY id");
        wait_for_quest_rows(
            &mut session,
            &selective,
            &[("1", "updated"), ("102", "keep")],
        )
        .await;
        let row_delete = format!("DELETE FROM {table} WHERE id = 1");
        let report = session.execute(&row_delete, Arc::default()).await.unwrap();
        assert!(report.error.is_some(), "QuestDB now accepts row DELETE");
        let report = session
            .execute(&delete_partition, Arc::default())
            .await
            .unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);
        wait_for_quest_rows(
            &mut session,
            &format!("SELECT id, note FROM {table}"),
            &[("102", "keep")],
        )
        .await;
    });
    use futures_util::FutureExt;
    let outcome = outcome.catch_unwind().await;
    let cleanup = session
        .execute(&format!("DROP TABLE {table}"), Arc::default())
        .await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(cleanup.unwrap().error.is_none());
}

async fn wait_for_quest_rows(session: &mut NetworkSession, sql: &str, expected: &[(&str, &str)]) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let report = session.execute(sql, Arc::default()).await.unwrap();
            assert!(report.error.is_none(), "{:?}", report.error);
            let rows = &report.results[0].rows;
            if rows.len() == expected.len()
                && rows
                    .iter()
                    .zip(expected)
                    .all(|(row, (id, note))| row[0].display() == *id && row[1].display() == *note)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("QuestDB WAL did not apply the expected changes");
}

#[tokio::test]
#[ignore = "requires an independent QuestDB instance with TIMESTAMP_NS"]
async fn postgres_wire_questdb_nanosecond_preview() {
    use futures_util::FutureExt;

    let uri = Zeroizing::new(std::env::var("DBSPOKE_TEST_QUESTDB_URI").unwrap());
    let imported = parse_network_dsn(&uri, Some(Driver::Questdb)).unwrap();
    let target = imported.target;
    let password = std::env::var("DBSPOKE_TEST_QUESTDB_PASSWORD")
        .ok()
        .or(imported.password);
    let credentials = || NetworkCredentials::from_password(password.as_deref().unwrap_or_default());
    let run = async |sql: String| {
        let report = target
            .execute(credentials(), &sql, false, Arc::default())
            .await
            .unwrap();
        assert!(report.error.is_none(), "{:?}", report.error);
    };
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    run(format!(
        "CREATE TABLE {table} (id LONG, ts TIMESTAMP_NS) TIMESTAMP(ts) PARTITION BY DAY BYPASS WAL"
    ))
    .await;
    let outcome = std::panic::AssertUnwindSafe(async {
        run(format!(
            "INSERT INTO {table} VALUES (1, CAST('2026-08-01T00:00:00.000000001Z' AS TIMESTAMP_NS)),
             (2, CAST('2026-08-01T00:00:00.000000002Z' AS TIMESTAMP_NS)),
             (3, CAST('2026-08-01T00:00:00.000000003Z' AS TIMESTAMP_NS))"
        ))
        .await;
        let range = dbspoke_core::TimeRange {
            start: "2026-08-01T00:00:00.000000002Z".into(),
            stop: "2026-08-01T00:00:00.000000003Z".into(),
        };
        let page = target
            .browse_with_time_range(credentials(), "public", &table, 0, true, Some(&range))
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        assert_eq!(page["columns"][1]["declaredType"], "TIMESTAMP_NS");
        assert_eq!(page["rows"].as_array().unwrap().len(), 1);
        assert_eq!(page["rows"][0][0]["value"], "2");
    })
    .catch_unwind()
    .await;
    run(format!("DROP TABLE {table}")).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
#[ignore = "requires the empty dbspoke_rt SphinxQL index in the verification guide"]
async fn mysql_wire_sphinx_rt() {
    use futures_util::FutureExt;

    let target = parse_network_dsn("sphinxql://127.0.0.1:39306", None)
        .unwrap()
        .target;
    assert_eq!(target.driver, Driver::Sphinx);
    let credentials = NetworkCredentials::default;
    target.test(&credentials()).await.unwrap();
    let objects = target.objects(credentials()).await.unwrap();
    assert!(
        objects
            .iter()
            .any(|o| o.name == "dbspoke_rt" && o.kind == "index")
    );
    let fields = target
        .describe(credentials(), "default", "dbspoke_rt")
        .await
        .unwrap();
    assert!(
        fields
            .iter()
            .any(|c| c.name == "title" && c.declared_type == "field")
    );

    let execute = async |sql: &str, read_only| {
        let output = target
            .execute(credentials(), sql, read_only, Arc::default())
            .await
            .unwrap();
        assert!(output.error.is_none(), "{:?}", output.error);
        output.results.into_iter().next().unwrap()
    };
    let browse = async |offset| {
        let page = target
            .browse(credentials(), "default", "dbspoke_rt", offset, true)
            .await
            .unwrap();
        serde_json::to_value(page).unwrap()
    };
    assert!(browse(0).await["rows"].as_array().unwrap().is_empty());
    let values = (1..=101)
        .rev()
        .map(|id| format!("({id},'sample',1,'row{id}')"))
        .collect::<Vec<_>>()
        .join(",");
    let ids = (1..=101)
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let outcome = std::panic::AssertUnwindSafe(async {
        execute(
            &format!("INSERT INTO dbspoke_rt (id,title,rank_value,label) VALUES {values}"),
            false,
        )
        .await;
        execute("UPDATE dbspoke_rt SET rank_value=42 WHERE id=101", false).await;
        let first = browse(0).await;
        assert_eq!(first["columns"].as_array().unwrap().len(), 3);
        assert_eq!(first["rows"].as_array().unwrap().len(), 100);
        assert_eq!(first["rows"][0][0]["value"], "1");
        assert_eq!(first["hasMore"], true);
        assert_eq!(first["editable"], false);
        let last = browse(100).await;
        assert_eq!(last["rows"][0][2]["value"], "row101");
        assert_eq!(last["hasMore"], false);
        let hits = execute(
            "SELECT id, label FROM dbspoke_rt WHERE MATCH('sample') AND rank_value=42",
            true,
        )
        .await;
        assert_eq!(hits.rows.len(), 1);
        assert_eq!(hits.rows[0][0].display(), "101");
        let blocked = target
            .execute(
                credentials(),
                "DELETE FROM dbspoke_rt WHERE id=101",
                true,
                Arc::default(),
            )
            .await;
        assert!(blocked.is_err());
        assert_eq!(browse(100).await["rows"][0][1]["value"], "42");
    })
    .catch_unwind()
    .await;
    execute(
        &format!("DELETE FROM dbspoke_rt WHERE id IN ({ids})"),
        false,
    )
    .await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(browse(0).await["rows"].as_array().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "requires an independent YashanDB MySQL-mode fixture"]
async fn mysql_wire_yashandb() {
    mysql_wire_workbench("YASHANDB", Driver::Yashandb).await;
}

#[tokio::test]
#[ignore = "requires an independent OceanBase MySQL tenant"]
async fn mysql_wire_oceanbase() {
    mysql_wire_workbench("OCEANBASE_MYSQL", Driver::Oceanbase).await;
}

#[tokio::test]
#[ignore = "requires an independent TiDB fixture with metadata locking enabled"]
async fn mysql_wire_tidb() {
    mysql_wire_workbench("TIDB", Driver::Tidb).await;
}

#[tokio::test]
#[ignore = "requires an independent Doris FE and BE fixture"]
async fn mysql_analytics_doris() {
    mysql_analytics_workbench("DORIS", Driver::Diros, "UNIQUE").await;
}

#[tokio::test]
#[ignore = "requires an independent StarRocks FE and BE fixture"]
async fn mysql_analytics_starrocks() {
    mysql_analytics_workbench("STARROCKS", Driver::Starrocks, "UNIQUE").await;
}

#[tokio::test]
#[ignore = "requires a writable StarRocks fixture"]
async fn mysql_analytics_starrocks_primary() {
    mysql_analytics_workbench("STARROCKS", Driver::Starrocks, "PRIMARY").await;
}

async fn mysql_analytics_workbench(fixture: &str, driver: Driver, key_model: &str) {
    use futures_util::FutureExt;

    let uri = Zeroizing::new(std::env::var(format!("DBSPOKE_TEST_{fixture}_URI")).unwrap());
    let imported = parse_network_dsn(&uri, Some(driver)).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    support::allow_query_grants(&store);
    let saved = store
        .save_network(
            None,
            NetworkInput {
                name: format!("{fixture} fixture"),
                target: imported.target,
                password: imported.password,
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    drop(store);
    let store = Store::open(path).unwrap();
    support::allow_query_grants(&store);
    let profile = store.get(&saved.id).unwrap();
    let target = profile.network.as_ref().unwrap();
    assert_eq!(target.driver, driver);
    let credentials = || profile.network_credentials().unwrap();
    let schema = &target.database;
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    let run = async |sql: &str| {
        let result = target
            .execute(credentials(), sql, false, Arc::default())
            .await
            .unwrap();
        assert!(result.error.is_none(), "{sql}: {:?}", result.error);
        result
    };

    let primary = key_model == "PRIMARY";
    let create = format!(
        r#"CREATE TABLE {table} (id BIGINT NOT NULL, amount DECIMAL(24,3), INDEX idx_id (id) USING BITMAP)
           {key_model} KEY (id) DISTRIBUTED BY HASH(id) BUCKETS 1
           PROPERTIES ("replication_num"="1")"#
    );
    let outcome = async {
        run(&create).await;
        let objects = target
            .schema_objects(credentials(), Some(schema))
            .await
            .unwrap();
        assert!(
            objects
                .iter()
                .any(|object| object.name == table && object.kind == "table")
        );
        let columns = target
            .describe(credentials(), schema, &table)
            .await
            .unwrap();
        assert_eq!(columns.len(), 2);
        let indexes = target.indexes(credentials(), schema, &table).await.unwrap();
        assert_eq!(indexes.len(), 2);
        assert!(indexes[0].unique);
        assert_eq!(indexes[0].primary_key, primary);
        assert_eq!(indexes[0].name, format!("{key_model} KEY (`id`)"));
        assert_eq!(indexes[1].name, "idx_id");
        assert!(!indexes[1].unique && !indexes[1].primary_key);
        let catalog = target.sql_catalog(credentials()).await.unwrap();
        assert!(
            catalog
                .fields
                .iter()
                .any(|field| field.table == table && field.name == "amount")
        );

        run(&format!(
            "INSERT INTO {table} VALUES (2, 2.500), (1, 123456789012345678901.125)"
        ))
        .await;
        let page = target
            .browse(credentials(), schema, &table, 0, false)
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        assert_eq!(page["rows"].as_array().unwrap().len(), 2);
        assert_eq!(page["rows"][0][0]["value"], "1");
        assert_eq!(page["columns"][0]["primaryKey"], primary);
        assert_eq!(
            page["gridAccess"],
            json!({"fixedKey":["id"],"insert":true,"update":true,"delete":true})
        );
        assert_eq!(page["writeMode"], "perRow", "{}", page["readOnlyReason"]);
        let next = target
            .browse(credentials(), schema, &table, 1, true)
            .await
            .unwrap();
        let next = serde_json::to_value(next).unwrap();
        assert_eq!(next["rows"][0][0]["value"], "2");
        assert_eq!(next["editable"], false);
        assert!(
            next["readOnlyReason"]
                .as_str()
                .unwrap()
                .contains(if primary {
                    "按主键排序"
                } else {
                    "按唯一键排序"
                })
        );
        use dbspoke_core::{GridWriteMode, commit_network_grid_at_revision};
        let commit = async |changes: Value| {
            commit_network_grid_at_revision(
                &profile,
                schema,
                &table,
                &["id".into(), "amount".into()],
                serde_json::from_value(changes).unwrap(),
                GridWriteMode::PerRow,
                page["tableRevision"].as_str(),
            )
            .await
            .map(|result| serde_json::to_value(result).unwrap())
        };
        let insert = json!({"kind":"insert", "values":[
            {"column":0,"value":{"type":"integer","value":"9007199254740993"}},
            {"column":1,"value":{"type":"decimal","value":"9.125"}}
        ]});
        let result = commit(json!([
            {"kind":"update", "original":page["rows"][0], "values":[{"column":1,"value":{"type":"decimal","value":"-3.750"}}]},
            {"kind":"delete", "original":page["rows"][1]},
            insert,insert,
            {"kind":"delete", "original":page["rows"][0]},
            {"kind":"update", "original":page["rows"][0], "values":[{"column":0,"value":{"type":"integer","value":"8"}}]}
        ])).await.unwrap();
        let statuses: Vec<_> = result["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["status"])
            .collect();
        assert_eq!(
            statuses,
            [
                "applied", "applied", "applied", "failed", "failed", "failed"
            ],
            "{result}"
        );
        let result = run(&format!("SELECT id,amount FROM {table} ORDER BY id")).await;
        let rows = &result.results[0].rows;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][1].display(), "-3.750");
        assert_eq!(rows[1][0].display(), "9007199254740993");
        let delete = json!([{"kind":"delete", "original":rows[1]}]);
        let (first, concurrent) =
            tokio::join!(biased; commit(delete.clone()), commit(delete.clone()));
        assert_eq!(first.unwrap()["rows"][0]["status"], "applied");
        assert!(concurrent.unwrap_err().to_string().contains("本次未写入"));
        assert_eq!(commit(delete).await.unwrap()["rows"][0]["status"], "failed");
        run(&format!("INSERT INTO {table} VALUES (1, 7.125)")).await;
        run(&format!("DELETE FROM {table} WHERE id = 2")).await;
        let sql = format!("SELECT amount FROM {table} ORDER BY id");
        let result = target
            .execute(credentials(), &sql, true, Arc::default())
            .await
            .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert_eq!(result.results[0].rows.len(), 1);
        assert_eq!(result.results[0].rows[0][0].display(), "7.125");
        assert!(
            target
                .execute(
                    credentials(),
                    &format!("DELETE FROM {table} WHERE id = 1"),
                    true,
                    Arc::default()
                )
                .await
                .is_err()
        );
        run(&format!("DROP TABLE {table}")).await;
        run(&create).await;
        assert!(commit(json!([insert])).await.is_err());
        assert!(
            run(&format!("SELECT * FROM {table}")).await.results[0]
                .rows
                .is_empty()
        );
    };
    let result = std::panic::AssertUnwindSafe(outcome).catch_unwind().await;
    run(&format!("DROP TABLE IF EXISTS {table}")).await;
    store.delete(&saved.id).unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

async fn mysql_wire_workbench(fixture: &str, driver: Driver) {
    use futures_util::FutureExt;

    let uri = std::env::var(format!("DBSPOKE_TEST_{fixture}_URI")).unwrap();
    let target = parse_network_dsn(&uri, Some(driver)).unwrap().target;
    assert_eq!(target.driver, driver);
    let password = std::env::var(format!("DBSPOKE_TEST_{fixture}_PASSWORD")).unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    support::allow_query_grants(&store);
    let saved = store
        .save_network(
            None,
            NetworkInput {
                name: format!("{fixture} fixture"),
                read_only: false,
                target: target.clone(),
                password: Some(password),
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let profile = Store::open(path).unwrap().get(&saved.id).unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let run = async |sql: &str| {
        target
            .execute(credentials(), sql, false, Arc::default())
            .await
    };
    let schema = &target.database;
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    let reader = format!("{}_ro", &table[..20]);
    let mut reader_profile = None;
    let composite_grid = matches!(driver, Driver::Oceanbase | Driver::Yashandb);
    let fields = if composite_grid {
        "id BIGINT, amount DECIMAL(24, 3), shard INT DEFAULT 1, payload VARBINARY(16), PRIMARY KEY (id, shard)"
    } else {
        "id BIGINT PRIMARY KEY, amount DECIMAL(24, 3)"
    };
    let setup = format!("CREATE TABLE {table} ({fields})");
    let select = format!("SELECT amount FROM {table}");
    let cleanup = format!("DROP TABLE IF EXISTS {table}");
    let outcome = async {
        let result = run(&setup).await.unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        let empty = run(&select).await.unwrap();
        assert!(empty.error.is_none(), "{:?}", empty.error);
        assert!(empty.results[0].rows.is_empty());
        let empty_page = target
            .browse(credentials(), schema, &table, 0, false)
            .await
            .unwrap();
        assert_eq!(
            serde_json::to_value(empty_page).unwrap()["columns"][1]["name"],
            "amount"
        );
        assert!(
            target
                .schema_objects(credentials(), Some(schema))
                .await
                .unwrap()
                .iter()
                .any(|object| object.name == table && object.kind == "table")
        );
        assert_eq!(
            target
                .describe(credentials(), schema, &table)
                .await
                .unwrap()
                .len(),
            if composite_grid { 4 } else { 2 }
        );
        assert!(
            target
                .indexes(credentials(), schema, &table)
                .await
                .unwrap()
                .iter()
                .any(|index| index.primary_key)
        );
        assert!(
            target
                .sql_catalog(credentials())
                .await
                .unwrap()
                .fields
                .iter()
                .any(|field| field.table == table && field.name == "amount")
        );

        let mut editor = NetworkSession::open(target.clone(), credentials(), false, Arc::default())
            .await
            .unwrap()
            .unwrap();
        let insert = format!("INSERT INTO {table} (id, amount) VALUES (1, 9007199254740993.001)");
        for (terminal, expected) in [("ROLLBACK", 0), ("COMMIT", 1)] {
            for sql in ["START TRANSACTION", &insert, terminal] {
                let result = editor.execute(sql, Arc::default()).await.unwrap();
                assert!(
                    result.error.is_none(),
                    "{fixture} {sql}: {:?}",
                    result.error
                );
                assert_eq!(editor.in_transaction(), sql != terminal);
            }
            assert_eq!(run(&select).await.unwrap().results[0].rows.len(), expected);
        }
        if matches!(driver, Driver::Oceanbase | Driver::Yashandb) {
            let update = format!("UPDATE {table} SET amount = 0 WHERE id = 1");
            for sql in ["START TRANSACTION", update.as_str()] {
                let result = editor.execute(sql, Arc::default()).await.unwrap();
                assert!(
                    result.error.is_none(),
                    "{fixture} {sql}: {:?}",
                    result.error
                );
                assert!(editor.in_transaction());
            }
        }
        editor.close().await.unwrap();
        let preview = target
            .browse(credentials(), schema, &table, 0, false)
            .await
            .unwrap();
        let page = serde_json::to_value(preview).unwrap();
        assert_eq!(page["rows"][0][1]["value"], "9007199254740993.001");
        if composite_grid {
            use dbspoke_core::{GridCommit, GridWriteMode, commit_network_grid_at_revision};

            let commit = async |columns: &[String], changes, source: &Value| {
                commit_network_grid_at_revision(
                    &profile,
                    schema,
                    &table,
                    columns,
                    changes,
                    GridWriteMode::Atomic,
                    source["tableRevision"].as_str(),
                )
                .await
                .map(|result| match result {
                    GridCommit::Atomic { applied } => applied,
                    _ => panic!("expected atomic grid commit"),
                })
            };
            verify_agent_structure(&store, &profile.id, schema, &table, "amount").await;
            assert_eq!(page["editable"], true);
            assert_eq!(page["writeMode"], "atomic");
            assert_eq!(page["columns"][0]["primaryKey"], true);
            assert_eq!(page["columns"][2]["primaryKey"], true);
            let extend = format!("ALTER TABLE {table} ADD note VARCHAR(80)");
            let result = run(&extend).await.unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
            let stale = serde_json::from_value::<Change>(json!({
                "kind": "delete", "original": page["rows"][0]
            }))
            .unwrap();
            assert!(
                commit(
                    &[
                        "id".into(),
                        "amount".into(),
                        "shard".into(),
                        "payload".into()
                    ],
                    vec![stale],
                    &page
                )
                .await
                .is_err_and(|error| error.to_string().contains("表结构或写入方式已变更"))
            );
            let columns = ["id", "amount", "shard", "payload", "note"].map(String::from);
            if driver == Driver::Oceanbase {
                assert!(page["tableRevision"].is_string());
                let before = target
                    .browse(credentials(), schema, &table, 0, false)
                    .await
                    .unwrap();
                let before = serde_json::to_value(before).unwrap();
                let alter = format!("ALTER TABLE {table} MODIFY note VARCHAR(90)");
                assert!(run(&alter).await.unwrap().error.is_none());
                let delete = || {
                    serde_json::from_value(json!({
                        "kind": "delete", "original": before["rows"][0]
                    }))
                    .unwrap()
                };
                assert!(
                    commit(&columns, vec![delete()], &before)
                        .await
                        .is_err_and(|e| e.to_string().contains("表结构或写入方式已变更"))
                );
                assert!(
                    apply_network_changes(&profile, schema, &table, &columns, vec![delete()])
                        .await
                        .is_err_and(|e| e.to_string().contains("原表结构版本"))
                );
            }
            let preview = target
                .browse(credentials(), schema, &table, 0, false)
                .await
                .unwrap();
            let page = serde_json::to_value(preview).unwrap();
            let edit = || {
                serde_json::from_value::<Change>(json!({
                "kind": "update", "original": page["rows"][0], "values": [
                    {"column": 1, "value": {"type": "decimal", "value": "9007199254740993.002"}},
                    {"column": 3, "value": {"type": "blob", "value": "0x00ff01"}},
                    {"column": 4, "value": {"type": "text", "value": "Case"}}
                ]
            })).unwrap()
            };
            let insert = || {
                serde_json::from_value::<Change>(json!({
                    "kind": "insert", "values": [
                        {"column": 0, "value": {"type": "integer", "value": "1"}},
                        {"column": 1, "value": {"type": "decimal", "value": "1.250"}},
                        {"column": 2, "value": {"type": "integer", "value": "2"}}
                    ]
                }))
                .unwrap()
            };
            assert_eq!(commit(&columns, vec![edit()], &page).await.unwrap(), 1);
            assert!(
                commit(&columns, vec![insert(), edit()], &page)
                    .await
                    .is_err_and(|error| error.to_string().contains("本批变更已回滚"))
            );
            let preview = target
                .browse(credentials(), schema, &table, 0, false)
                .await
                .unwrap();
            let page = serde_json::to_value(preview).unwrap();
            assert_eq!(page["rows"].as_array().unwrap().len(), 1);
            assert_eq!(page["rows"][0][1]["value"], "9007199254740993.002");
            assert_eq!(page["rows"][0][3]["value"], "0x00ff01");
            let change_case =
                format!("UPDATE {table} SET note = 'case' WHERE id = 1 AND shard = 1");
            assert!(run(&change_case).await.unwrap().error.is_none());
            let delete = serde_json::from_value::<Change>(json!({
                "kind": "delete", "original": page["rows"][0]
            }))
            .unwrap();
            assert!(
                commit(&columns, vec![delete], &page)
                    .await
                    .is_err_and(|error| error.to_string().contains("本批变更已回滚"))
            );
            let preview = target
                .browse(credentials(), schema, &table, 0, false)
                .await
                .unwrap();
            let current = serde_json::to_value(preview).unwrap();
            let delete = serde_json::from_value::<Change>(json!({
                "kind": "delete", "original": current["rows"][0]
            }))
            .unwrap();
            assert_eq!(
                commit(&columns, vec![insert(), delete], &current)
                    .await
                    .unwrap(),
                2
            );
            let preview = target
                .browse(credentials(), schema, &table, 0, true)
                .await
                .unwrap();
            let page = serde_json::to_value(preview).unwrap();
            assert_eq!(page["editable"], false);
            assert_eq!(page["rows"].as_array().unwrap().len(), 1);
            assert_eq!(page["rows"][0][2]["value"], "2");
        }
        if driver == Driver::Tidb {
            assert_eq!(page["editable"], true);
            let edit = || {
                serde_json::from_value::<Change>(json!({
                "kind": "update", "original": page["rows"][0],
                "values": [{"column": 1, "value": {"type": "decimal", "value": "9007199254740993.002"}}]
            })).unwrap()
            };
            let columns = ["id".into(), "amount".into()];
            assert_eq!(
                apply_network_changes(&profile, schema, &table, &columns, vec![edit()])
                    .await
                    .unwrap(),
                1
            );
            assert!(
                apply_network_changes(&profile, schema, &table, &columns, vec![edit()])
                    .await
                    .is_err()
            );
            assert_eq!(
                run(&select).await.unwrap().results[0].rows[0][0].display(),
                "9007199254740993.002"
            );
            tokio::time::sleep(Duration::from_millis(1200)).await;
            let snapshot = target
                .browse(credentials(), schema, &table, 0, true)
                .await
                .unwrap();
            let snapshot = serde_json::to_value(snapshot).unwrap();
            assert_eq!(snapshot["editable"], false);
            assert_eq!(snapshot["rows"][0][1]["value"], "9007199254740993.002");
            let scope = ObjectGrant {
                schema: Some(schema.into()),
                name: table.clone(),
                fields: vec!["id".into(), "amount".into()],
                query: true,
            };
            assert!(
                store
                    .pair_agent(
                        "Unconfirmed TiDB query".into(),
                        profile.id.clone(),
                        vec![scope.clone()]
                    )
                    .await
                    .is_err()
            );
            assert!(
                store
                    .pair_agent_with_binding(
                        "Writable TiDB account".into(),
                        profile.id.clone(),
                        vec![scope.clone()],
                        true,
                    )
                    .await
                    .is_err_and(|error| error.to_string().contains("仅授予 SELECT"))
            );
            let reader_password = uuid::Uuid::new_v4().simple().to_string();
            let account = format!("'{reader}'@'%'");
            let relation = format!("`{schema}`.`{table}`");
            for sql in [
                format!("CREATE USER {account} IDENTIFIED BY '{reader_password}'"),
                format!("GRANT SELECT ON {relation} TO {account}"),
            ] {
                assert!(run(&sql).await.unwrap().error.is_none());
            }
            let reader = store
                .save_network(
                    None,
                    NetworkInput {
                        name: "TiDB read-only account".into(),
                        read_only: true,
                        target: dbspoke_core::NetworkTarget {
                            user: reader.clone(),
                            ..target.clone()
                        },
                        password: Some(reader_password),
                        ssh_secret: None,
                    },
                )
                .await
                .unwrap();
            reader_profile = Some(reader.id.clone());
            let pairing = store
                .pair_agent_with_binding(
                    "TiDB structured query".into(),
                    reader.id.clone(),
                    vec![scope],
                    true,
                )
                .await
                .unwrap();
            let grant_id = pairing.grant.id.clone();
            let agent = Session::new(store.clone(), grant_id.clone(), pairing.token.into());
            let request = RecordsRequest {
                connection: reader.id,
                schema: Some(schema.into()),
                object: table.clone(),
                fields: vec!["amount".into()],
                equals: vec![dbspoke_core::agent::Equality {
                    field: "id".into(),
                    value: dbspoke_core::agent::FilterValue::Integer("1".into()),
                }],
                sort: vec![dbspoke_core::agent::Sort {
                    field: "id".into(),
                    descending: false,
                }],
                limit: Some(1),
                cursor: None,
            };
            let records = agent.read(&request, 0).await.unwrap();
            assert_eq!(records.rows[0][0].display(), "9007199254740993.002");
            let mut denied_request = request.clone();
            denied_request.fields = vec!["private_col".into()];
            assert!(agent.read(&denied_request, 0).await.is_err());
            let grant_write = format!("GRANT UPDATE ON {relation} TO {account}");
            assert!(run(&grant_write).await.unwrap().error.is_none());
            assert!(agent.read(&request, 0).await.is_err());
            let revoke_write = format!("REVOKE UPDATE ON {relation} FROM {account}");
            assert!(run(&revoke_write).await.unwrap().error.is_none());
            assert_eq!(agent.read(&request, 0).await.unwrap().rows.len(), 1);
            let read = target
                .execute(credentials(), &select, true, Arc::default())
                .await
                .unwrap();
            assert!(read.error.is_none(), "{:?}", read.error);
            assert_eq!(read.results[0].rows[0][0].display(), "9007199254740993.002");
            assert!(
                run(&format!("TRUNCATE TABLE {relation}"))
                    .await
                    .unwrap()
                    .error
                    .is_none()
            );
            assert!(
                run(&format!(
                    "INSERT INTO {relation} VALUES (1, 9007199254740993.002)"
                ))
                .await
                .unwrap()
                .error
                .is_none()
            );
            assert_eq!(agent.read(&request, 0).await.unwrap().rows.len(), 1);
            store.revoke_agent(&grant_id).unwrap();
            assert!(agent.read(&request, 0).await.is_err());

            let current = target
                .browse(credentials(), schema, &table, 0, false)
                .await
                .unwrap();
            let current = serde_json::to_value(current).unwrap();
            let original = &current["rows"][0];
            let insert = || {
                serde_json::from_value::<Change>(json!({
                    "kind": "insert", "values": [
                        {"column": 0, "value": {"type": "integer", "value": "2"}},
                        {"column": 1, "value": {"type": "decimal", "value": "2.500"}}
                    ]
                }))
                .unwrap()
            };
            let delete = |original: &Value| {
                serde_json::from_value::<Change>(json!({
                    "kind": "delete", "original": original
                }))
                .unwrap()
            };
            assert!(
                apply_network_changes(
                    &profile,
                    schema,
                    &table,
                    &columns,
                    vec![insert(), delete(&page["rows"][0])],
                )
                .await
                .is_err_and(|error| error.to_string().contains("本批变更已回滚"))
            );
            let unchanged = run(&format!("SELECT id, amount FROM {table}"))
                .await
                .unwrap();
            assert!(unchanged.error.is_none());
            assert_eq!(unchanged.results[0].rows.len(), 1);
            assert_eq!(unchanged.results[0].rows[0][0].display(), "1");
            assert_eq!(
                apply_network_changes(
                    &profile,
                    schema,
                    &table,
                    &columns,
                    vec![insert(), delete(original)],
                )
                .await
                .unwrap(),
                2
            );
            let committed = run(&format!("SELECT id, amount FROM {table}"))
                .await
                .unwrap();
            assert!(committed.error.is_none());
            assert_eq!(committed.results[0].rows.len(), 1);
            assert_eq!(committed.results[0].rows[0][0].display(), "2");
            assert_eq!(committed.results[0].rows[0][1].display(), "2.500");
        }
        let forbidden = format!("INSERT INTO {table} (id, amount) VALUES (2, 0)");
        let denied = target
            .execute(credentials(), &forbidden, true, Arc::default())
            .await;
        assert!(denied.is_err() || denied.unwrap().error.is_some());
        assert_eq!(run(&select).await.unwrap().results[0].rows.len(), 1);
    };
    let result = std::panic::AssertUnwindSafe(outcome).catch_unwind().await;
    if driver == Driver::Tidb {
        let drop_reader = format!("DROP USER IF EXISTS '{reader}'@'%'");
        let _ = run(&drop_reader).await;
        if let Some(profile) = reader_profile {
            store.delete(&profile).unwrap();
        }
    }
    let cleanup = run(&cleanup).await;
    store.delete(&saved.id).unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    assert!(cleanup.unwrap().error.is_none());
}

#[tokio::test]
#[ignore = "requires the Trino HTTP fixture"]
async fn http_sql_trino() {
    http_sql_workbench(
        dbspoke_core::Driver::Trino,
        "http://fixture@127.0.0.1:38181/memory",
        "(id BIGINT)",
        "SELECT x FROM UNNEST(sequence(1, 4000)) AS t(x)",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires the Presto HTTP fixture"]
async fn http_sql_presto() {
    http_sql_workbench(
        dbspoke_core::Driver::Presto,
        "http://fixture@127.0.0.1:38182/memory",
        "(id BIGINT)",
        "SELECT x FROM UNNEST(sequence(1, 4000)) AS t(x)",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires the ClickHouse HTTP fixture"]
async fn http_sql_clickhouse() {
    http_sql_workbench(
        dbspoke_core::Driver::Clickhouse,
        "http://default@127.0.0.1:38183/default",
        "(id UInt64, INDEX idx_id id TYPE minmax GRANULARITY 1) ENGINE = MergeTree ORDER BY id",
        "SELECT number AS id FROM numbers(4000)",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires ClickHouse with EmbeddedRocksDB and the default HTTP fixture"]
async fn http_sql_clickhouse_grid() {
    use dbspoke_core::{GridWriteMode, commit_network_grid_at_revision};
    use futures_util::FutureExt;

    let target = parse_network_dsn(
        "http://default@127.0.0.1:38183/default",
        Some(Driver::Clickhouse),
    )
    .unwrap()
    .target;
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "ClickHouse grid".into(),
                target: target.clone(),
                password: None,
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let table = format!("dbspoke_{}", uuid::Uuid::new_v4().simple());
    let credentials = || NetworkCredentials::from_password("");
    let run = async |sql: String| {
        let result = target
            .execute(credentials(), &sql, false, Arc::default())
            .await
            .unwrap();
        assert!(result.error.is_none(), "{sql} {:?}", result.error);
    };
    let browse = async |read_only| {
        let page = target
            .browse(credentials(), "default", &table, 0, read_only)
            .await
            .unwrap();
        serde_json::to_value(page).unwrap()
    };
    let create = format!(
        "CREATE TABLE {table}(id UInt64, note Nullable(String), amount Decimal(24,3)) ENGINE=EmbeddedRocksDB PRIMARY KEY id"
    );
    let verify = async {
        run(create.clone()).await;
        run(format!(
            "INSERT INTO {table} VALUES (2,'second',1.5),(1,NULL,123456789012345678901.125)"
        ))
        .await;
        let indexes = target
            .indexes(credentials(), "default", &table)
            .await
            .unwrap();
        assert!(indexes.iter().any(|item| item.primary_key && item.unique));
        let page = browse(false).await;
        assert_eq!(page["writeMode"], "perRow", "{page}");
        assert_eq!(
            page["gridAccess"],
            json!({"fixedKey":["id"],"insert":true,"update":true,"delete":true})
        );
        assert_eq!(page["columns"][0]["primaryKey"], true);
        assert_eq!(page["rows"][0][2]["value"], "123456789012345678901.125");
        assert_eq!(browse(true).await["editable"], false);
        let commit = async |changes: Value| {
            commit_network_grid_at_revision(
                &profile,
                "default",
                &table,
                &["id".into(), "note".into(), "amount".into()],
                serde_json::from_value(changes).unwrap(),
                GridWriteMode::PerRow,
                page["tableRevision"].as_str(),
            )
            .await
            .map(|result| serde_json::to_value(result).unwrap())
        };
        let note = "试'验\\行\n二";
        let insert = json!({"kind":"insert","values":[
            {"column":0,"value":{"type":"integer","value":"18446744073709551615"}},
            {"column":1,"value":{"type":"null"}},
            {"column":2,"value":{"type":"decimal","value":"-9.125"}}
        ]});
        let result = commit(json!([
            {"kind":"update","original":page["rows"][0],"values":[{"column":1,"value":{"type":"text","value":note}}]},
            {"kind":"delete","original":page["rows"][1]},insert,insert,
            {"kind":"delete","original":page["rows"][0]},
            {"kind":"update","original":page["rows"][0],"values":[{"column":0,"value":{"type":"integer","value":"3"}}]},
            {"kind":"insert","values":[{"column":0,"value":{"type":"integer","value":"3"}},{"column":2,"value":{"type":"decimal","value":"1.2345"}}]},
            {"kind":"insert","values":[{"column":0,"value":{"type":"integer","value":"18446744073709551616"}}]}
        ])).await.unwrap();
        let statuses: Vec<_> = result["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| &row["status"])
            .collect();
        assert_eq!(
            statuses,
            [
                "applied", "applied", "applied", "failed", "failed", "failed", "failed", "failed"
            ],
            "{result}"
        );
        let after = browse(false).await;
        assert_eq!(after["rows"].as_array().unwrap().len(), 2);
        assert_eq!(after["rows"][0][1]["value"], note);
        assert_eq!(after["rows"][1][0]["value"], "18446744073709551615");
        assert_eq!(after["rows"][1][1]["type"], "null");
        assert_eq!(after["rows"][1][2]["value"], "-9.125");
        let update = json!([{"kind":"update", "original":after["rows"][1],
            "values":[{"column":1,"value":{"type":"text","value":"updated"}}]}]);
        let (first, concurrent) =
            tokio::join!(biased; commit(update.clone()), commit(update.clone()));
        assert_eq!(first.unwrap()["rows"][0]["status"], "applied");
        assert!(concurrent.unwrap_err().to_string().contains("本次未写入"));
        assert_eq!(commit(update).await.unwrap()["rows"][0]["status"], "failed");
        assert_eq!(browse(false).await["rows"][1][1]["value"], "updated");
        run(format!("DROP TABLE {table} SYNC")).await;
        run(create).await;
        assert!(commit(json!([insert])).await.is_err());
        assert_eq!(browse(false).await["rows"], json!([]));
        run(format!("DROP TABLE {table} SYNC")).await;
        run(format!(
            "CREATE TABLE {table}(id UInt64, note String) ENGINE=EmbeddedRocksDB PRIMARY KEY (id+1)"
        ))
        .await;
        assert_eq!(browse(false).await["editable"], false);
    };
    let result = std::panic::AssertUnwindSafe(Box::pin(verify))
        .catch_unwind()
        .await;
    run(format!("DROP TABLE IF EXISTS {table} SYNC")).await;
    store.delete(&profile.id).unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
#[ignore = "requires the InfluxDB 1.12 HTTP fixture"]
async fn influxdb_v1_catalog_write_and_agent_structure() {
    influxdb_catalog_write_and_agent_structure(
        "influxdb://127.0.0.1:38086/dbspoke?version=1&sslmode=disable",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires the InfluxDB 2.7 HTTP fixture"]
async fn influxdb_v2_catalog_write_and_agent_structure() {
    let token = Zeroizing::new(
        std::env::var("DBSPOKE_TEST_INFLUX_V2_TOKEN")
            .expect("set DBSPOKE_TEST_INFLUX_V2_TOKEN for the local fixture"),
    );
    let mut uri =
        reqwest::Url::parse("http://127.0.0.1:38087/dbspoke?version=2&org=dbspoke").unwrap();
    let target = parse_network_dsn(uri.as_str(), Some(Driver::Influxdb))
        .unwrap()
        .target;
    for rejected in [String::new(), uuid::Uuid::new_v4().to_string()] {
        let credentials = NetworkCredentials::from_password(&rejected);
        assert!(target.test(&credentials).await.is_err());
    }
    uri.query_pairs_mut().append_pair("token", token.as_str());
    influxdb_catalog_write_and_agent_structure(uri.as_str()).await;
}

#[tokio::test]
#[ignore = "requires the InfluxDB 3 Core HTTP fixture"]
async fn influxdb_v3_catalog_write_and_agent_structure() {
    influxdb_catalog_write_and_agent_structure(
        "influxdb://127.0.0.1:38088/dbspoke?version=3&sslmode=disable",
    )
    .await;
}

#[tokio::test]
#[ignore = "requires the independent InfluxDB 3 Core HTTP fixture"]
async fn influxdb_v3_measurement_delete_reports_lost_response() {
    check_influxdb_v3_measurement_delete_without_response(false).await;
}

#[tokio::test]
#[ignore = "requires the independent InfluxDB 3 Core HTTP fixture"]
async fn influxdb_v3_measurement_delete_reports_unconfirmed_cancel() {
    check_influxdb_v3_measurement_delete_without_response(true).await;
}

async fn check_influxdb_v3_measurement_delete_without_response(cancel: bool) {
    use tokio::{io::AsyncBufReadExt, io::BufReader, net::TcpListener};

    let fixture = "http://127.0.0.1:38088";
    // 该测试直接构建 reqwest 客户端，需自行注册与应用一致的 ring 提供程序。
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let measurement = format!("dbspoke_ack_loss_{}", uuid::Uuid::new_v4().simple());
    let adjacent = format!("{measurement}_keep");
    http.post(format!("{fixture}/api/v3/write_lp?db=dbspoke"))
        .body(format!("{measurement} value=1i\n{adjacent} value=2i"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target = parse_network_dsn(
        &format!("http://{}/dbspoke?version=3", proxy.local_addr().unwrap()),
        Some(Driver::Influxdb),
    )
    .unwrap()
    .target;
    let delete = format!(
        ":delete-measurement\n{}",
        json!({"measurement": measurement})
    );
    let path = format!("/api/v3/configure/table?db=dbspoke&table={measurement}");
    let stop = Arc::new(AtomicBool::new(true));
    let before_send = target
        .execute(
            NetworkCredentials::from_password(""),
            &delete,
            false,
            Arc::clone(&stop),
        )
        .await
        .unwrap();
    assert!(before_send.cancelled && !before_send.outcome_unknown);
    assert!(before_send.error.is_none());
    assert!(
        tokio::time::timeout(Duration::from_millis(100), proxy.accept())
            .await
            .is_err()
    );
    stop.store(false, Ordering::Relaxed);
    let relay = async {
        let (socket, _) = proxy.accept().await.unwrap();
        let mut client = BufReader::new(socket);
        let mut line = String::new();
        client.read_line(&mut line).await.unwrap();
        assert_eq!(line.trim_end(), format!("DELETE {path} HTTP/1.1"));
        loop {
            line.clear();
            assert_ne!(client.read_line(&mut line).await.unwrap(), 0);
            if line == "\r\n" {
                break;
            }
        }
        http.delete(format!("{fixture}{path}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        if cancel {
            stop.store(true, Ordering::Relaxed);
            // Wait for the client to stop waiting, without sending the HTTP response.
            line.clear();
            assert_eq!(client.read_line(&mut line).await.unwrap(), 0);
        }
        drop(client);
        assert!(
            tokio::time::timeout(Duration::from_millis(250), proxy.accept())
                .await
                .is_err()
        );
    };
    let (outcome, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            target.execute(
                NetworkCredentials::from_password(""),
                &delete,
                false,
                Arc::clone(&stop)
            ),
            relay
        )
    })
    .await
    .unwrap();
    let outcome = outcome.unwrap();
    assert!(outcome.outcome_unknown && !outcome.cancelled);
    if cancel {
        assert_eq!(
            outcome.error.as_deref(),
            Some(dbspoke_core::Error::CancelUnconfirmed.to_string().as_str())
        );
    } else {
        assert!(outcome.error.is_some());
    }

    let objects: Value = http
        .post(format!("{fixture}/api/v3/query_sql"))
        .json(&json!({"db":"dbspoke", "q":"SELECT table_name FROM information_schema.tables WHERE table_schema = 'iox'", "format":"json"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let objects = objects.as_array().unwrap();
    assert!(!objects.iter().any(|row| row["table_name"] == measurement));
    assert!(objects.iter().any(|row| row["table_name"] == adjacent));
}

#[tokio::test]
#[ignore = "requires the authenticated InfluxDB 1.12 HTTP fixture"]
async fn influxdb_v1_basic_auth() {
    let password = Zeroizing::new(
        std::env::var("DBSPOKE_TEST_INFLUX_V1_PASSWORD")
            .expect("set DBSPOKE_TEST_INFLUX_V1_PASSWORD for the local fixture"),
    );
    let dsn = std::env::var("DBSPOKE_TEST_INFLUX_V1_AUTH_DSN").unwrap_or_else(|_| {
        "influxdb://dbspoke@127.0.0.1:38096/dbspoke?version=1&sslmode=disable".into()
    });
    let mut uri = reqwest::Url::parse(&dsn).unwrap();
    influxdb_rejects_invalid_credentials(uri.as_str()).await;
    uri.set_password(Some(&password)).unwrap();
    influxdb_catalog_write_and_agent_structure(uri.as_str()).await;
}

#[tokio::test]
#[ignore = "requires the authenticated InfluxDB 3 Core HTTP fixture"]
async fn influxdb_v3_bearer_auth() {
    let token = Zeroizing::new(
        std::env::var("DBSPOKE_TEST_INFLUX_V3_TOKEN")
            .expect("set DBSPOKE_TEST_INFLUX_V3_TOKEN for the local fixture"),
    );
    let mut uri = reqwest::Url::parse("http://127.0.0.1:38098/dbspoke?version=3").unwrap();
    influxdb_rejects_invalid_credentials(uri.as_str()).await;
    uri.query_pairs_mut().append_pair("token", &token);
    influxdb_catalog_write_and_agent_structure(uri.as_str()).await;
}

#[tokio::test]
#[ignore = "requires InfluxDB 1.x, 2.x and 3 Core HTTPS fixtures and their private CA"]
async fn influxdb_tls_ca_and_server_identity() {
    let ca = std::env::var("DBSPOKE_TEST_TLS_CA").expect("set DBSPOKE_TEST_TLS_CA");
    let token = Zeroizing::new(
        std::env::var("DBSPOKE_TEST_INFLUX_V2_TOKEN").expect("set DBSPOKE_TEST_INFLUX_V2_TOKEN"),
    );
    for (version, port) in [(1, 38186), (2, 38187), (3, 38188)] {
        let mut uri = reqwest::Url::parse(&format!("https://127.0.0.1:{port}/dbspoke")).unwrap();
        uri.query_pairs_mut()
            .append_pair("version", &version.to_string());
        if version == 2 {
            uri.query_pairs_mut().append_pair("org", "dbspoke");
        }
        let credentials = NetworkCredentials::from_password(if version == 2 { &token } else { "" });
        let untrusted = parse_network_dsn(uri.as_str(), Some(Driver::Influxdb))
            .unwrap()
            .target;
        assert!(
            untrusted.test(&credentials).await.is_err(),
            "InfluxDB {version} accepted an unknown CA"
        );

        uri.query_pairs_mut().append_pair("sslrootcert", &ca);
        let trusted = parse_network_dsn(uri.as_str(), Some(Driver::Influxdb))
            .unwrap()
            .target;
        trusted.test(&credentials).await.unwrap();
        let mut wrong_host = trusted;
        wrong_host.host = "localhost".into();
        assert!(
            wrong_host.test(&credentials).await.is_err(),
            "InfluxDB {version} accepted a mismatched host"
        );

        if version == 2 {
            uri.query_pairs_mut().append_pair("token", &token);
        }
        influxdb_catalog_write_and_agent_structure(uri.as_str()).await;
    }
}

async fn influxdb_rejects_invalid_credentials(uri: &str) {
    let target = parse_network_dsn(uri, Some(Driver::Influxdb))
        .unwrap()
        .target;
    for rejected in [String::new(), uuid::Uuid::new_v4().to_string()] {
        let credentials = NetworkCredentials::from_password(&rejected);
        let error = target.test(&credentials).await.unwrap_err();
        assert!(error.to_string().contains("401"), "{error}");
    }
}

async fn influxdb_catalog_write_and_agent_structure(uri: &str) {
    let imported = parse_network_dsn(uri, Some(Driver::Influxdb)).unwrap();
    let measurement = format!("agent_auth_probe_{}", uuid::Uuid::new_v4().simple());
    let other = format!("{measurement}_ungranted");
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::open(fixture.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "InfluxDB agent fixture".into(),
                target: imported.target,
                read_only: false,
                password: imported.password,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let target = profile.network.as_ref().unwrap();
    let lines =
        format!(":write\n{measurement},visible=alpha value=1i\n{other},visible=beta value=2i");
    let created = target
        .execute(
            profile.network_credentials().unwrap(),
            &lines,
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .await
        .unwrap();
    assert!(created.error.is_none(), "{:?}", created.error);
    let preview = target
        .browse(
            profile.network_credentials().unwrap(),
            "dbspoke",
            &measurement,
            0,
            false,
        )
        .await
        .unwrap();
    let preview = serde_json::to_value(preview).unwrap();
    let rows = preview["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let tag = preview["columns"]
        .as_array()
        .unwrap()
        .iter()
        .position(|column| column["name"] == "visible")
        .unwrap();
    assert_eq!(
        rows[0][tag],
        json!(dbspoke_core::Cell::Text("alpha".into()))
    );
    let version = target.influx.as_ref().unwrap().version;
    let invalid_point = if version == dbspoke_core::InfluxVersion::V2 {
        format!("{measurement},visible=rejected value=\"wrong type\"")
    } else {
        "malformed-point".into()
    };
    let mixed = target
        .execute(
            profile.network_credentials().unwrap(),
            &format!(":write\n{measurement},visible=accepted value=2i\n{invalid_point}"),
            false,
            Arc::default(),
        )
        .await
        .unwrap();
    let allows_partial = version != dbspoke_core::InfluxVersion::V3;
    assert!(mixed.error.is_some());
    assert_eq!(mixed.outcome_unknown, allows_partial, "{:?}", mixed.error);
    let preview = target
        .browse(
            profile.network_credentials().unwrap(),
            "dbspoke",
            &measurement,
            0,
            false,
        )
        .await
        .unwrap();
    let preview = serde_json::to_value(preview).unwrap();
    let rows = preview["rows"].as_array().unwrap();
    assert_eq!(rows.len(), if allows_partial { 2 } else { 1 });
    assert_eq!(
        rows.iter()
            .any(|row| row[tag] == json!(dbspoke_core::Cell::Text("accepted".into()))),
        allows_partial
    );
    influxdb_time_ranges(&profile, &format!("{measurement}-range")).await;
    influxdb_update_point(&profile, &format!("{measurement}-update")).await;
    assert!(
        target
            .execute(
                profile.network_credentials().unwrap(),
                &lines,
                true,
                Arc::default()
            )
            .await
            .map_or(true, |output| output.error.is_some())
    );
    assert_eq!(
        target
            .schemas(profile.network_credentials().unwrap())
            .await
            .unwrap(),
        ["dbspoke"]
    );
    assert!(
        target
            .schema_objects(profile.network_credentials().unwrap(), Some("dbspoke"))
            .await
            .unwrap()
            .iter()
            .any(|object| object.name == measurement)
    );
    let fields = target
        .describe(
            profile.network_credentials().unwrap(),
            "dbspoke",
            &measurement,
        )
        .await
        .unwrap();
    assert!(fields.iter().any(|field| field.name == "visible"));

    let object = ObjectGrant {
        schema: Some("dbspoke".into()),
        name: measurement.clone(),
        fields: vec!["visible".into()],
        query: false,
    };
    assert!(
        store
            .pair_agent(
                "Unconfirmed InfluxDB structure".into(),
                profile.id.clone(),
                vec![object.clone()]
            )
            .await
            .is_err()
    );
    for invalid in [
        ObjectGrant {
            schema: Some("ungranted".into()),
            ..object.clone()
        },
        ObjectGrant {
            fields: vec!["absent".into()],
            ..object.clone()
        },
    ] {
        assert!(
            store
                .pair_agent_with_binding(
                    "Rejected InfluxDB scope".into(),
                    profile.id.clone(),
                    vec![invalid],
                    true
                )
                .await
                .is_err()
        );
    }
    if version != dbspoke_core::InfluxVersion::V3 {
        assert!(
            store
                .pair_agent_with_binding(
                    "Rejected InfluxDB query scope".into(),
                    profile.id.clone(),
                    vec![ObjectGrant {
                        query: true,
                        ..object.clone()
                    }],
                    true,
                )
                .await
                .is_err()
        );
    }
    let pairing = store
        .pair_agent_with_binding(
            "Confirmed InfluxDB structure".into(),
            profile.id.clone(),
            vec![object],
            true,
        )
        .await
        .unwrap();
    let agent = Session::new(
        store.clone(),
        pairing.grant.id.clone(),
        pairing.token.into(),
    );
    let visible = agent.objects(&profile.id).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].name, measurement);
    assert_eq!(
        agent
            .describe(&profile.id, Some("dbspoke"), &measurement)
            .await
            .unwrap()
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        ["visible"]
    );
    assert!(
        agent
            .describe(&profile.id, Some("dbspoke"), &other)
            .await
            .is_err()
    );
    assert!(
        agent
            .describe(&profile.id, Some("ungranted"), &measurement)
            .await
            .is_err()
    );
    assert!(
        agent
            .read(
                &RecordsRequest {
                    connection: profile.id.clone(),
                    schema: Some("dbspoke".into()),
                    object: measurement,
                    fields: vec!["visible".into()],
                    equals: Vec::new(),
                    sort: Vec::new(),
                    limit: Some(1),
                    cursor: None,
                },
                0
            )
            .await
            .is_err()
    );
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert!(agent.objects(&profile.id).await.is_err());
    store.delete(&profile.id).unwrap();
}

async fn influxdb_update_point(profile: &dbspoke_core::Profile, measurement: &str) {
    let target = profile.network.as_ref().unwrap();
    let timestamp = chrono::Utc::now().timestamp_nanos_opt().unwrap();
    let write = async |lines: &str, read_only| {
        target
            .execute(
                profile.network_credentials().unwrap(),
                lines,
                read_only,
                Arc::default(),
            )
            .await
            .unwrap()
    };
    let initial = format!(
        ":write\n{measurement},visible=alpha value=1i,retained=7i {timestamp}\n{measurement},visible=beta value=2i {timestamp}"
    );
    let initial = write(&initial, false).await;
    assert!(initial.error.is_none(), "{:?}", initial.error);
    let update = format!(":write\n{measurement},visible=alpha value=9i {timestamp}");
    let rejected = write(&update, true).await;
    assert!(rejected.error.is_some() && !rejected.outcome_unknown);
    let updated = write(&update, false).await;
    assert!(updated.error.is_none(), "{:?}", updated.error);

    let page = target
        .browse(
            profile.network_credentials().unwrap(),
            "dbspoke",
            measurement,
            0,
            true,
        )
        .await
        .unwrap();
    let page = serde_json::to_value(page).unwrap();
    let column = |name| {
        page["columns"]
            .as_array()
            .unwrap()
            .iter()
            .position(|column| column["name"] == name)
            .unwrap()
    };
    let rows = page["rows"].as_array().unwrap();
    let tag = column("visible");
    let mut values = Vec::new();
    if target.influx.as_ref().unwrap().version == dbspoke_core::InfluxVersion::V2 {
        let field = column("_field");
        let value = column("_value");
        for row in rows {
            values.push((
                row[tag]["value"].as_str().unwrap(),
                row[field]["value"].as_str().unwrap(),
                row[value]["value"].as_str().unwrap(),
            ));
        }
    } else {
        for row in rows {
            for field in ["retained", "value"] {
                if let Some(value) = row[column(field)]["value"].as_str() {
                    values.push((row[tag]["value"].as_str().unwrap(), field, value));
                }
            }
        }
        assert_eq!(rows.len(), 2);
    }
    values.sort_unstable();
    assert_eq!(
        values,
        [
            ("alpha", "retained", "7"),
            ("alpha", "value", "9"),
            ("beta", "value", "2")
        ]
    );
}

async fn influxdb_time_ranges(profile: &dbspoke_core::Profile, measurement: &str) {
    use chrono::{DateTime, FixedOffset, Utc};
    use dbspoke_core::{InfluxTimeRange, InfluxVersion};
    use std::time::{SystemTime, UNIX_EPOCH};

    let target = profile.network.as_ref().unwrap();
    let version = target.influx.as_ref().unwrap().version;
    let adjacent = format!("{measurement}-other");
    let base = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
        - 60;
    let points = [
        (measurement, "before", 0),
        (measurement, "start", 1),
        (measurement, "stop", 2),
        (measurement, "after", 3),
        (&adjacent, "other", 1),
    ];
    let mut lines = String::from(":write");
    for (name, tag, offset) in points {
        lines.push_str(&format!(
            "\n{name},visible={tag} value=1i {}",
            (base + offset) * 1_000_000_000
        ));
    }
    let credentials = || profile.network_credentials().unwrap();
    let output = target
        .execute(credentials(), &lines, false, Arc::default())
        .await
        .unwrap();
    assert!(output.error.is_none(), "{:?}", output.error);

    let start = DateTime::<Utc>::from_timestamp(base + 1, 0)
        .unwrap()
        .with_timezone(&FixedOffset::east_opt(8 * 3600).unwrap())
        .to_rfc3339();
    let stop = DateTime::<Utc>::from_timestamp(base + 2, 0)
        .unwrap()
        .to_rfc3339();
    let browse = async |name: &str, offset, range: Option<&InfluxTimeRange>| {
        target
            .browse_with_time_range(credentials(), "dbspoke", name, offset, true, range)
            .await
    };
    let range = InfluxTimeRange {
        start: start.clone(),
        stop: stop.clone(),
    };
    let page = serde_json::to_value(browse(measurement, 0, Some(&range)).await.unwrap()).unwrap();
    let tag = page["columns"]
        .as_array()
        .unwrap()
        .iter()
        .position(|column| column["name"] == "visible")
        .unwrap();
    assert_eq!(page["rows"].as_array().unwrap().len(), 1);
    assert_eq!(
        page["rows"][0][tag],
        json!(dbspoke_core::Cell::Text("start".into()))
    );
    assert_eq!(page["editable"], false);
    let next = serde_json::to_value(browse(measurement, 1, Some(&range)).await.unwrap()).unwrap();
    assert_eq!(next["rows"], json!([]));
    let defaults = serde_json::to_value(browse(measurement, 0, None).await.unwrap()).unwrap();
    assert_eq!(defaults["rows"].as_array().unwrap().len(), 4);
    for invalid in [
        InfluxTimeRange {
            start: stop.clone(),
            stop: start.clone(),
        },
        InfluxTimeRange {
            start: "2026-12-11T12:00:00".into(),
            stop: stop.clone(),
        },
    ] {
        assert!(browse(measurement, 0, Some(&invalid)).await.is_err());
    }
    if version == InfluxVersion::V2 {
        let history = format!("{measurement}-history");
        let oldest = base - 60 * 24 * 60 * 60;
        let mut lines = String::from(":write");
        for offset in 0..101 {
            lines.push_str(&format!(
                "\n{history},visible=old,_city=tag{offset:03} value={offset}i {}",
                oldest * 1_000_000_000
            ));
        }
        let written = target
            .execute(credentials(), &lines, false, Arc::default())
            .await
            .unwrap();
        assert!(written.error.is_none(), "{:?}", written.error);
        assert!(
            target
                .schema_objects(credentials(), Some("dbspoke"))
                .await
                .unwrap()
                .iter()
                .any(|object| object.name == history)
        );
        assert!(
            target
                .describe(credentials(), "dbspoke", &history)
                .await
                .unwrap()
                .iter()
                .any(|field| field.name == "visible")
        );
        let range = InfluxTimeRange {
            start: DateTime::<Utc>::from_timestamp(oldest, 0)
                .unwrap()
                .to_rfc3339(),
            stop: DateTime::<Utc>::from_timestamp(oldest + 101, 0)
                .unwrap()
                .to_rfc3339(),
        };
        let page = serde_json::to_value(browse(&history, 0, Some(&range)).await.unwrap()).unwrap();
        assert_eq!(page["rows"].as_array().unwrap().len(), 100);
        assert_eq!(page["hasMore"], true);
        let next =
            serde_json::to_value(browse(&history, 100, Some(&range)).await.unwrap()).unwrap();
        assert_eq!(next["rows"].as_array().unwrap().len(), 1);
        assert_eq!(next["hasMore"], false);
        let city = page["columns"]
            .as_array()
            .unwrap()
            .iter()
            .position(|column| column["name"] == "_city")
            .unwrap();
        assert_eq!(
            page["rows"][0][city],
            json!(dbspoke_core::Cell::Text("tag100".into()))
        );
        assert_eq!(
            page["rows"][99][city],
            json!(dbspoke_core::Cell::Text("tag001".into()))
        );
        assert_eq!(
            next["rows"][0][city],
            json!(dbspoke_core::Cell::Text("tag000".into()))
        );
        let defaults = serde_json::to_value(browse(&history, 0, None).await.unwrap()).unwrap();
        assert_eq!(defaults["rows"], json!([]));
    }
    let command = |start: &str, stop: &str| {
        format!(
            ":delete-range\n{}",
            json!({"measurement": measurement, "start": start, "stop": stop})
        )
    };
    let request = command(&start, &stop);
    for (sql, read_only) in [
        (&request, true),
        (&command(&stop, &start), false),
        (&command("2026-12-11T12:00:00", &stop), false),
    ] {
        let outcome = target
            .execute(credentials(), sql, read_only, Arc::default())
            .await
            .unwrap();
        assert!(outcome.error.is_some() && !outcome.outcome_unknown);
    }
    let tags = |name| async move {
        let page = target
            .browse(credentials(), "dbspoke", name, 0, false)
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        let column = page["columns"]
            .as_array()
            .unwrap()
            .iter()
            .position(|column| column["name"] == "visible")
            .unwrap();
        page["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row[column].clone())
            .collect::<Vec<_>>()
    };
    let before = tags(measurement).await;
    assert_eq!(before.len(), 4);
    let other = tags(&adjacent).await;
    assert_eq!(other, [json!(dbspoke_core::Cell::Text("other".into()))]);
    let outcome = target
        .execute(credentials(), &request, false, Arc::default())
        .await
        .unwrap();
    assert!(!outcome.outcome_unknown, "{:?}", outcome.error);
    if version == InfluxVersion::V3 {
        assert!(outcome.error.is_some());
        assert_eq!(tags(measurement).await, before);
    } else {
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(
            tags(measurement).await,
            [
                json!(dbspoke_core::Cell::Text("after".into())),
                json!(dbspoke_core::Cell::Text("before".into()))
            ]
        );
    }
    assert_eq!(tags(&adjacent).await, other);
}

#[tokio::test]
#[ignore = "requires a disposable etcd v3 fixture on 42379"]
async fn binary_workbench_etcd() {
    binary_workbench(SearchEngine::Etcd, "http://127.0.0.1:42379", "键空间").await;
}

#[tokio::test]
#[ignore = "requires a disposable ZooKeeper fixture on 42181"]
async fn binary_workbench_zookeeper() {
    binary_workbench(SearchEngine::Zookeeper, "zookeeper://127.0.0.1:42181", "/").await;
}

async fn binary_workbench(engine: SearchEngine, uri: &str, scope: &str) {
    let target = dbspoke_core::meilisearch::import_uri(uri, engine)
        .unwrap()
        .target;
    let writer = SearchClient::new(&target, String::new().into(), false).unwrap();
    let reader = SearchClient::new(&target, String::new().into(), true).unwrap();
    binary_workbench_clients(engine, scope, writer, reader).await;
}

async fn binary_workbench_clients(
    engine: SearchEngine,
    scope: &str,
    writer: SearchClient,
    reader: SearchClient,
) {
    let key = format!("/dbspoke_{}", uuid::Uuid::new_v4().simple());
    let mut draft = if engine == SearchEngine::Etcd {
        json!({"key":{"encoding":"utf8","value":key}})
    } else {
        json!({"path":key})
    };
    draft["value"] = json!({"encoding":"hex","value":"00ff81"});
    assert!(
        reader
            .edit_sync_document(scope, None, Some(draft.clone()))
            .await
            .is_err()
    );
    writer
        .edit_sync_document(scope, None, Some(draft.clone()))
        .await
        .unwrap();
    let original = reader.document(scope, &key).await.unwrap();
    assert_eq!(original["value"], draft["value"]);
    assert!(
        writer
            .edit_sync_document(scope, None, Some(draft.clone()))
            .await
            .is_err()
    );
    let mut next = draft.clone();
    next["value"] = json!({"encoding":"utf8","value":"更新"});
    writer
        .edit_sync_document(scope, Some(&original), Some(next.clone()))
        .await
        .unwrap();
    assert!(
        writer
            .edit_sync_document(scope, Some(&original), Some(draft.clone()))
            .await
            .is_err()
    );
    assert!(
        writer
            .edit_sync_document(scope, Some(&original), None)
            .await
            .is_err()
    );
    let current = reader.document(scope, &key).await.unwrap();
    assert_eq!(current["value"], next["value"]);
    writer
        .edit_sync_document(scope, Some(&current), None)
        .await
        .unwrap();
    writer
        .edit_sync_document(scope, None, Some(draft))
        .await
        .unwrap();
    assert!(
        writer
            .edit_sync_document(scope, Some(&original), None)
            .await
            .is_err()
    );
    let recreated = reader.document(scope, &key).await.unwrap();
    writer
        .edit_sync_document(scope, Some(&recreated), None)
        .await
        .unwrap();
    assert!(
        reader
            .document(scope, &key)
            .await
            .unwrap_err()
            .to_string()
            .contains("找不到")
    );
}

#[tokio::test]
#[ignore = "requires disposable XXL-JOB on 48080 with a baseline group and no workers"]
async fn xxljob_workbench_and_agent_structure() {
    use dbspoke_core::JobAction;
    let version = std::env::var("DBSPOKE_TEST_XXL_VERSION").unwrap_or_else(|_| "2".into());
    let password = std::env::var("DBSPOKE_TEST_XXL_PASSWORD").unwrap();
    let target = Target {
        engine: SearchEngine::Xxljob,
        endpoint: "http://127.0.0.1:48080/xxl-job-admin".into(),
        database: version.clone(),
        namespace: String::new(),
        user: "admin".into(),
        ca_file: None,
    };
    let writer = SearchClient::new(&target, password.clone().into(), false).unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::open(fixture.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "XXL-JOB fixture".into(),
                target,
                api_key: Some(password),
                read_only: true,
            },
        )
        .await
        .unwrap();
    let reader = SearchClient::from_profile(&profile, false).unwrap();
    let field = if version == "3.5" { "name" } else { "jobDesc" };
    let title = if version == "3.5" { "name" } else { "title" };
    let grant = ObjectGrant {
        name: "任务".into(),
        schema: None,
        fields: vec![field.into()],
        query: false,
    };
    assert!(
        store
            .pair_agent_with_binding(
                "Query".into(),
                profile.id.clone(),
                vec![ObjectGrant {
                    query: true,
                    ..grant.clone()
                }],
                true
            )
            .await
            .is_err()
    );
    let pairing = store
        .pair_agent_with_binding("Structure".into(), profile.id.clone(), vec![grant], true)
        .await
        .unwrap();
    let agent = Session::new(
        store.clone(),
        pairing.grant.id.clone(),
        pairing.token.into(),
    );
    let fields = agent.describe(&profile.id, None, "任务").await.unwrap();
    assert_eq!(fields.len(), 1);
    assert_eq!(fields[0].name, field);
    assert!(agent.describe(&profile.id, None, "执行日志").await.is_err());
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert!(agent.objects(&profile.id).await.is_err());

    let tag = format!("dbs{}", &uuid::Uuid::new_v4().simple().to_string()[..7]);
    let query = |text: &str| Search {
        text: text.into(),
        filter: None,
        fields: None,
        offset: 0,
        limit: 10,
    };
    let baseline = reader.search("执行器", query("")).await.unwrap();
    assert!(
        !baseline.hits.is_empty(),
        "请先初始化基础执行器组，XXL-JOB 拒绝删除最后一个组"
    );
    let group = json!({"appname":tag, (title):tag, "addressType":0, "addressList":""});
    writer
        .edit_sync_document("执行器", None, Some(group))
        .await
        .unwrap();
    let groups = reader.search("执行器", query(&tag)).await.unwrap();
    assert_eq!(groups.hits.len(), 1);
    let group_id = groups.hits[0]["id"].as_u64().unwrap();
    let group = reader
        .document("执行器", &group_id.to_string())
        .await
        .unwrap();
    assert_eq!(group["appname"], tag);
    let task = json!({"jobGroup":group_id,(field):tag,"author":"DBSpoke",
        "scheduleType":"FIX_RATE","scheduleConf":"3600","misfireStrategy":"DO_NOTHING",
        "executorRouteStrategy":"FIRST","executorHandler":"dbspokeFixture",
        "executorParam":"first","executorBlockStrategy":"SERIAL_EXECUTION",
        "executorTimeout":0,"executorFailRetryCount":0,"glueType":"BEAN"});
    writer
        .edit_sync_document("任务", None, Some(task))
        .await
        .unwrap();
    let jobs = reader.search("任务", query(&tag)).await.unwrap();
    assert_eq!(jobs.hits.len(), 1);
    let original = &jobs.hits[0];
    assert_eq!(original["jobGroup"], group_id);
    let id = original["id"].as_u64().unwrap().to_string();
    let mut edit = original.clone();
    edit["operation"] = json!("trigger");
    assert!(
        writer
            .edit_sync_document("任务", Some(original), Some(edit))
            .await
            .is_err()
    );
    let mut edit = original.clone();
    edit["executorParam"] = json!("second & 中文");
    writer
        .edit_sync_document("任务", Some(original), Some(edit))
        .await
        .unwrap();
    let changed = reader.document("任务", &id).await.unwrap();
    assert_eq!(changed["executorParam"], "second & 中文");
    assert!(
        writer
            .job_action("任务", original, JobAction::Trigger)
            .await
            .is_err()
    );
    assert!(
        reader
            .job_action("任务", &changed, JobAction::Start)
            .await
            .is_err()
    );
    writer
        .job_action("任务", &changed, JobAction::Start)
        .await
        .unwrap();
    let running = reader.document("任务", &id).await.unwrap();
    assert_eq!(running["triggerStatus"], 1);
    assert!(
        writer
            .edit_sync_document("任务", Some(&changed), None)
            .await
            .is_err()
    );
    writer
        .job_action("任务", &running, JobAction::Stop)
        .await
        .unwrap();
    let stopped = reader.document("任务", &id).await.unwrap();
    assert_eq!(stopped["triggerStatus"], 0);
    assert!(
        reader
            .search("执行日志", query(&id))
            .await
            .unwrap()
            .hits
            .is_empty()
    );
    writer
        .job_action("任务", &stopped, JobAction::Trigger)
        .await
        .unwrap();
    let mut logged = false;
    for _ in 0..20 {
        let logs = reader.search("执行日志", query(&id)).await.unwrap();
        if let Some(log) = logs.hits.first().filter(|log| log["triggerCode"] != 0) {
            assert_eq!(logs.hits.len(), 1);
            assert_eq!(log["jobId"], original["id"]);
            // The isolated group has no workers, so dispatch must fail after acceptance.
            assert_eq!(log["triggerCode"], 500);
            logged = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(logged, "未收到调度日志");
    writer
        .edit_sync_document("任务", Some(&stopped), None)
        .await
        .unwrap();
    assert!(
        reader
            .search("任务", query(&tag))
            .await
            .unwrap()
            .hits
            .is_empty()
    );
    writer
        .edit_sync_document("执行器", Some(&group), None)
        .await
        .unwrap();
    assert!(
        reader
            .search("执行器", query(&tag))
            .await
            .unwrap()
            .hits
            .is_empty()
    );
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires the standalone writable Nacos 2.5 HTTP fixture"]
async fn nacos_config_workbench() {
    let target = dbspoke_core::meilisearch::import_uri(
        "http://127.0.0.1:38848/nacos?version=2",
        SearchEngine::Nacos,
    )
    .unwrap()
    .target;
    let writer = SearchClient::new(&target, String::new().into(), false).unwrap();
    let reader = SearchClient::new(&target, String::new().into(), true).unwrap();
    let id = format!("dbspoke_{}", uuid::Uuid::new_v4().simple());
    let group = "DBSPOKE_FIXTURE";
    let key = format!("{group}/{id}");
    let draft = |content: &str| {
        Some(json!({
            "dataId": id, "group": group, "content": content, "type": "yaml",
            "appName": "workbench", "desc": "描述 & 备注"
        }))
    };
    let (left, right) = tokio::join!(
        writer.edit_sync_document("public", None, draft("value: 1")),
        writer.edit_sync_document("public", None, draft("value: 2")),
    );
    assert_ne!(left.is_ok(), right.is_ok(), "{left:?} {right:?}");
    let winner = if left.is_ok() { "value: 1" } else { "value: 2" };
    assert!(
        writer
            .edit_sync_document("public", None, draft("duplicate"))
            .await
            .is_err()
    );
    let page = reader
        .search(
            "public",
            Search {
                text: id.clone(),
                filter: Some(json!(group)),
                fields: None,
                offset: 0,
                limit: 10,
            },
        )
        .await
        .unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.hits[0]["content"], winner);
    let original = reader.document("public", &key).await.unwrap();
    assert_eq!(original["content"], winner);
    assert_eq!(original["md5"].as_str().unwrap().len(), 32);
    assert!(
        reader
            .edit_sync_document("public", Some(&original), None)
            .await
            .is_err()
    );
    let mut next = original.clone();
    next["content"] = json!("value: 3");
    writer
        .edit_sync_document("public", Some(&original), Some(next))
        .await
        .unwrap();
    assert!(
        writer
            .edit_sync_document("public", Some(&original), draft("stale"))
            .await
            .is_err()
    );
    assert!(
        writer
            .edit_sync_document("public", Some(&original), None)
            .await
            .is_err()
    );
    let current = reader.document("public", &key).await.unwrap();
    assert_eq!(current["content"], "value: 3");
    assert_eq!(current["type"], "yaml");
    assert_eq!(current["appName"], "workbench");
    assert_eq!(current["desc"], "描述 & 备注");
    assert_ne!(current["md5"], original["md5"]);
    writer
        .edit_sync_document("public", Some(&current), None)
        .await
        .unwrap();
    let missing = reader.document("public", &key).await.unwrap_err();
    assert!(missing.to_string().contains("配置不存在"));
}

#[tokio::test]
#[ignore = "requires the standalone writable Nacos 2.5 HTTP fixture"]
async fn nacos_workspace_writes_coordinate_across_processes() {
    const WORKSPACE: &str = "DBSPOKE_TEST_NACOS_WORKSPACE";
    let group = "DBSPOKE_FIXTURE";
    let draft = |id: &str, content: &str| {
        Some(json!({"dataId":id, "group":group, "content":content, "type":"text"}))
    };
    if let Some(path) = std::env::var_os(WORKSPACE) {
        let id = std::env::var("DBSPOKE_TEST_NACOS_DATA_ID").unwrap();
        let store = Store::open(path.into()).unwrap();
        let profile = store
            .get(&std::env::var("DBSPOKE_TEST_NACOS_PROFILE").unwrap())
            .unwrap();
        let other = SearchClient::from_profile(&profile, false).unwrap();
        let conflict = other
            .edit_sync_document("public", None, draft(&id, "second"))
            .await
            .unwrap_err();
        assert!(conflict.to_string().contains("本次未写入"), "{conflict}");
        let separate = format!("{id}_other");
        other
            .edit_sync_document("public", None, draft(&separate, "other"))
            .await
            .unwrap();
        let value = other
            .document("public", &format!("{group}/{separate}"))
            .await
            .unwrap();
        other
            .edit_sync_document("public", Some(&value), None)
            .await
            .unwrap();
        assert_eq!(value["content"], "other");
        return;
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    let connect = async |endpoint: &str| {
        let imported =
            dbspoke_core::meilisearch::import_uri(endpoint, SearchEngine::Nacos).unwrap();
        store
            .save_search(
                None,
                SearchInput {
                    name: endpoint.to_owned(),
                    target: imported.target,
                    api_key: None,
                    read_only: false,
                },
            )
            .await
            .unwrap()
    };
    let first = connect("http://127.0.0.1:38848/nacos?version=2").await;
    let second = connect("http://127.0.0.1:38848/nacos/?version=2").await;
    let writer = SearchClient::from_profile(&first, false).unwrap();
    let other = SearchClient::from_profile(&second, false).unwrap();
    let id = format!("dbspoke_{}", uuid::Uuid::new_v4().simple());
    let key = format!("{group}/{id}");
    // 首次轮询停在详情读取。子进程执行期间第一份变更持锁，尚未发布。
    let create = writer.edit_sync_document("public", None, draft(&id, "first"));
    tokio::pin!(create);
    assert!(futures_util::poll!(&mut create).is_pending());
    let child = tokio::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--ignored",
            "--exact",
            "nacos_workspace_writes_coordinate_across_processes",
        ])
        .env(WORKSPACE, &path)
        .env("DBSPOKE_TEST_NACOS_PROFILE", &second.id)
        .env("DBSPOKE_TEST_NACOS_DATA_ID", &id)
        .output()
        .await
        .unwrap();
    assert!(child.status.success(), "{child:?}");
    assert!(String::from_utf8_lossy(&child.stdout).contains("1 passed"));
    create.await.unwrap();
    let original = other.document("public", &key).await.unwrap();
    assert_eq!(original["content"], "first");
    let (update, delete) = tokio::join!(biased;
        writer.edit_sync_document("public", Some(&original), draft(&id, "updated")),
        other.edit_sync_document("public", Some(&original), None),
    );
    update.unwrap();
    assert!(delete.unwrap_err().to_string().contains("本次未写入"));
    let stale = other
        .edit_sync_document("public", Some(&original), None)
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("配置已变更"));
    let current = other.document("public", &key).await.unwrap();
    other
        .edit_sync_document("public", Some(&current), None)
        .await
        .unwrap();
    assert_eq!(current["content"], "updated");
}

#[tokio::test]
#[ignore = "requires the standalone Nacos 2.5 HTTP fixture"]
async fn nacos_agent_scopes_namespace_structure() {
    let imported = dbspoke_core::meilisearch::import_uri(
        "http://127.0.0.1:38848/nacos?version=2",
        SearchEngine::Nacos,
    )
    .unwrap();
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::open(fixture.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: "Nacos structure fixture".into(),
                target: imported.target,
                api_key: imported.api_key,
                read_only: true,
            },
        )
        .await
        .unwrap();
    let object = ObjectGrant {
        name: "public".into(),
        schema: None,
        fields: vec!["dataId".into()],
        query: false,
    };
    for grant in [
        ObjectGrant {
            name: uuid::Uuid::new_v4().to_string(),
            ..object.clone()
        },
        ObjectGrant {
            fields: vec!["unknownField".into()],
            ..object.clone()
        },
        ObjectGrant {
            query: true,
            ..object.clone()
        },
    ] {
        assert!(
            store
                .pair_agent_with_binding(
                    "Rejected Nacos scope".into(),
                    profile.id.clone(),
                    vec![grant],
                    true
                )
                .await
                .is_err()
        );
    }
    assert!(
        store
            .pair_agent(
                "Unconfirmed Nacos scope".into(),
                profile.id.clone(),
                vec![object.clone()]
            )
            .await
            .is_err()
    );
    let pairing = store
        .pair_agent_with_binding(
            "Nacos public namespace".into(),
            profile.id.clone(),
            vec![object],
            true,
        )
        .await
        .unwrap();
    let agent = Session::new(
        store.clone(),
        pairing.grant.id.clone(),
        pairing.token.into(),
    );
    let objects = agent.objects(&profile.id).await.unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].name, "public");
    assert_eq!(objects[0].kind, "namespace");
    let columns = agent.describe(&profile.id, None, "public").await.unwrap();
    assert_eq!(columns.len(), 1);
    assert_eq!(columns[0].name, "dataId");
    assert!(
        agent
            .describe(&profile.id, Some("public"), "public")
            .await
            .is_err()
    );
    store.revoke_agent(&pairing.grant.id).unwrap();
    assert!(agent.objects(&profile.id).await.is_err());
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires the TDengine 3.3 taosAdapter fixture"]
async fn tdengine_agent_scopes_table_structure() {
    use futures_util::FutureExt;

    let target = parse_network_dsn("http://root@127.0.0.1:36041/log", Some(Driver::Tdengine))
        .unwrap()
        .target;
    let password = Zeroizing::new(std::env::var("DBSPOKE_TEST_TDENGINE_PASSWORD").unwrap());
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::open(fixture.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "TDengine catalog fixture".into(),
                target: target.clone(),
                password: Some(password.to_string()),
                read_only: false,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let schema = format!("dbs_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]);
    let sql = |statement: String| {
        let credentials = profile.network_credentials().unwrap();
        let target = &target;
        Box::pin(async move {
            target
                .execute(credentials, &statement, false, Arc::default())
                .await
        })
    };
    let create = sql(format!("CREATE DATABASE {schema}")).await.unwrap();
    assert!(create.error.is_none(), "{:?}", create.error);
    let outcome = std::panic::AssertUnwindSafe(Box::pin(async {
        let create = sql(format!(
            "CREATE TABLE {schema}.sample (event_time TIMESTAMP, sequence INT PRIMARY KEY, reading INT)"
        ))
        .await
        .unwrap();
        assert!(create.error.is_none(), "{:?}", create.error);
        let timestamp = chrono::Utc::now().timestamp_millis();
        let write = sql(format!(
            "INSERT INTO {schema}.sample VALUES ({timestamp}, 1, 42) ({timestamp}, 2, 43) ({}, 1, 44); SELECT reading FROM {schema}.sample ORDER BY event_time, sequence;",
            timestamp + 1,
        ))
            .await
            .unwrap();
        assert!(write.error.is_none(), "{:?}", write.error);
        assert_eq!(write.completed_statements, Some(2));
        assert_eq!(write.results[1].rows.len(), 3);
        assert_eq!(write.results[1].rows[0][0].display(), "42");
        let page = target
            .browse(
                profile.network_credentials().unwrap(),
                &schema,
                "sample",
                0,
                true,
            )
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        assert_eq!(page["rows"].as_array().unwrap().len(), 3);
        assert_eq!(page["rows"][0][2]["value"], "44");
        assert_eq!(page["rows"][1][2]["value"], "42");
        assert_eq!(page["rows"][2][2]["value"], "43");
        let range = dbspoke_core::TimeRange {
            start: chrono::DateTime::from_timestamp_micros(timestamp * 1000 - 500)
                .unwrap()
                .to_rfc3339(),
            stop: chrono::DateTime::from_timestamp_millis(timestamp + 1)
                .unwrap()
                .to_rfc3339(),
        };
        let browse = async |table, offset| {
            let page = target
                .browse_with_time_range(
                    profile.network_credentials().unwrap(),
                    &schema,
                    table,
                    offset,
                    true,
                    Some(&range),
                )
                .await
                .unwrap();
            serde_json::to_value(page).unwrap()
        };
        let filtered = browse("sample", 0).await;
        assert_eq!(filtered["columns"], page["columns"]);
        assert_eq!(filtered["rows"].as_array().unwrap().len(), 2);
        assert_eq!(filtered["rows"][0][2]["value"], "42");
        assert_eq!(filtered["rows"][1][2]["value"], "43");
        assert_eq!(browse("sample", 1).await["rows"][0][2]["value"], "43");

        let write = sql(format!("INSERT INTO {schema}.sample VALUES ({timestamp}, 1, 50)"))
            .await
            .unwrap();
        assert!(write.error.is_none(), "{:?}", write.error);
        let filtered = browse("sample", 0).await;
        assert_eq!(filtered["rows"][0][2]["value"], "50");
        assert_eq!(filtered["rows"][1][2]["value"], "43");
        let delete = sql(format!(
            "DELETE FROM {schema}.sample WHERE event_time >= {timestamp} AND event_time < {}",
            timestamp + 1,
        ))
        .await
        .unwrap();
        assert!(delete.error.is_none(), "{:?}", delete.error);
        assert_eq!(browse("sample", 0).await["rows"], json!([]));
        let remaining = target
            .browse(profile.network_credentials().unwrap(), &schema, "sample", 0, true)
            .await
            .unwrap();
        let remaining = serde_json::to_value(remaining).unwrap();
        assert_eq!(remaining["rows"].as_array().unwrap().len(), 1);
        assert_eq!(remaining["rows"][0][2]["value"], "44");
        for statement in [
            format!("CREATE STABLE {schema}.metrics (ts TIMESTAMP, reading INT) TAGS (location INT)"),
            format!("CREATE TABLE {schema}.b USING {schema}.metrics TAGS (1)"),
            format!("CREATE TABLE {schema}.a USING {schema}.metrics TAGS (1)"),
            format!("INSERT INTO {schema}.b VALUES ({timestamp}, 60) {schema}.a VALUES ({timestamp}, 70)"),
        ] {
            let result = sql(statement).await.unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
        }
        let stable = browse("metrics", 0).await;
        assert_eq!(stable["rows"].as_array().unwrap().len(), 2);
        assert_eq!(stable["rows"][0][1]["value"], "70");
        assert_eq!(browse("metrics", 1).await["rows"][0][1]["value"], "60");
        let pairing = store
            .pair_agent_with_binding(
                "TDengine table in another schema".into(),
                profile.id.clone(),
                vec![ObjectGrant {
                    schema: Some(schema.clone()),
                    name: "sample".into(),
                    fields: vec!["reading".into()],
                    query: false,
                }],
                true,
            )
            .await
            .unwrap();
        let agent = Session::new(store.clone(), pairing.grant.id, pairing.token.into());
        let objects = agent.objects(&profile.id).await.unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].schema.as_deref(), Some(schema.as_str()));
        let fields = agent
            .describe(&profile.id, Some(&schema), "sample")
            .await
            .unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, "reading");
        assert!(
            agent
                .describe(&profile.id, Some("log"), "sample")
                .await
                .is_err()
        );
        let drop_table = sql(format!("DROP TABLE {schema}.sample")).await.unwrap();
        assert!(drop_table.error.is_none(), "{:?}", drop_table.error);
        assert!(agent.objects(&profile.id).await.unwrap().is_empty());
        assert!(
            agent
                .describe(&profile.id, Some(&schema), "sample")
                .await
                .is_err()
        );
    }))
    .catch_unwind()
    .await;
    let cleanup = sql(format!("DROP DATABASE {schema}")).await.unwrap();
    store.delete(&profile.id).unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(cleanup.error.is_none(), "{:?}", cleanup.error);
}

#[tokio::test]
#[ignore = "requires the IoTDB 1.3 REST v2 fixture"]
async fn iotdb_rest_v2_browses_and_scopes_devices() {
    use futures_util::FutureExt;

    let target = parse_network_dsn("http://root@127.0.0.1:38081/root", Some(Driver::Iotdb))
        .unwrap()
        .target;
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::open(fixture.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "IoTDB REST fixture".into(),
                target: target.clone(),
                password: Some(std::env::var("DBSPOKE_TEST_IOTDB_PASSWORD").unwrap()),
                read_only: false,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let run = |statement: String| {
        let target = &target;
        let credentials = credentials();
        Box::pin(async move {
            let sql = format!(":exec\n{statement}");
            let output = target
                .execute(credentials, &sql, false, Arc::default())
                .await
                .unwrap();
            assert!(output.error.is_none(), "{:?}", output.error);
        })
    };
    let schema = format!("root.dbs_{}", uuid::Uuid::new_v4().simple());
    let device = format!("{schema}.sample");
    run(format!("CREATE DATABASE {schema}")).await;
    let check = async {
        assert!(
            target
                .schema_objects(credentials(), Some(&schema))
                .await
                .unwrap()
                .is_empty()
        );
        run(format!(
            "INSERT INTO {device}(timestamp,reading) VALUES (42,42)"
        ))
        .await;
        let page = target
            .browse(credentials(), &schema, &device, 0, true)
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        assert_eq!(page["columns"][1]["name"], format!("{device}.reading"));
        assert_eq!(page["rows"][0][0]["value"], "42");
        let empty = target
            .browse(credentials(), &schema, &device, 1, true)
            .await
            .unwrap();
        let empty = serde_json::to_value(empty).unwrap();
        assert_eq!(empty["columns"], page["columns"]);
        assert_eq!(empty["rows"], json!([]));
        run(format!(
            "INSERT INTO {device}(timestamp,reading) VALUES (41,41),(43,43),(44,44)"
        ))
        .await;
        let bounds = |start: &str, stop: &str| dbspoke_core::TimeRange {
            start: start.into(),
            stop: stop.into(),
        };
        let browse_range = async |offset, range: Option<dbspoke_core::TimeRange>| {
            target
                .browse_with_time_range(
                    credentials(),
                    &schema,
                    &device,
                    offset,
                    true,
                    range.as_ref(),
                )
                .await
                .map(|page| serde_json::to_value(page).unwrap())
        };
        let range = bounds("1970-01-01T08:00:00.042+08:00", "1970-01-01T00:00:00.044Z");
        let filtered = browse_range(0, Some(range)).await.unwrap();
        assert_eq!(filtered["columns"], page["columns"]);
        assert_eq!(filtered["rows"].as_array().unwrap().len(), 2);
        assert_eq!(filtered["rows"][0][0]["value"], "43");
        assert_eq!(filtered["rows"][1][0]["value"], "42");
        let range = bounds("1970-01-01T08:00:00.042+08:00", "1970-01-01T00:00:00.044Z");
        let next = browse_range(1, Some(range)).await.unwrap();
        assert_eq!(next["rows"].as_array().unwrap().len(), 1);
        assert_eq!(next["rows"][0][0]["value"], "42");

        let fractional = bounds("1970-01-01T00:00:00.041500Z", "1970-01-01T00:00:00.042500Z");
        let filtered = browse_range(0, Some(fractional)).await.unwrap();
        assert_eq!(filtered["rows"].as_array().unwrap().len(), 1);
        assert_eq!(filtered["rows"][0][0]["value"], "42");
        for invalid in [
            bounds("1970-01-01T00:00:00.044Z", "1970-01-01T00:00:00.042Z"),
            bounds("1970-01-01T00:00:00.042", "1970-01-01T00:00:00.044Z"),
        ] {
            assert!(matches!(
                browse_range(0, Some(invalid)).await,
                Err(dbspoke_core::Error::Invalid(_))
            ));
        }
        let unfiltered = browse_range(0, None).await.unwrap();
        assert_eq!(unfiltered["rows"].as_array().unwrap().len(), 4);
        run(format!(
            "INSERT INTO {device}(timestamp,reading,status) VALUES (42,42,7)"
        ))
        .await;
        run(format!(
            "INSERT INTO {device}(timestamp,reading) VALUES (42,90)"
        ))
        .await;
        let exact = || bounds("1970-01-01T00:00:00.042Z", "1970-01-01T00:00:00.043Z");
        let updated = browse_range(0, Some(exact())).await.unwrap();
        for (field, value) in [("reading", 90.0), ("status", 7.0)] {
            let name = format!("{device}.{field}");
            let column = updated["columns"]
                .as_array()
                .unwrap()
                .iter()
                .position(|column| column["name"] == name)
                .unwrap();
            assert_eq!(
                updated["rows"][0][column]["value"]
                    .as_str()
                    .unwrap()
                    .parse::<f64>()
                    .unwrap(),
                value
            );
        }
        let delete = format!("DELETE FROM {device}.reading WHERE time >= 42 AND time < 43");
        let rejected = target
            .execute(
                credentials(),
                &format!(":exec\n{delete}"),
                true,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(rejected.error.is_some());
        assert_eq!(
            browse_range(0, Some(exact())).await.unwrap()["rows"],
            updated["rows"]
        );
        run(delete).await;
        let deleted = browse_range(0, None).await.unwrap();
        let columns = deleted["columns"].as_array().unwrap();
        let reading = columns
            .iter()
            .position(|column| column["name"] == format!("{device}.reading"))
            .unwrap();
        let status = columns
            .iter()
            .position(|column| column["name"] == format!("{device}.status"))
            .unwrap();
        let rows = deleted["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        let number =
            |cell: &serde_json::Value| cell["value"].as_str().unwrap().parse::<f64>().unwrap();
        assert_eq!(number(&rows[1][reading]), 43.0);
        assert_eq!(rows[2][reading]["type"], "null");
        assert_eq!(number(&rows[2][status]), 7.0);
        assert_eq!(number(&rows[3][reading]), 41.0);
        let grant = ObjectGrant {
            schema: Some(schema.clone()),
            name: device.clone(),
            fields: vec![format!("{device}.reading")],
            query: false,
        };
        let ancestor = ObjectGrant {
            schema: Some("root".into()),
            ..grant.clone()
        };
        assert!(
            store
                .pair_agent_with_binding(
                    "IoTDB ancestor path".into(),
                    profile.id.clone(),
                    vec![ancestor],
                    true
                )
                .await
                .is_err()
        );
        let pairing = store
            .pair_agent_with_binding("IoTDB device".into(), profile.id.clone(), vec![grant], true)
            .await
            .unwrap();
        let agent = Session::new(
            store.clone(),
            pairing.grant.id.clone(),
            pairing.token.into(),
        );
        let objects = agent.objects(&profile.id).await.unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].name, device);
        let fields = agent
            .describe(&profile.id, Some(&schema), &device)
            .await
            .unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].name, format!("{device}.reading"));
        assert!(
            agent
                .describe(&profile.id, Some("root"), &device)
                .await
                .is_err()
        );
        store.revoke_agent(&pairing.grant.id).unwrap();
        assert!(agent.objects(&profile.id).await.is_err());
    };
    let outcome = std::panic::AssertUnwindSafe(Box::pin(check))
        .catch_unwind()
        .await;
    run(format!("DROP DATABASE {schema}")).await;
    store.delete(&profile.id).unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

#[tokio::test]
#[ignore = "requires the GreptimeDB MySQL fixture"]
async fn greptimedb_mysql_previews_time_index() {
    use futures_util::FutureExt;

    let target = parse_network_dsn(
        "mysql://root@127.0.0.1:34002/public?ssl-mode=DISABLED",
        Some(Driver::Greptimedb),
    )
    .unwrap()
    .target;
    let credentials = || NetworkCredentials::from_password("");
    target.test(&credentials()).await.unwrap();
    let table = format!("dbs_{}", uuid::Uuid::new_v4().simple());
    let run = async |statement: String| {
        let result = target
            .execute(credentials(), &statement, false, Arc::default())
            .await
            .unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
    };
    run(format!("CREATE TABLE {table} (event_time TIMESTAMP(6) TIME INDEX, sensor STRING, reading INT, PRIMARY KEY (sensor))")).await;
    let verify = async {
        assert!(
            target
                .schema_objects(credentials(), Some("public"))
                .await
                .unwrap()
                .iter()
                .any(|object| object.name == table)
        );
        run(format!("INSERT INTO {table} VALUES ('2026-12-10 00:00:00.000001','b',2), ('2026-12-10 00:00:00.000001','a',1), ('2026-12-10 00:00:00.000002','a',3)")).await;
        let range = dbspoke_core::TimeRange {
            start: "2026-12-10T08:00:00.0000005+08:00".into(),
            stop: "2026-12-10T00:00:00.000002Z".into(),
        };
        let browse = async |offset, range: Option<&dbspoke_core::TimeRange>| {
            serde_json::to_value(
                target
                    .browse_with_time_range(credentials(), "public", &table, offset, true, range)
                    .await
                    .unwrap(),
            )
            .unwrap()
        };
        let unfiltered = browse(0, None).await;
        let readings = |page: &serde_json::Value| {
            page["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row[2]["value"].clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(readings(&unfiltered), ["3", "1", "2"]);
        assert_eq!(readings(&browse(1, None).await), ["1", "2"]);
        let filtered = browse(0, Some(&range)).await;
        assert_eq!(filtered["columns"], unfiltered["columns"]);
        assert_eq!(filtered["rows"].as_array().unwrap().len(), 2);
        assert_eq!(filtered["rows"][0][2]["value"], "1");
        assert_eq!(browse(1, Some(&range)).await["rows"][0][2]["value"], "2");
        run(format!(
            "INSERT INTO {table} VALUES ('2026-12-10 00:00:00.000001','a',4)"
        ))
        .await;
        assert_eq!(browse(0, Some(&range)).await["rows"][0][2]["value"], "4");
        let delete = format!("DELETE FROM {table} WHERE event_time < '2026-12-10 00:00:00.000002'");
        assert!(
            target
                .execute(credentials(), &delete, true, Arc::default())
                .await
                .is_err()
        );
        run(delete).await;
        assert_eq!(browse(0, Some(&range)).await["rows"], json!([]));
        assert_eq!(browse(0, None).await["rows"][0][2]["value"], "3");
    };
    let outcome = std::panic::AssertUnwindSafe(Box::pin(verify))
        .catch_unwind()
        .await;
    run(format!("DROP TABLE {table}")).await;
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
}

async fn http_sql_workbench(driver: dbspoke_core::Driver, uri: &str, storage: &str, series: &str) {
    let schema = "default";
    let target = parse_network_dsn(uri, Some(driver)).unwrap().target;
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "HTTP SQL fixture".into(),
                target: target.clone(),
                read_only: false,
                password: None,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let clickhouse = target.driver == dbspoke_core::Driver::Clickhouse;
    let query_schema = (!clickhouse).then_some(schema);
    let credentials = || NetworkCredentials::from_password("");
    target
        .test(&credentials())
        .await
        .unwrap_or_else(|error| panic!("{uri}: {error}"));
    assert!(
        target
            .schemas(credentials())
            .await
            .unwrap()
            .iter()
            .any(|name| name == schema)
    );
    let stop = Arc::new(AtomicBool::new(false));
    let mut editor = NetworkSession::open_in_schema(
        target.clone(),
        credentials(),
        false,
        stop.clone(),
        query_schema,
    )
    .await
    .unwrap()
    .unwrap();
    let table = format!("dbspoke_{}", uuid::Uuid::new_v4().simple());
    for (sql, expected) in [
        (format!("CREATE TABLE {table} {storage}"), None),
        (format!("SELECT id FROM {table}"), Some(0)),
        (format!("INSERT INTO {table} VALUES (42)"), None),
        (format!("SELECT id FROM {table}"), Some(1)),
    ] {
        let output = editor.execute(&sql, stop.clone()).await.unwrap();
        assert!(output.error.is_none(), "{uri} {sql}: {:?}", output.error);
        if let Some(expected) = expected {
            assert_eq!(output.results[0].columns, ["id"]);
            assert_eq!(output.results[0].rows.len(), expected);
        }
    }
    assert!(
        target
            .schema_objects(credentials(), Some(schema))
            .await
            .unwrap()
            .iter()
            .any(|item| item.name == table)
    );
    let page = target
        .browse(credentials(), schema, &table, 0, true)
        .await
        .unwrap_or_else(|error| panic!("{uri}: {error}"));
    assert_eq!(
        serde_json::to_value(page).unwrap()["rows"][0][0]["value"],
        "42"
    );
    let empty = target
        .browse(credentials(), schema, &table, 1, true)
        .await
        .unwrap_or_else(|error| panic!("{uri}: {error}"));
    let empty = serde_json::to_value(empty).unwrap();
    assert_eq!(empty["columns"][0]["name"], "id");
    assert_eq!(empty["rows"], json!([]));
    if clickhouse {
        let indexes = target.indexes(credentials(), schema, &table).await.unwrap();
        assert!(
            indexes
                .iter()
                .any(|index| index.name.starts_with("ORDER BY"))
        );
        assert!(indexes.iter().any(|index| index.name.starts_with("idx_id")));
        assert!(
            indexes
                .iter()
                .all(|index| !index.unique && !index.primary_key)
        );
    }
    let mut streamed = [0; 3];
    let script = format!("SELECT 'a;b' AS marker; {series}; SELECT 9 AS last_value_dbs;");
    let output = editor
        .execute_with_batches(&script, stop.clone(), &mut |index, _, rows| {
            assert_eq!(rows.start, streamed[index]);
            assert!(rows.len() <= 128);
            streamed[index] += rows.len()
        })
        .await
        .unwrap();
    assert!(output.error.is_none(), "{uri} {series}: {:?}", output.error);
    assert_eq!(output.completed_statements, Some(3));
    assert_eq!(output.results[0].rows[0][0].display(), "a;b");
    assert_eq!(output.results[1].rows.len(), 4000);
    assert_eq!(output.results[2].rows[0][0].display(), "9");
    assert_eq!(streamed, [1, 4000, 1]);
    let failed = editor.execute(&format!("SELECT id FROM {table}; SELECT missing_field FROM {table}; INSERT INTO {table} VALUES (7)"), stop.clone()).await.unwrap();
    assert!(failed.error.is_some());
    assert_eq!(failed.completed_statements, Some(1));
    assert_eq!(failed.stopped_at_statement, Some(2));
    assert_eq!(failed.results.len(), 1);
    assert_eq!(failed.results[0].rows[0][0].display(), "42");

    let mut reader = NetworkSession::open_in_schema(
        target.clone(),
        credentials(),
        true,
        stop.clone(),
        query_schema,
    )
    .await
    .unwrap()
    .unwrap();
    let insert = reader
        .execute(&format!("INSERT INTO {table} VALUES (7)"), stop.clone())
        .await
        .unwrap();
    assert!(insert.error.is_some(), "{uri} accepted a read-only insert");
    let output = editor
        .execute(&format!("SELECT id FROM {table}"), stop.clone())
        .await
        .unwrap();
    assert!(output.error.is_none(), "{uri}: {:?}", output.error);
    assert_eq!(output.results[0].rows.len(), 1);
    if clickhouse {
        let output = editor.execute(
                "SELECT toUInt64('18446744073709551615') AS n, toDecimal128('12345678901234567890.123456789', 9) AS d",
                stop.clone(),
            ).await.unwrap();
        assert!(output.error.is_none(), "{uri}: {:?}", output.error);
        assert_eq!(
            output.results[0].rows[0][0].display(),
            "18446744073709551615"
        );
        assert_eq!(
            output.results[0].rows[0][1].display(),
            "12345678901234567890.123456789"
        );
    } else {
        let cancel = Arc::new(AtomicBool::new(false));
        let long_query = format!(
            "SELECT sum(sin(CAST(a.orderkey + b.orderkey AS double))) FROM tpch.sf1.orders a CROSS JOIN tpch.sf1.orders b /* {table} */"
        );
        let (result, ()) = tokio::join!(editor.execute(&long_query, cancel.clone()), async {
            tokio::time::sleep(Duration::from_secs(2)).await;
            cancel.store(true, Ordering::Relaxed);
        });
        let output = result.unwrap();
        assert!(output.outcome_unknown, "{uri}: {:?}", output.error);
        let header = if target.driver == dbspoke_core::Driver::Trino {
            "X-Trino-User"
        } else {
            "X-Presto-User"
        };
        let queries_url = format!("http://127.0.0.1:{}/v1/query", target.port);
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let queries: Vec<Value> = client
                    .get(&queries_url)
                    .header(header, "fixture")
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json()
                    .await
                    .unwrap();
                if queries.iter().any(|query| {
                    query["query"]
                        .as_str()
                        .is_some_and(|sql| sql.contains(&long_query))
                        && query["errorCode"]["name"] == "USER_CANCELED"
                }) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{uri}: coordinator did not report USER_CANCELED"));
        editor = NetworkSession::open_in_schema(
            target,
            credentials(),
            false,
            stop.clone(),
            query_schema,
        )
        .await
        .unwrap()
        .unwrap();
    }
    let values = (1..=103)
        .rev()
        .map(|i| format!("({i})"))
        .collect::<Vec<_>>();
    let insert = format!("INSERT INTO {table} VALUES {}", values.join(","));
    let output = editor.execute(&insert, stop.clone()).await.unwrap();
    assert!(output.error.is_none(), "{uri}: {:?}", output.error);
    let target = profile.network.as_ref().unwrap();
    let mut ids = Vec::new();
    for offset in [0, 100] {
        let page = target
            .browse(credentials(), schema, &table, offset, false)
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        assert_eq!(page["editable"], false);
        assert_eq!(page["hasMore"], offset == 0);
        for row in page["rows"].as_array().unwrap() {
            ids.push(row[0]["value"].as_str().unwrap().parse::<u32>().unwrap());
        }
    }
    let mut expected: Vec<_> = (1..=103).collect();
    expected.insert(42, 42);
    assert_eq!(ids, expected);
    verify_agent_structure(&store, &profile.id, schema, &table, "id").await;
    let output = editor
        .execute(&format!("DROP TABLE {table}"), stop)
        .await
        .unwrap();
    assert!(output.error.is_none(), "{uri}: {:?}", output.error);
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires the Go worker and independent HiveServer2 SASL, NOSASL, and HTTP fixtures"]
async fn hive_transports_share_native_sql_workbench() {
    use futures_util::FutureExt;

    for uri in [
        "jdbc:hive2://127.0.0.1:31000/default;user=fixture;transportMode=binary;ssl=false",
        "jdbc:hive2://127.0.0.1:31001/default;user=fixture;transportMode=http;httpPath=cliservice;ssl=false",
        "jdbc:hive2://127.0.0.1:31002/default;user=fixture;auth=noSasl;ssl=false",
    ] {
        let target = parse_network_dsn(uri, None).unwrap().target;
        let credentials = || NetworkCredentials::from_password("");
        let workspace = tempfile::tempdir().unwrap();
        let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
        support::allow_query_grants(&store);
        let profile = store
            .save_network(
                None,
                NetworkInput {
                    name: "Hive fixture".into(),
                    target: target.clone(),
                    read_only: false,
                    password: None,
                    ssh_secret: None,
                },
            )
            .await
            .unwrap();
        assert!(
            target
                .schemas(credentials())
                .await
                .unwrap()
                .contains(&"default".into())
        );
        let stop = Arc::new(AtomicBool::new(false));
        let mut editor = NetworkSession::open(target.clone(), credentials(), false, stop.clone())
            .await
            .unwrap()
            .unwrap();
        let table = format!(
            "dbspoke_{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        );
        let view = format!("{table}_view");
        let check = async {
            for (sql, expected) in [
                (
                    format!("CREATE TABLE {table}(id INT, private_col STRING) STORED AS ORC"),
                    None,
                ),
                (format!("SELECT id FROM {table}"), Some(0)),
                (
                    format!(
                        "INSERT INTO {table} VALUES (44, 'z'), (43, 'b'), (43, 'a'), (42, 'hidden')"
                    ),
                    None,
                ),
                (
                    format!("CREATE VIEW {view} AS SELECT id FROM {table} WHERE id = 42"),
                    None,
                ),
                (format!("SELECT id FROM {view}"), Some(1)),
            ] {
                let output = editor.execute(&sql, stop.clone()).await.unwrap();
                assert!(output.error.is_none(), "{uri} {sql}: {:?}", output.error);
                if let Some(expected) = expected {
                    assert_eq!(output.results[0].columns, ["id"]);
                    assert_eq!(output.results[0].rows.len(), expected);
                }
            }
            let objects = target
                .schema_objects(credentials(), Some("default"))
                .await
                .unwrap();
            assert!(
                objects
                    .iter()
                    .any(|object| object.name == table && object.kind == "table")
            );
            assert!(
                objects
                    .iter()
                    .any(|object| object.name == view && object.kind == "view")
            );
            let page = target
                .browse(credentials(), "default", &view, 0, true)
                .await
                .unwrap();
            let page = serde_json::to_value(page).unwrap();
            assert_eq!(page["columns"][0]["name"], "id");
            assert_eq!(page["rows"][0][0]["value"], "42");
            assert_eq!(page["hasMore"], false);
            let next = target
                .browse(credentials(), "default", &table, 1, false)
                .await
                .unwrap();
            let next = serde_json::to_value(next).unwrap();
            assert_eq!(next["editable"], false);
            assert_eq!(next["rows"].as_array().unwrap().len(), 3);
            assert_eq!(next["rows"][0][1]["value"], "a");
            assert_eq!(next["rows"][1][1]["value"], "b");
            assert_eq!(next["rows"][2][0]["value"], "44");
            verify_agent_structure(&store, &profile.id, "default", &table, "id").await;
            let query_scope = ObjectGrant {
                schema: Some("default".into()),
                name: table.clone(),
                fields: vec!["id".into()],
                query: true,
            };
            assert!(
                store
                    .pair_agent(
                        "Unconfirmed Hive query".into(),
                        profile.id.clone(),
                        vec![query_scope.clone()]
                    )
                    .await
                    .is_err()
            );
            assert!(
                store
                    .pair_agent_with_binding(
                        "Hive structured query".into(),
                        profile.id.clone(),
                        vec![query_scope],
                        true,
                    )
                    .await
                    .is_err(),
                "{uri}"
            );
        };
        let outcome = std::panic::AssertUnwindSafe(check).catch_unwind().await;
        let drop_view = editor
            .execute(&format!("DROP VIEW IF EXISTS {view}"), stop.clone())
            .await;
        let drop_table = editor
            .execute(&format!("DROP TABLE IF EXISTS {table}"), stop.clone())
            .await;
        store.delete(&profile.id).unwrap();
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
        assert!(drop_view.unwrap().error.is_none());
        assert!(drop_table.unwrap().error.is_none());
    }
}

#[tokio::test]
#[ignore = "requires three TLS-enabled HiveServer2 fixtures and their private CA"]
async fn hive_transports_verify_tls_and_cancel_on_server() {
    let ca = std::env::var_os("DBSPOKE_TEST_HIVE_CA").unwrap();
    for (port, options) in [
        (31010, "transportMode=binary"),
        (31011, "transportMode=http;httpPath=cliservice"),
        (31012, "auth=noSasl"),
    ] {
        let uri = format!("jdbc:hive2://localhost:{port}/default;user=fixture;ssl=true;{options}");
        let mut target = parse_network_dsn(&uri, None).unwrap().target;
        target.ca_file = Some((&ca).into());
        let credentials = || NetworkCredentials::from_password("");
        let mut untrusted = target.clone();
        untrusted.ca_file = None;
        assert!(untrusted.test(&credentials()).await.is_err(), "{options}");
        let mut wrong_host = target.clone();
        wrong_host.host = "127.0.0.1".into();
        assert!(wrong_host.test(&credentials()).await.is_err(), "{options}");
        let stop = Arc::new(AtomicBool::new(false));
        let mut editor = NetworkSession::open(target, credentials(), false, stop.clone())
            .await
            .unwrap()
            .unwrap();
        let probe = editor
            .execute("SELECT 1 AS marker", stop.clone())
            .await
            .unwrap();
        assert!(probe.error.is_none(), "{options}: {:?}", probe.error);
        assert_eq!(probe.results[0].columns, ["marker"]);
        let mut batches = Vec::new();
        let records = editor
            .execute_with_batches(
                "SELECT 'a;b' AS marker; SELECT posexplode(split(space(128), ' ')); SELECT 3 AS marker;",
                stop.clone(),
                &mut |index, _, range| batches.push((index, range)),
            )
            .await
            .unwrap();
        assert!(records.error.is_none(), "{options}: {:?}", records.error);
        assert_eq!(batches, [(0, 0..1), (1, 0..128), (1, 128..129), (2, 0..1)]);
        assert_eq!(records.completed_statements, Some(3));
        assert_eq!(records.results[0].rows[0][0].display(), "a;b");
        assert_eq!(records.results[1].rows.len(), 129);
        assert_eq!(records.results[1].rows[128][0].display(), "128");
        assert_eq!(records.results[2].rows[0][0].display(), "3");
        let (output, ()) = tokio::join!(
            editor.execute(
                "SELECT 1 AS marker; SELECT reflect('java.lang.Thread', 'sleep', CAST(15000 AS BIGINT)); SELECT 3 AS marker",
                stop.clone(),
            ),
            async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                stop.store(true, Ordering::Relaxed);
            },
        );
        let output = output.unwrap();
        assert!(
            output.cancelled && !output.outcome_unknown,
            "{options}: {:?}",
            output.error
        );
        assert!(output.error.is_none());
        assert_eq!(output.completed_statements, Some(1));
        assert_eq!(output.stopped_at_statement, Some(2));
        assert_eq!(output.results.len(), 1);
        let probe = editor
            .execute("SELECT 2 AS marker", Arc::new(AtomicBool::new(false)))
            .await
            .unwrap();
        assert!(probe.error.is_none(), "{options}: {:?}", probe.error);
        assert!(matches!(
            probe.results[0].rows[0].as_slice(),
            [dbspoke_core::Cell::Integer(value)] if value == "2"
        ));
    }
}

#[tokio::test]
#[ignore = "requires the Go worker and an independent IRIS USER namespace"]
async fn iris_grid_commits_and_rejects_stale_rows() {
    use futures_util::FutureExt;

    let uri = std::env::var("DBSPOKE_TEST_IRIS_URI").unwrap();
    let imported = parse_network_dsn(&uri, Some(Driver::Iris)).unwrap();
    let target = imported.target;
    let password = std::env::var("DBSPOKE_TEST_IRIS_PASSWORD")
        .ok()
        .or(imported.password);
    let workspace = tempfile::tempdir().unwrap();
    let store = Store::open(workspace.path().join("workspace.sqlite3")).unwrap();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "IRIS grid fixture".into(),
                target: target.clone(),
                read_only: false,
                password,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let schema = "SQLUser";
    let table = format!("DBS_{}", uuid::Uuid::new_v4().simple()).to_uppercase();
    let run = |sql| target.execute(credentials(), sql, false, Arc::default());
    let setup = format!(
        "CREATE TABLE {schema}.{table} (ID INT, SEQ NUMERIC(8, 2), TXT VARCHAR(100), N INT IDENTITY, AMOUNT NUMERIC(19, 4), PRIMARY KEY (ID, SEQ))"
    );
    let result = run(&setup).await.unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);

    let check = async {
        let browse = |read_only| {
            let page = target.browse(credentials(), schema, &table, 0, read_only);
            async { serde_json::to_value(page.await.unwrap()).unwrap() }
        };
        let first = browse(false).await;
        assert_eq!(first["writeMode"], "atomic");
        let script = format!(
            "BEGIN; INSERT INTO {schema}.{table}(ID,SEQ,TXT) VALUES (9,2,'text;value'); SELECT TXT FROM {schema}.{table}; ROLLBACK; SELECT TXT FROM {schema}.{table}"
        );
        let transaction = target
            .execute(credentials(), &script, false, Arc::default())
            .await
            .unwrap();
        assert!(transaction.error.is_none(), "{:?}", transaction.error);
        assert_eq!(transaction.completed_statements, Some(5));
        assert_eq!(transaction.results[2].rows[0][0].display(), "text;value");
        assert!(transaction.results[4].rows.is_empty());
        assert_eq!(first["columns"][3]["writable"], false);
        assert_eq!(browse(true).await["editable"], false);
        let columns = ["ID", "SEQ", "TXT", "N", "AMOUNT"].map(str::to_owned);
        let insert = |seq| {
            json!({"kind":"insert", "values":[
                {"column":0,"value":{"type":"integer","value":"1"}},
                {"column":1,"value":{"type":"decimal","value":seq}},
                {"column":2,"value":{"type":"text","value":"first"}},
                {"column":4,"value":{"type":"decimal","value":"900000000000001.0001"}}
            ]})
        };
        let apply = |changes: Vec<Value>| {
            let changes: Vec<Change> = changes
                .into_iter()
                .map(|v| serde_json::from_value(v).unwrap())
                .collect();
            apply_network_changes(&profile, schema, &table, &columns, changes)
        };
        assert_eq!(apply(vec![insert("10"), insert("2")]).await.unwrap(), 2);
        let original = browse(false).await;
        assert_eq!(original["rows"][0][1]["value"], "2");
        assert_eq!(original["rows"][0][4]["value"], "900000000000001.0001");
        let update = json!({"kind":"update", "original":original["rows"][0], "values":[
            {"column":2,"value":{"type":"text","value":"中文 '文本'"}},
            {"column":4,"value":{"type":"decimal","value":"-0.0001"}}
        ]});
        let delete = json!({"kind":"delete", "original":original["rows"][1]});
        assert_eq!(apply(vec![update.clone(), delete]).await.unwrap(), 2);
        let result = apply(vec![insert("3"), update]).await;
        assert!(result.err().unwrap().to_string().contains("行已变化"));
        let final_page = browse(false).await;
        assert_eq!(final_page["rows"].as_array().unwrap().len(), 1);
        assert_eq!(final_page["rows"][0][2]["value"], "中文 '文本'");
        assert!(matches!(
            final_page["rows"][0][4]["value"].as_str(),
            Some("-0.0001" | "-.0001")
        ));

        let edit = |text| {
            json!({"kind":"update", "original":final_page["rows"][0], "values":[
                {"column":2,"value":{"type":"text","value":text}}
            ]})
        };
        let (first, second) = tokio::join!(apply(vec![edit("first")]), apply(vec![edit("second")]));
        let (winner, rejected) = match (first, second) {
            (Ok(1), Err(error)) => ("first", error),
            (Err(error), Ok(1)) => ("second", error),
            other => panic!("expected one successful edit and one stale edit: {other:?}"),
        };
        assert!(rejected.to_string().contains("行已变化"));
        assert_eq!(browse(false).await["rows"][0][2]["value"], winner);
    };
    let outcome = std::panic::AssertUnwindSafe(check).catch_unwind().await;
    let _ = run(&format!("DROP TABLE {schema}.{table}")).await;
    if let Err(error) = outcome {
        std::panic::resume_unwind(error);
    }
}

#[tokio::test]
#[ignore = "requires the Go worker, an independent IRIS namespace and a pinned SSH fixture"]
async fn iris_browses_primary_key_pages_over_ssh() {
    use futures_util::FutureExt;

    let uri = std::env::var("DBSPOKE_TEST_IRIS_URI").unwrap();
    let imported = parse_network_dsn(&uri, Some(Driver::Iris)).unwrap();
    let mut target = imported.target;
    target.ssh = Some(SshTarget {
        host: "127.0.0.1".into(),
        port: std::env::var("DBSPOKE_TEST_SSH_PORT")
            .unwrap()
            .parse()
            .unwrap(),
        user: "fixture".into(),
        host_fingerprint: std::env::var("DBSPOKE_TEST_SSH_FINGERPRINT").unwrap(),
        auth: SshAuth::Password,
    });
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    support::allow_query_grants(&store);
    let input = |target| NetworkInput {
        name: "IRIS SSH fixture".into(),
        read_only: false,
        target,
        password: std::env::var("DBSPOKE_TEST_IRIS_PASSWORD")
            .ok()
            .or_else(|| imported.password.clone()),
        ssh_secret: Some(std::env::var("DBSPOKE_TEST_SSH_PASSWORD").unwrap()),
    };
    let mut wrong_key = target.clone();
    wrong_key.ssh.as_mut().unwrap().host_fingerprint = format!("SHA256:{}", "A".repeat(43));
    let error = store
        .test_network(None, input(wrong_key))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("SSH 主机指纹不匹配"));
    let saved = store
        .save_network(None, input(target.clone()))
        .await
        .unwrap();
    let profile = Store::open(path).unwrap().get(&saved.id).unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let mut session = NetworkSession::open(target.clone(), credentials(), false, Arc::default())
        .await
        .unwrap()
        .unwrap();
    let schema = "SQLUser";
    let table = format!("DBS_{}", uuid::Uuid::new_v4().simple());
    let view = format!("{table}_VIEW");
    let definition =
        format!("CREATE TABLE {schema}.{table} (ID INT, SEQ INT, PRIMARY KEY (ID, SEQ))");
    let result = session.execute(&definition, Arc::default()).await.unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);

    let check = async {
        for seq in (1..=102).rev() {
            let id = if seq <= 101 { 1 } else { 2 };
            let insert = format!("INSERT INTO {schema}.{table} VALUES ({id}, {seq})");
            let result = session.execute(&insert, Arc::default()).await.unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
        }
        let definition = format!(
            "CREATE VIEW {schema}.{view} AS SELECT SEQ FROM {schema}.{table} WHERE SEQ = 102"
        );
        let result = session.execute(&definition, Arc::default()).await.unwrap();
        assert!(result.error.is_none(), "{:?}", result.error);
        assert!(
            target
                .schemas(credentials())
                .await
                .unwrap()
                .iter()
                .any(|name| name == schema)
        );
        let objects = target
            .schema_objects(credentials(), Some(schema))
            .await
            .unwrap();
        assert!(
            objects
                .iter()
                .any(|item| item.name == view && item.kind == "view")
        );
        for (offset, expected, more) in [(0, 100, true), (100, 2, false)] {
            let page = target
                .browse(credentials(), schema, &table, offset, false)
                .await
                .unwrap();
            let page = serde_json::to_value(page).unwrap();
            assert_eq!(page["columns"][0]["primaryKey"], true);
            assert_eq!(page["columns"][1]["primaryKey"], true);
            assert_eq!(page["hasMore"], more);
            let rows = page["rows"].as_array().unwrap();
            assert_eq!(rows.len(), expected);
            for (index, row) in rows.iter().enumerate() {
                assert_eq!(row[1]["value"], (offset as usize + index + 1).to_string());
            }
        }
        let page = target
            .browse(credentials(), schema, &view, 0, false)
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        assert_eq!(page["columns"][0]["primaryKey"], false);
        assert_eq!(page["rows"][0][0]["value"], "102");
        verify_agent_structure(&store, &profile.id, schema, &table, "SEQ").await;
        let query_scope = ObjectGrant {
            schema: Some(schema.into()),
            name: table.clone(),
            fields: vec!["SEQ".into()],
            query: true,
        };
        assert!(
            store
                .pair_agent(
                    "Unconfirmed IRIS query".into(),
                    profile.id.clone(),
                    vec![query_scope.clone()]
                )
                .await
                .is_err()
        );
        let pairing = store
            .pair_agent_with_binding(
                "IRIS structured query".into(),
                profile.id.clone(),
                vec![query_scope],
                true,
            )
            .await
            .unwrap();
        let agent = Session::new(
            store.clone(),
            pairing.grant.id.clone(),
            pairing.token.into(),
        );
        let request = RecordsRequest {
            connection: profile.id.clone(),
            schema: Some(schema.into()),
            object: table.clone(),
            fields: vec!["SEQ".into()],
            equals: vec![dbspoke_core::agent::Equality {
                field: "SEQ".into(),
                value: dbspoke_core::agent::FilterValue::Integer("102".into()),
            }],
            sort: vec![],
            limit: Some(1),
            cursor: None,
        };
        let page = agent.read(&request, 0).await.unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0][0].display(), "102");
        let mut second_page = request.clone();
        second_page.equals.clear();
        second_page.sort = vec![dbspoke_core::agent::Sort {
            field: "SEQ".into(),
            descending: false,
        }];
        second_page.limit = Some(2);
        let page = agent.read(&second_page, 100).await.unwrap();
        assert_eq!(page.rows.len(), 2);
        assert_eq!(page.rows[0][0].display(), "101");
        assert_eq!(page.rows[1][0].display(), "102");
        let mut denied_request = request.clone();
        denied_request.fields = vec!["ID".into()];
        assert!(agent.read(&denied_request, 0).await.is_err());
        store.revoke_agent(&pairing.grant.id).unwrap();
        assert!(agent.read(&request, 0).await.is_err());
        let no_primary_key = ObjectGrant {
            schema: Some(schema.into()),
            name: view.clone(),
            fields: vec!["SEQ".into()],
            query: true,
        };
        assert!(
            store
                .pair_agent_with_binding(
                    "IRIS view without key".into(),
                    profile.id.clone(),
                    vec![no_primary_key],
                    true,
                )
                .await
                .is_err()
        );
    };
    let outcome = std::panic::AssertUnwindSafe(check).catch_unwind().await;
    let _ = session
        .execute(&format!("DROP VIEW {schema}.{view}"), Arc::default())
        .await;
    let cleanup = session
        .execute(&format!("DROP TABLE {schema}.{table}"), Arc::default())
        .await;
    session.close().await.unwrap();
    store.delete(&saved.id).unwrap();
    if let Err(panic) = outcome {
        std::panic::resume_unwind(panic);
    }
    assert!(cleanup.unwrap().error.is_none());
}

#[tokio::test]
#[ignore = "requires an independent DM8 schema with permission to create tables"]
async fn native_grid_dameng() {
    native_grid_workbench("DAMENG", Driver::Dameng).await;
}

#[tokio::test]
#[ignore = "requires an independent SQL Server database and schema"]
async fn native_grid_sqlserver() {
    native_grid_workbench("SQLSERVER", Driver::Sqlserver).await;
}

#[tokio::test]
#[ignore = "requires an independent Firebird database"]
async fn native_grid_firebird() {
    native_grid_workbench("FIREBIRD", Driver::Firebird).await;
}

async fn native_grid_workbench(fixture: &str, driver: Driver) {
    use futures_util::FutureExt;

    let uri = Zeroizing::new(std::env::var(format!("DBSPOKE_TEST_{fixture}_URI")).unwrap());
    let imported = parse_network_dsn(&uri, Some(driver)).unwrap();
    let target = imported.target;
    let password = std::env::var(format!("DBSPOKE_TEST_{fixture}_PASSWORD"))
        .ok()
        .or(imported.password);
    let workspace = tempfile::tempdir().unwrap();
    let location = workspace.path().join("workspace.sqlite3");
    let store = Store::open(location.clone()).unwrap();
    support::allow_query_grants(&store);
    let saved = store
        .save_network(
            None,
            NetworkInput {
                name: format!("{fixture} fixture"),
                target: target.clone(),
                read_only: false,
                password,
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let profile = Store::open(location).unwrap().get(&saved.id).unwrap();
    let credentials = || profile.network_credentials().unwrap();
    let run = |sql| target.execute(credentials(), sql, false, Arc::default());
    let schema = if driver == Driver::Sqlserver {
        "dbo"
    } else {
        &target.database
    };
    let begin = if driver == Driver::Sqlserver {
        "BEGIN TRANSACTION"
    } else {
        "BEGIN"
    };
    let table = format!("DBS_{}", &uuid::Uuid::new_v4().simple().to_string()[..16]).to_uppercase();
    let setup = format!(
        "CREATE TABLE {table} (ID INT, SEQ INT, AMOUNT DECIMAL(18, 3), PRIMARY KEY (ID, SEQ))"
    );
    let select = format!("SELECT AMOUNT FROM {table} ORDER BY ID, SEQ");
    let add_generated =
        format!("ALTER TABLE {table} ADD (DOUBLED INT GENERATED ALWAYS AS (ID * 2) VIRTUAL)");
    let result = run(&setup).await.unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    let outcome = async {
        let empty = run(&select).await.unwrap();
        assert!(empty.error.is_none(), "{:?}", empty.error);
        assert!(empty.results[0].rows.is_empty());
        assert_eq!(empty.results[0].columns, ["AMOUNT"]);
        assert_eq!(empty.results[0].affected, None);
        if driver == Driver::Dameng {
            let wide = run(
                "SELECT LEVEL AS ID, RPAD('a', 900, 'a') AS TXT FROM DUAL CONNECT BY LEVEL <= 5100",
            )
            .await
            .unwrap();
            assert!(wide.error.is_none(), "{:?}", wide.error);
            let results = &wide.results[0];
            assert_eq!(results.columns, ["ID", "TXT"]);
            assert_eq!(results.rows.len(), 5000);
            assert_eq!(results.rows[4999][0].display(), "5000");
            assert!(results.truncated);
            let mut session =
                NetworkSession::open(target.clone(), credentials(), false, Arc::default())
                    .await
                    .unwrap()
                    .unwrap();
            let mut batches = Vec::new();
            let script = format!(
                "-- tx\nBEGIN; INSERT INTO {table} VALUES (7,7,1); SELECT LEVEL AS ID FROM DUAL CONNECT BY LEVEL <= 129; SELECT MISSING_COL FROM {table}; COMMIT;"
            );
            let failed = session
                .execute_with_batches(&script, Arc::default(), &mut |index, _, range| {
                    batches.push((index, range))
                })
                .await
                .unwrap();
            assert!(failed.error.is_some());
            assert_eq!(failed.completed_statements, Some(3));
            assert_eq!(failed.stopped_at_statement, Some(4));
            assert_eq!(batches, [(2, 0..128), (2, 128..129)]);
            assert_eq!(failed.results[2].rows.len(), 129);
            assert!(session.in_transaction());
            let rollback = session
                .execute(&format!("ROLLBACK; {select}"), Arc::default())
                .await
                .unwrap();
            assert!(rollback.error.is_none(), "{:?}", rollback.error);
            assert!(rollback.results[1].rows.is_empty());
            assert!(!session.in_transaction());
            session.close().await.unwrap();
            let read_only = target
                .execute(
                    credentials(),
                    &format!("{select}; DELETE FROM {table}"),
                    true,
                    Arc::default(),
                )
                .await
                .unwrap();
            assert!(read_only.error.is_some() && read_only.results.is_empty());
        }
        if driver == Driver::Sqlserver {
            let mut session =
                NetworkSession::open(target.clone(), credentials(), false, Arc::default())
                    .await
                    .unwrap()
                    .unwrap();
            let mut batches = Vec::new();
            let result = session
                .execute_with_batches(
                    "SELECT TOP (129) object_id AS ID FROM sys.all_objects;
                     SELECT CAST(1 AS int) AS SINGLE_ROW",
                    Arc::default(),
                    &mut |index, _, range| batches.push((index, range)),
                )
                .await
                .unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
            assert_eq!(batches, [(0, 0..128), (0, 128..129), (1, 0..1)]);
            let script = format!(
                "SET NOCOUNT OFF;
                 INSERT INTO {table} VALUES (7, 7, 1);
                 SELECT AMOUNT AS EMPTY_AMOUNT FROM {table} WHERE ID = 8;
                 UPDATE {table} SET AMOUNT = 2 WHERE ID = 8;
                 SET NOCOUNT ON;
                 UPDATE {table} SET AMOUNT = 3 WHERE ID = 7;
                 SELECT AMOUNT FROM {table} WHERE ID = 7;
                 SET NOCOUNT OFF;
                 DELETE FROM {table} WHERE ID = 7;
                 THROW 50000, 'dbspoke fixture', 1;"
            );
            let result = session.execute(&script, Arc::default()).await.unwrap();
            assert!(result.error.is_some());
            assert_eq!(
                result.results.len(),
                5,
                "{}",
                serde_json::to_value(&result.results).unwrap()
            );
            assert_eq!(result.results[0].affected, Some(1));
            assert_eq!(result.results[1].columns, ["EMPTY_AMOUNT"]);
            assert!(result.results[1].rows.is_empty());
            assert_eq!(result.results[1].affected, None);
            assert_eq!(result.results[2].affected, Some(0));
            assert_eq!(result.results[3].rows[0][0].display(), "3.000");
            assert_eq!(result.results[4].affected, Some(1));
            let result = session
                .execute("SELECT 1 AS READY", Arc::default())
                .await
                .unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
            assert_eq!(result.results[0].columns, ["READY"]);
            session.close().await.unwrap();
        }
        if driver == Driver::Firebird {
            let block =
                format!("EXECUTE BLOCK AS BEGIN INSERT INTO {table} VALUES (9, 9, 1.125); END");
            let query = format!("SELECT AMOUNT FROM {table} WHERE ID = 9");
            let script = format!("SET TERM ^ ;\n{block}^\nSET TERM ; ^\n{query};");
            let cursor = script[..script.find("INSERT").unwrap()]
                .encode_utf16()
                .count();
            assert_eq!(
                dbspoke_core::firebird_current_statement(&script, cursor).unwrap(),
                block
            );
            let result = target
                .execute(credentials(), &script, false, Arc::default())
                .await
                .unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
            assert_eq!(result.results.len(), 2);
            assert_eq!(result.results[1].rows[0][0].display(), "1.125");
            let cleanup = format!("DELETE FROM {table} WHERE ID = 9");
            let result = target
                .execute(credentials(), &cleanup, false, Arc::default())
                .await
                .unwrap();
            assert_eq!(result.results[0].affected, Some(1));
        }
        let page = target
            .browse(credentials(), schema, &table, 0, false)
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        assert_eq!(page["editable"], true);
        assert_eq!(page["columns"][0]["primaryKey"], true);
        assert_eq!(page["columns"][1]["primaryKey"], true);
        assert_eq!(page["columns"][2]["name"], "AMOUNT");
        assert!(
            target
                .schema_objects(credentials(), Some(schema))
                .await
                .unwrap()
                .iter()
                .any(|item| item.name == table)
        );
        assert!(
            target
                .indexes(credentials(), schema, &table)
                .await
                .unwrap()
                .iter()
                .any(|index| index.primary_key)
        );

        let mut editor = NetworkSession::open(target.clone(), credentials(), false, Arc::default())
            .await
            .unwrap()
            .unwrap();
        let insert = format!("INSERT INTO {table} VALUES (1, 1, 900719925474099.101)");
        for (end, expected_rows) in [("ROLLBACK", 0), ("COMMIT", 1)] {
            for sql in [begin, &insert, end] {
                let result = editor.execute(sql, Arc::default()).await.unwrap();
                assert!(result.error.is_none(), "{sql}: {:?}", result.error);
                assert_eq!(editor.in_transaction(), sql != end);
            }
            assert_eq!(
                run(&select).await.unwrap().results[0].rows.len(),
                expected_rows
            );
        }
        editor.close().await.unwrap();
        let page = target
            .browse(credentials(), schema, &table, 0, false)
            .await
            .unwrap();
        let page = serde_json::to_value(page).unwrap();
        assert_eq!(page["rows"][0][2]["value"], "900719925474099.101");
        let update = || {
            serde_json::from_value::<Change>(json!({
                "kind": "update", "original": page["rows"][0],
                "values": [{"column": 2, "value": {"type": "decimal", "value": "900719925474099.102"}}]
            }))
            .unwrap()
        };
        let columns = ["ID".into(), "SEQ".into(), "AMOUNT".into()];
        assert_eq!(
            apply_network_changes(&profile, schema, &table, &columns, vec![update()])
                .await
                .unwrap(),
            1
        );
        assert!(
            apply_network_changes(&profile, schema, &table, &columns, vec![update()])
                .await
                .is_err()
        );
        let result = run(&select).await.unwrap();
        assert_eq!(
            result.results[0].rows[0][0].display(),
            "900719925474099.102"
        );
        let next = target
            .browse(credentials(), schema, &table, 100, false)
            .await
            .unwrap();
        assert_eq!(serde_json::to_value(next).unwrap()["rows"], json!([]));
        let forbidden = format!("INSERT INTO {table} VALUES (1, 2, 0)");
        let denied = target
            .execute(credentials(), &forbidden, true, Arc::default())
            .await;
        assert!(denied.is_err() || denied.unwrap().error.is_some());
        assert_eq!(run(&select).await.unwrap().results[0].rows.len(), 1);
        if matches!(
            driver,
            Driver::Firebird | Driver::Sqlserver | Driver::Dameng
        ) {
            let label = if driver == Driver::Sqlserver {
                "SQL Server"
            } else if driver == Driver::Dameng {
                "达梦"
            } else {
                "Firebird"
            };
            let scope = ObjectGrant {
                schema: Some(schema.into()),
                name: table.clone(),
                fields: vec!["ID".into(), "AMOUNT".into()],
                query: true,
            };
            let no_primary_key = format!("{table}_NO_PK");
            let create_no_primary_key =
                format!("CREATE TABLE {no_primary_key} (ID INT, NOTE VARCHAR(20))");
            let result = target
                .execute(credentials(), &create_no_primary_key, false, Arc::default())
                .await
                .unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
            let no_primary_key_scope = ObjectGrant {
                schema: Some(schema.into()),
                name: no_primary_key.clone(),
                fields: vec!["ID".into()],
                query: true,
            };
            assert!(
                store
                    .pair_agent_with_binding(
                        format!("{label} query without primary key"),
                        profile.id.clone(),
                        vec![no_primary_key_scope],
                        true,
                    )
                    .await
                    .is_err()
            );
            let drop_no_primary_key = format!("DROP TABLE {no_primary_key}");
            let result = target
                .execute(credentials(), &drop_no_primary_key, false, Arc::default())
                .await
                .unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
            assert!(
                store
                    .pair_agent(
                        format!("Unconfirmed {label} query"),
                        profile.id.clone(),
                        vec![scope.clone()]
                    )
                    .await
                    .is_err()
            );
            let pairing = store
                .pair_agent_with_binding(
                    format!("{label} read-only query"),
                    profile.id.clone(),
                    vec![scope],
                    true,
                )
                .await
                .unwrap();
            let grant_id = pairing.grant.id;
            let agent = Session::new(store.clone(), grant_id.clone(), pairing.token.into());
            let request = RecordsRequest {
                connection: profile.id.clone(),
                schema: Some(schema.into()),
                object: table.clone(),
                fields: vec!["AMOUNT".into()],
                equals: vec![dbspoke_core::agent::Equality {
                    field: "ID".into(),
                    value: dbspoke_core::agent::FilterValue::Integer("1".into()),
                }],
                sort: vec![dbspoke_core::agent::Sort {
                    field: "ID".into(),
                    descending: false,
                }],
                limit: Some(1),
                cursor: None,
            };
            let page = agent.read(&request, 0).await.unwrap();
            assert_eq!(page.rows.len(), 1);
            assert!(
                matches!(&page.rows[0][0], dbspoke_core::Cell::Decimal(value) if value == "900719925474099.102")
            );
            let mut denied_request = request.clone();
            denied_request.fields = vec!["SECRET".into()];
            assert!(agent.read(&denied_request, 0).await.is_err());
            store.revoke_agent(&grant_id).unwrap();
            assert!(agent.read(&request, 0).await.is_err());
        }
        if driver == Driver::Dameng {
            let result = run(&add_generated).await.unwrap();
            assert!(result.error.is_none(), "{:?}", result.error);
            let page = target
                .browse(credentials(), schema, &table, 0, false)
                .await
                .unwrap();
            let page = serde_json::to_value(page).unwrap();
            assert_eq!(page["editable"], true);
            let generated = page["columns"]
                .as_array()
                .unwrap()
                .iter()
                .find(|field| field["name"] == "DOUBLED")
                .unwrap();
            assert_eq!(generated["writable"], false);
        }
    };
    let result = std::panic::AssertUnwindSafe(outcome).catch_unwind().await;
    let cleanup = format!("DROP TABLE {table}");
    let cleanup = run(&cleanup).await;
    store.delete(&saved.id).unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
    assert!(cleanup.unwrap().error.is_none());
}

async fn verify_agent_structure(
    store: &Store,
    connection: &str,
    schema: &str,
    table: &str,
    field: &str,
) {
    let scope = |query| ObjectGrant {
        schema: Some(schema.into()),
        name: table.into(),
        fields: vec![field.into()],
        query,
    };
    assert!(
        store
            .pair_agent("Query fixture".into(), connection.into(), vec![scope(true)])
            .await
            .is_err()
    );
    let by_name = store
        .get(connection)
        .unwrap()
        .adapter()
        .agent_structure_by_name;
    if by_name {
        assert!(
            store
                .pair_agent(
                    "Unconfirmed structure".into(),
                    connection.into(),
                    vec![scope(false)]
                )
                .await
                .is_err()
        );
    }
    let pairing = store
        .pair_agent_with_binding(
            "Structure fixture".into(),
            connection.into(),
            vec![scope(false)],
            by_name,
        )
        .await
        .unwrap();
    let id = pairing.grant.id;
    let agent = Session::new(store.clone(), id.clone(), pairing.token.into());
    let objects = agent.objects(connection).await.unwrap();
    assert_eq!(objects.len(), 1);
    assert_eq!(objects[0].schema.as_deref(), Some(schema));
    assert_eq!(objects[0].name, table);
    let columns = agent
        .describe(connection, Some(schema), table)
        .await
        .unwrap();
    assert_eq!(columns.len(), 1);
    assert_eq!(columns[0].name, field);
    assert!(
        agent
            .describe(connection, Some(schema), "other_fixture_table")
            .await
            .is_err()
    );
    let request = RecordsRequest {
        connection: connection.into(),
        schema: Some(schema.into()),
        object: table.into(),
        fields: vec![field.into()],
        equals: vec![],
        sort: vec![],
        limit: Some(1),
        cursor: None,
    };
    assert!(agent.read(&request, 0).await.is_err());
    store.revoke_agent(&id).unwrap();
    assert!(agent.objects(connection).await.is_err());
}

#[tokio::test]
#[ignore = "requires the built SQLI worker and an independent GBase 8s database with logging"]
async fn gbase8s_uses_native_sql_workbench() {
    let dsn = std::env::var("DBSPOKE_TEST_GBASE8S_DSN").unwrap();
    let password = Zeroizing::new(std::env::var("DBSPOKE_TEST_GBASE8S_PASSWORD").unwrap());
    let target = parse_network_dsn(&dsn, Some(Driver::Gbase8s))
        .unwrap()
        .target;
    let credentials = || NetworkCredentials::from_password(&password);
    let stop = Arc::new(AtomicBool::new(false));
    let fixture = tempfile::tempdir().unwrap();
    let store = Store::open(fixture.path().join("workspace.sqlite3")).unwrap();
    support::allow_query_grants(&store);
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "GBase 8s fixture".into(),
                read_only: false,
                target: target.clone(),
                password: Some(password.to_string()),
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let schema = target.user.as_str();
    let table = format!(
        "dbspoke_{}",
        &uuid::Uuid::new_v4().simple().to_string()[..12]
    );
    let mut editor = NetworkSession::open(target.clone(), credentials(), false, stop.clone())
        .await
        .unwrap()
        .unwrap();
    for sql in [
        format!("CREATE TABLE {table}(id INTEGER PRIMARY KEY, note VARCHAR(1024)) LOCK MODE ROW"),
        format!("INSERT INTO {table} VALUES(1, 'start')"),
    ] {
        let output = editor.execute(&sql, stop.clone()).await.unwrap();
        assert!(output.error.is_none(), "{sql}: {:?}", output.error);
    }
    let script = format!(
        "BEGIN /* transaction */ WORK; UPDATE {table} SET note='discard;change' WHERE id=1;
         SELECT note FROM {table}; SELECT FIRST 275 a.tabid FROM systables a, systables b;
         SELECT missing_column FROM {table}; COMMIT WORK;"
    );
    let mut streamed = [0; 4];
    let failed = editor
        .execute_with_batches(&script, stop.clone(), &mut |index, _, range| {
            assert_eq!(streamed[index], range.start);
            assert!(range.len() <= 128);
            streamed[index] = range.end;
        })
        .await
        .unwrap();
    assert_eq!(failed.completed_statements, Some(4), "{:?}", failed.error);
    assert!(failed.error.is_some());
    assert_eq!(failed.stopped_at_statement, Some(5));
    assert_eq!(failed.results.len(), 4);
    assert_eq!(failed.results[2].rows[0][0].display(), "discard;change");
    assert_eq!(failed.results[3].rows.len(), 275);
    assert_eq!(streamed, [0, 0, 1, 275]);
    assert!(editor.in_transaction());
    let rolled_back = editor
        .execute("ROLLBACK WORK;", stop.clone())
        .await
        .unwrap();
    assert!(rolled_back.error.is_none(), "{:?}", rolled_back.error);
    assert!(!editor.in_transaction());
    assert!(
        target
            .schemas(credentials())
            .await
            .unwrap()
            .contains(&target.user)
    );
    assert!(
        target
            .objects(credentials())
            .await
            .unwrap()
            .iter()
            .any(|item| item.name == table)
    );
    assert!(
        target
            .indexes(credentials(), schema, &table)
            .await
            .unwrap()
            .iter()
            .any(|index| index.primary_key)
    );
    let page = target
        .browse(credentials(), schema, &table, 0, false)
        .await
        .unwrap();
    let page = serde_json::to_value(page).unwrap();
    assert_eq!(page["editable"], true);
    assert_eq!(page["rows"][0][1]["value"], "start");
    let edited = "edited".repeat(60);
    let change: Change =
        serde_json::from_value(json!({"kind":"update", "original":page["rows"][0],
        "values":[{"column":1,"value":{"type":"text","value":edited}}]}))
        .unwrap();
    assert_eq!(
        apply_network_changes(
            &profile,
            schema,
            &table,
            &["id".into(), "note".into()],
            vec![change]
        )
        .await
        .unwrap(),
        1
    );
    let changed = target
        .browse(credentials(), schema, &table, 0, false)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(changed).unwrap()["rows"][0][1]["value"],
        edited
    );
    let inserted = editor
        .execute(
            &format!("INSERT INTO {table} VALUES(2, 'second')"),
            stop.clone(),
        )
        .await
        .unwrap();
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    let query_scope = ObjectGrant {
        schema: Some(schema.into()),
        name: table.clone(),
        fields: vec!["id".into(), "note".into()],
        query: true,
    };
    assert!(
        store
            .pair_agent(
                "Unconfirmed GBase query".into(),
                profile.id.clone(),
                vec![query_scope.clone()]
            )
            .await
            .is_err()
    );
    let pairing = store
        .pair_agent_with_binding(
            "GBase read-only query".into(),
            profile.id.clone(),
            vec![query_scope],
            true,
        )
        .await
        .unwrap();
    let grant_id = pairing.grant.id;
    let agent = Session::new(store.clone(), grant_id.clone(), pairing.token.into());
    let request = RecordsRequest {
        connection: profile.id.clone(),
        schema: Some(schema.into()),
        object: table.clone(),
        fields: vec!["note".into()],
        equals: vec![],
        sort: vec![dbspoke_core::agent::Sort {
            field: "id".into(),
            descending: false,
        }],
        limit: Some(1),
        cursor: None,
    };
    let first = agent.read(&request, 0).await.unwrap();
    assert!(first.has_more);
    assert_eq!(first.rows.len(), 1);
    assert!(matches!(
        &first.rows[0][0],
        dbspoke_core::Cell::Text(value) if value == &edited
    ));
    let second = agent.read(&request, 1).await.unwrap();
    assert!(!second.has_more);
    assert!(matches!(
        &second.rows[0][0],
        dbspoke_core::Cell::Text(value) if value == "second"
    ));
    let mut filtered_request = request.clone();
    filtered_request.equals = vec![dbspoke_core::agent::Equality {
        field: "id".into(),
        value: dbspoke_core::agent::FilterValue::Integer("2".into()),
    }];
    let filtered = agent.read(&filtered_request, 0).await.unwrap();
    assert_eq!(filtered.rows.len(), 1);
    assert!(matches!(
        &filtered.rows[0][0],
        dbspoke_core::Cell::Text(value) if value == "second"
    ));
    let mut denied_request = request.clone();
    denied_request.fields = vec!["secret".into()];
    assert!(agent.read(&denied_request, 0).await.is_err());
    store.revoke_agent(&grant_id).unwrap();
    assert!(agent.read(&request, 0).await.is_err());
    let read_only = target
        .execute(
            credentials(),
            "SELECT 1 FROM systables WHERE tabid = -1",
            true,
            stop.clone(),
        )
        .await
        .unwrap();
    assert!(read_only.error.is_none(), "{:?}", read_only.error);
    assert!(read_only.results[0].rows.is_empty());
    verify_agent_structure(&store, &profile.id, schema, &table, "id").await;
    let drop = editor
        .execute(&format!("DROP TABLE {table}"), stop)
        .await
        .unwrap();
    assert!(drop.error.is_none(), "{:?}", drop.error);
    store.delete(&profile.id).unwrap();
}

#[tokio::test]
#[ignore = "requires a Mosquitto TLS fixture with a password and topic ACL"]
async fn mqtt_authenticates_with_tls_and_samples_allowed_topics() {
    let password = Zeroizing::new(std::env::var("DBSPOKE_TEST_MQTT_PASSWORD").unwrap());
    let endpoint = std::env::var("DBSPOKE_TEST_MQTT_ENDPOINT").unwrap();
    let topic = format!("dbspoke/allowed/{}", uuid::Uuid::new_v4());
    let target = Target {
        engine: SearchEngine::Mqtt,
        endpoint,
        namespace: topic.clone(),
        database: String::new(),
        user: "dbspoke".into(),
        ca_file: Some(std::env::var_os("DBSPOKE_TEST_TLS_CA").unwrap().into()),
    };
    let open = |target: &Target, password, read_only| {
        SearchClient::new(target, password, read_only).unwrap()
    };
    let writer = open(&target, password.clone(), false);
    writer.test().await.unwrap();
    assert!(
        open(
            &target,
            Zeroizing::new("invalid-fixture-password".into()),
            false
        )
        .test()
        .await
        .is_err()
    );
    let mut anonymous = target.clone();
    anonymous.user.clear();
    assert!(
        open(&anonymous, Zeroizing::default(), false)
            .test()
            .await
            .is_err()
    );
    let mut untrusted = target.clone();
    untrusted.ca_file = None;
    assert!(
        open(&untrusted, password.clone(), false)
            .test()
            .await
            .is_err()
    );
    let mut wrong_name = target.clone();
    wrong_name.endpoint = wrong_name.endpoint.replace("127.0.0.1", "localhost");
    assert_ne!(wrong_name.endpoint, target.endpoint);
    assert!(
        open(&wrong_name, password.clone(), false)
            .test()
            .await
            .is_err()
    );

    let publish = |payload| Some(json!({"topic":topic,"payload":payload,"retain":true}));
    let section = "订阅主题";
    let payload = json!({"encoding":"hex","value":"ff0061"});
    let denied = topic.replace("/allowed/", "/denied/");
    let result = writer
        .edit_sync_document(
            section,
            None,
            Some(json!({"topic":denied,"payload":payload,"retain":true})),
        )
        .await;
    assert!(
        matches!(result, Err(dbspoke_core::Error::Invalid(message)) if message.contains("拒绝向该主题发布"))
    );
    writer
        .edit_sync_document(section, None, publish(payload.clone()))
        .await
        .unwrap();
    let query = |text: &str| Search {
        text: text.into(),
        filter: None,
        fields: None,
        offset: 0,
        limit: 1,
    };
    let reader = open(&target, password, true);
    let sample = reader.search(section, query("dbspoke/allowed/+")).await;
    writer
        .edit_sync_document(
            section,
            None,
            publish(json!({"encoding":"utf8","value":""})),
        )
        .await
        .unwrap();
    let sample = sample.unwrap();
    assert_eq!(sample.hits.len(), 1);
    assert_eq!(sample.hits[0]["topic"], topic);
    assert_eq!(sample.hits[0]["payload"], payload);
    assert_eq!(sample.hits[0]["retain"], true);
    assert!(
        reader
            .edit_sync_document(section, None, publish(payload))
            .await
            .is_err()
    );
    assert!(
        reader
            .search(section, query(""))
            .await
            .unwrap()
            .hits
            .is_empty()
    );
}

#[tokio::test]
async fn mqtt_browsing_does_not_subscribe_to_default_topic() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let target = Target {
        engine: SearchEngine::Mqtt,
        endpoint: format!("mqtt://{}", listener.local_addr().unwrap()),
        namespace: "site/+".into(),
        database: String::new(),
        user: String::new(),
        ca_file: None,
    };
    let reader = SearchClient::new(&target, Zeroizing::default(), true).unwrap();
    let result = reader.documents("订阅主题", 0, 50).await;
    assert!(matches!(result, Err(error) if error.to_string().contains("请通过取样读取 MQTT 消息")));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn mqtt_publish_with_unconfirmed_outcome_sends_once() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    async fn packet(stream: &mut TcpStream, kind: u8) -> Vec<u8> {
        assert_eq!(stream.read_u8().await.unwrap() >> 4, kind);
        let length = stream.read_u8().await.unwrap();
        assert!(length < 128, "fixture packets fit in a one-byte length");
        let mut body = vec![0; usize::from(length)];
        stream.read_exact(&mut body).await.unwrap();
        body
    }

    for legacy in [false, true] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Target {
            engine: SearchEngine::Mqtt,
            endpoint: format!("mqtt://{}", listener.local_addr().unwrap()),
            namespace: String::new(),
            database: String::new(),
            user: String::new(),
            ca_file: None,
        };
        let server = async {
            let (mut stream, _) = listener.accept().await.unwrap();
            assert_eq!(packet(&mut stream, 1).await[6], 5);
            if legacy {
                stream.write_all(&[0x20, 2, 0, 1]).await.unwrap();
                stream.shutdown().await.unwrap();
                (stream, _) = listener.accept().await.unwrap();
                assert_eq!(packet(&mut stream, 1).await[6], 4);
                stream.write_all(&[0x20, 2, 0, 0]).await.unwrap();
            } else {
                stream.write_all(&[0x20, 3, 0, 0, 0]).await.unwrap();
            }
            let publish = packet(&mut stream, 3).await;
            assert!(publish.ends_with(b"single-send"));
            if legacy {
                let topic_len = usize::from(u16::from_be_bytes([publish[0], publish[1]]));
                let packet_id = &publish[2 + topic_len..4 + topic_len];
                stream
                    .write_all(&[0x40, 2, packet_id[0], packet_id[1]])
                    .await
                    .unwrap();
            }
            stream.shutdown().await.unwrap();
            assert_eq!(
                stream.read_u8().await.unwrap_err().kind(),
                std::io::ErrorKind::UnexpectedEof
            );
            assert!(
                tokio::time::timeout(Duration::from_millis(250), listener.accept())
                    .await
                    .is_err()
            );
        };
        let client = SearchClient::new(&target, Zeroizing::default(), false).unwrap();
        let write = client.edit_sync_document(
            "订阅主题",
            None,
            Some(
                json!({"topic":"dbspoke/test","payload":{"encoding":"utf8","value":"single-send"}}),
            ),
        );
        let (result, ()) = tokio::time::timeout(Duration::from_secs(12), async {
            tokio::join!(write, server)
        })
        .await
        .unwrap();
        assert!(
            matches!(result, Err(dbspoke_core::Error::SearchWriteUnknown)),
            "{result:?}"
        );
    }
}

#[tokio::test]
#[ignore = "requires a local plaintext Mosquitto fixture allowing retained publishing"]
async fn mqtt_broker_accepts_publish_when_ack_is_lost() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    async fn relay_packet(input: &mut TcpStream, output: Option<&mut TcpStream>, kind: u8) {
        let header = input.read_u8().await.unwrap();
        assert_eq!(header >> 4, kind);
        let length = input.read_u8().await.unwrap();
        assert!(
            length < 128,
            "fixture packets must fit in a one-byte length"
        );
        let mut packet = vec![0; 2 + usize::from(length)];
        packet[..2].copy_from_slice(&[header, length]);
        input.read_exact(&mut packet[2..]).await.unwrap();
        if let Some(output) = output {
            output.write_all(&packet).await.unwrap();
        }
    }

    let broker = std::env::var("DBSPOKE_TEST_MQTT_ACK_BROKER").unwrap();
    let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let topic = format!("dbspoke/ack-loss/{}", uuid::Uuid::new_v4());
    let mut target = Target {
        engine: SearchEngine::Mqtt,
        endpoint: format!("mqtt://{}", proxy.local_addr().unwrap()),
        namespace: topic.clone(),
        database: String::new(),
        user: String::new(),
        ca_file: None,
    };
    let writer = SearchClient::new(&target, Zeroizing::default(), false).unwrap();
    target.endpoint = format!("mqtt://{broker}");
    let direct = SearchClient::new(&target, Zeroizing::default(), false).unwrap();
    let payload = json!({"encoding":"utf8","value":"accepted-before-ack-loss"});
    let record = |payload| Some(json!({"topic":topic,"payload":payload,"retain":true}));
    let section = "订阅主题";
    let relay = async {
        let (mut client, _) = proxy.accept().await.unwrap();
        let mut upstream = TcpStream::connect(&broker).await.unwrap();
        relay_packet(&mut client, Some(&mut upstream), 1).await;
        relay_packet(&mut upstream, Some(&mut client), 2).await;
        relay_packet(&mut client, Some(&mut upstream), 3).await;
        relay_packet(&mut upstream, None, 4).await;
        client.shutdown().await.unwrap();
        assert_eq!(client.read(&mut [0; 1]).await.unwrap(), 0);
        assert!(
            tokio::time::timeout(Duration::from_millis(250), proxy.accept())
                .await
                .is_err()
        );
    };
    let (result, ()) = tokio::time::timeout(Duration::from_secs(12), async {
        tokio::join!(
            writer.edit_sync_document(section, None, record(payload.clone())),
            relay
        )
    })
    .await
    .unwrap();
    let samples = direct
        .search(
            section,
            Search {
                text: topic.clone(),
                filter: None,
                fields: None,
                offset: 0,
                limit: 1,
            },
        )
        .await;
    direct
        .edit_sync_document(section, None, record(json!({"encoding":"utf8","value":""})))
        .await
        .unwrap();
    assert!(
        matches!(result, Err(dbspoke_core::Error::SearchWriteUnknown)),
        "{result:?}"
    );
    let samples = samples.unwrap();
    assert_eq!(samples.hits.len(), 1);
    assert_eq!(samples.hits[0]["topic"], topic);
    assert_eq!(samples.hits[0]["payload"], payload);
    assert_eq!(samples.hits[0]["retain"], true);
}

async fn kafka_publish_and_sample(kafka: &SearchClient) {
    let payload = json!({"encoding":"hex","value":"ff0061"});
    let query = |text: &str, filter| Search {
        text: text.into(),
        filter,
        fields: None,
        offset: 0,
        limit: 20,
    };
    let topic = std::env::var("DBSPOKE_TEST_KAFKA_TOPIC").unwrap();
    let partitions = kafka.search(&topic, query("", None)).await.unwrap();
    assert_eq!(partitions.hits.len(), 2);
    let key = json!({"encoding":"utf8","value":uuid::Uuid::new_v4().to_string()});
    kafka
        .edit_sync_document(
            &topic,
            None,
            Some(json!({"partition":1,"key":key,"payload":payload})),
        )
        .await
        .unwrap();
    let messages = kafka.search(&topic, query("1", None)).await.unwrap();
    assert!(
        messages
            .hits
            .iter()
            .any(|row| row["key"] == key && row["payload"] == payload)
    );
}

#[tokio::test]
#[ignore = "requires independent Kafka, RabbitMQ and MQTT fixtures"]
async fn message_adapters_publish_and_sample() {
    let kafka =
        dbspoke_core::meilisearch::import_uri("kafka://127.0.0.1:39092", SearchEngine::Kafka)
            .unwrap()
            .target;
    let kafka = SearchClient::new(&kafka, Zeroizing::default(), false).unwrap();
    kafka_publish_and_sample(&kafka).await;
    let payload = json!({"encoding":"hex","value":"ff0061"});
    let query = |text: &str, filter| Search {
        text: text.into(),
        filter,
        fields: None,
        offset: 0,
        limit: 20,
    };

    let mqtt = Target {
        engine: SearchEngine::Mqtt,
        endpoint: "mqtt://127.0.0.1:31883".into(),
        namespace: String::new(),
        database: String::new(),
        user: String::new(),
        ca_file: None,
    };
    let mqtt = SearchClient::new(&mqtt, Zeroizing::default(), false).unwrap();
    let topic = format!("dbspoke/fixture/{}", uuid::Uuid::new_v4());
    let publish = |payload, retain| {
        mqtt.edit_sync_document(
            "订阅主题",
            None,
            Some(json!({"topic":topic,"payload":payload,"retain":retain})),
        )
    };
    publish(payload.clone(), true).await.unwrap();
    let messages = mqtt.search("订阅主题", query(&topic, None)).await;
    publish(json!({"encoding":"utf8","value":""}), true)
        .await
        .unwrap();
    let messages = messages.unwrap();
    assert_eq!(messages.hits.len(), 1);
    assert_eq!(messages.hits[0]["payload"], payload);
    assert_eq!(messages.hits[0]["retain"], true);

    let rabbit = Target {
        engine: SearchEngine::Rabbitmq,
        endpoint: "http://127.0.0.1:35672".into(),
        namespace: "/".into(),
        database: String::new(),
        user: "dbspoke".into(),
        ca_file: None,
    };
    let password = Zeroizing::new(std::env::var("DBSPOKE_TEST_RABBITMQ_PASSWORD").unwrap());
    let reader = SearchClient::new(&rabbit, password.clone(), true).unwrap();
    let writer = SearchClient::new(&rabbit, password, false).unwrap();
    let queue = std::env::var("DBSPOKE_TEST_RABBITMQ_QUEUE").unwrap();
    let record = json!({"exchange":"","routingKey":queue,"payload":payload});
    assert!(
        reader
            .edit_sync_document("交换机", None, Some(record.clone()))
            .await
            .is_err()
    );
    let sample = || query(&queue, Some(json!("sample")));
    assert!(reader.search("队列", sample()).await.is_err());
    writer
        .edit_sync_document("交换机", None, Some(record))
        .await
        .unwrap();
    let queues = reader.search("队列", query(&queue, None)).await.unwrap();
    assert!(queues.hits.iter().any(|row| row["name"] == queue));
    for redelivered in [false, true] {
        let messages = writer.search("队列", sample()).await.unwrap();
        assert!(!messages.hits.is_empty());
        let row = messages.hits.last().unwrap();
        assert_eq!(row["payload"], "/wBh");
        assert_eq!(row["payload_encoding"], "base64");
        assert_eq!(row["redelivered"], redelivered);
    }
}

#[tokio::test]
#[ignore = "requires the Go worker and a fresh two-queue RocketMQ cluster Proxy topic"]
async fn rocketmq_cluster_proxy_preserves_connection_and_samples_at_offset() {
    check_rocketmq_receipt(std::env::var("DBSPOKE_TEST_ROCKETMQ_PROXY").unwrap()).await;
}

#[tokio::test]
#[ignore = "requires the Go worker and a fresh two-queue RocketMQ direct topic"]
async fn rocketmq_direct_preserves_connection_and_samples_at_offset() {
    check_rocketmq_receipt(String::new()).await;
}

async fn check_rocketmq_receipt(proxy: String) {
    let endpoint = std::env::var("DBSPOKE_TEST_ROCKETMQ_ENDPOINT").unwrap();
    let topic = std::env::var("DBSPOKE_TEST_ROCKETMQ_TOPIC").unwrap();
    let route = if proxy.is_empty() { "direct" } else { "proxy" };
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    let profile = store
        .save_search(
            None,
            SearchInput {
                name: format!("RocketMQ {route}"),
                target: Target {
                    engine: SearchEngine::Rocketmq,
                    endpoint: endpoint.clone(),
                    database: proxy.clone(),
                    namespace: format!("dbspoke_{route}_inspect"),
                    user: String::new(),
                    ca_file: None,
                },
                api_key: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    drop(store);
    let profile = Store::open(path).unwrap().get(&profile.id).unwrap();
    let target = profile.meilisearch.as_ref().unwrap();
    assert_eq!(target.endpoint, endpoint);
    assert_eq!(target.database, proxy);
    let client = SearchClient::from_profile(&profile, false).unwrap();
    client.test().await.unwrap();
    let catalog = client.catalog().await.unwrap();
    assert!(catalog.iter().any(|entry| entry.uid == topic));
    let sample = |queue: &str, offset: Option<&str>| Search {
        text: queue.into(),
        filter: offset.map(|offset| json!(offset)),
        fields: None,
        offset: 0,
        limit: 20,
    };
    let queues = client.search(&topic, sample("", None)).await.unwrap();
    assert_eq!(queues.hits.len(), 2);
    let key = uuid::Uuid::new_v4().to_string();
    let message = json!({"key":key,"tag":route,"payload":{"encoding":"hex","value":"ff0061"}});
    let read_only = SearchClient::from_profile(&profile, true).unwrap();
    let error = read_only
        .edit_sync_document(&topic, None, Some(message.clone()))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("可写连接"));
    let missing = format!("dbspoke_absent_{}", uuid::Uuid::new_v4().simple());
    let error = client
        .edit_sync_document(&missing, None, Some(message.clone()))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("无法读取主题"));
    assert!(
        !client
            .catalog()
            .await
            .unwrap()
            .iter()
            .any(|entry| entry.uid == missing)
    );
    let receipt = client
        .message_publish(&topic, None, Some(message))
        .await
        .unwrap();
    let receipt = serde_json::to_value(receipt).unwrap();
    let mut matching = Vec::new();
    for entry in queues.hits {
        let queue = entry["queue"].as_str().unwrap();
        let page = client
            .search(&topic, sample(queue, Some("0")))
            .await
            .unwrap();
        matching.extend(page.hits.into_iter().filter(|row| row["key"] == key));
    }
    assert_eq!(matching.len(), 1);
    assert!(
        receipt["messageId"]
            .as_str()
            .is_some_and(|id| !id.is_empty())
    );
    if proxy.is_empty() {
        // 直连 SDK 不能区分首条消息偏移 0 和解析错误。只保留服务端消息 ID。
        assert!(receipt["queue"].is_null() && receipt["offset"].is_null());
    } else {
        assert_eq!(receipt["queue"], matching[0]["queue"]);
        assert_eq!(receipt["offset"], matching[0]["offset"]);
    }
    assert_eq!(matching[0]["offset"], "0");
    assert_eq!(matching[0]["tag"], route);
    assert_eq!(
        matching[0]["payload"],
        json!({"encoding":"hex","value":"ff0061"})
    );
}

#[tokio::test]
#[ignore = "requires the Go worker and independent Pulsar and RocketMQ topics"]
async fn message_workers_share_connection_publish_and_sample() {
    let mut failures = Vec::new();
    for (engine, endpoint, database, namespace, topic_env, queue_field, start, tag) in [
        (
            SearchEngine::Pulsar,
            "pulsar://127.0.0.1:6650",
            "http://127.0.0.1:38080",
            "public/default",
            "DBSPOKE_TEST_PULSAR_TOPIC",
            "partition",
            "earliest",
            None,
        ),
        (
            SearchEngine::Rocketmq,
            "rocketmq://127.0.0.1:9876",
            "",
            "dbspoke-batch-inspect",
            "DBSPOKE_TEST_ROCKETMQ_TOPIC",
            "queue",
            "0",
            Some("batch"),
        ),
    ] {
        let topic = match std::env::var(topic_env) {
            Ok(topic) => topic,
            Err(error) => {
                failures.push(format!("{engine:?}: missing {topic_env}: {error}"));
                continue;
            }
        };
        let endpoint = if engine == SearchEngine::Rocketmq {
            std::env::var("DBSPOKE_TEST_ROCKETMQ_ENDPOINT").unwrap_or_else(|_| endpoint.into())
        } else {
            endpoint.into()
        };
        let result: dbspoke_core::Result<()> = async {
            let target = Target {
                engine,
                endpoint,
                database: database.into(),
                namespace: namespace.into(),
                user: String::new(),
                ca_file: None,
            };
            let client = SearchClient::new(&target, Zeroizing::default(), false)?;
            client.test().await?;
            if !client
                .catalog()
                .await?
                .iter()
                .any(|entry| entry.uid == topic)
            {
                return Err(dbspoke_core::Error::Invalid(format!(
                    "topic {topic} is absent from the catalog"
                )));
            }
            let search = |text: &str, filter: Option<Value>| Search {
                text: text.into(),
                filter,
                fields: None,
                offset: 0,
                limit: 20,
            };
            let queues = client.search(&topic, search("", None)).await?;
            if queues.hits.len() != 2 {
                return Err(dbspoke_core::Error::Invalid(format!(
                    "expected two queues, got {}",
                    queues.hits.len()
                )));
            }
            let key = uuid::Uuid::new_v4().to_string();
            if engine == SearchEngine::Rocketmq {
                let missing = format!("dbspoke_absent_{}", uuid::Uuid::new_v4().simple());
                let error = client
                    .edit_sync_document(
                        &missing,
                        None,
                        Some(json!({"payload":{"encoding":"hex","value":"ff0061"}})),
                    )
                    .await
                    .unwrap_err();
                if !error.to_string().contains("无法读取主题") {
                    return Err(dbspoke_core::Error::Invalid(format!(
                        "unexpected missing-topic error: {error}"
                    )));
                }
                if client
                    .catalog()
                    .await?
                    .iter()
                    .any(|entry| entry.uid == missing)
                {
                    return Err(dbspoke_core::Error::Invalid(
                        "a missing RocketMQ topic appeared in the catalog".into(),
                    ));
                }
            }
            client
            .edit_sync_document(
                &topic,
                None,
                Some(
                    json!({"key": key, "tag": tag, "payload":{"encoding":"hex","value":"ff0061"}}),
                ),
            )
            .await?;
            let mut rows = Vec::new();
            for queue in queues.hits {
                let result = client
                    .search(
                        &topic,
                        search(queue[queue_field].as_str().unwrap(), Some(json!(start))),
                    )
                    .await?;
                rows.extend(result.hits);
            }
            let Some(message) = rows.iter().find(|message| message["key"] == key) else {
                return Err(dbspoke_core::Error::Invalid(
                    "published message was not found in the sampled queues".into(),
                ));
            };
            if message["payload"] != json!({"encoding":"hex","value":"ff0061"}) {
                return Err(dbspoke_core::Error::Invalid(
                    "published payload did not match".into(),
                ));
            }
            if let Some(tag) = tag
                && message["tag"] != tag
            {
                return Err(dbspoke_core::Error::Invalid(
                    "published tag did not match".into(),
                ));
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            failures.push(format!("{engine:?}: {error}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
