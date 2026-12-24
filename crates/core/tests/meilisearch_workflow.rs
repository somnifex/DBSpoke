mod support;

use std::time::Duration;

use dbspoke_core::meilisearch::{Search, SearchClient, Target, TaskStatus, Write};
use dbspoke_core::{
    SearchInput, Store,
    agent::{ObjectGrant, RecordsRequest, Session},
};
use reqwest::Client;
use serde_json::{Value, json};
use zeroize::Zeroizing;

#[test]
#[ignore = "requires an independent Meilisearch 1.59 fixture"]
fn searches_and_edits_documents_after_tasks_finish() {
    // 调试构建在同一用例内保留桌面写入、配对和多次 Agent 分派的状态。
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(verify_meilisearch());
        })
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

async fn verify_meilisearch() {
    let target = Target {
        endpoint: std::env::var("DBSPOKE_TEST_MEILISEARCH_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:37700".into()),
        ca_file: None,
        engine: Default::default(),
        user: String::new(),
        namespace: String::new(),
        database: String::new(),
    };
    let token = Zeroizing::new(
        std::env::var("DBSPOKE_TEST_MEILISEARCH_KEY").expect("set the fixture API key"),
    );
    let client = SearchClient::new(&target, token.clone(), false).unwrap();
    let observer = SearchClient::new(&target, token.clone(), true).unwrap();
    let unauthenticated = SearchClient::new(&target, Zeroizing::default(), true).unwrap();
    let error = unauthenticated.indexes(0, 1).await.err().unwrap();
    assert!(
        error.to_string().contains("Meilisearch 身份验证失败"),
        "{error}"
    );
    let index = format!("dbspoke-{}", uuid::Uuid::new_v4().simple());
    let other = format!("{index}-swap");
    let route = format!("{}/indexes/{index}", target.endpoint.trim_end_matches('/'));
    let http = Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let created = http
        .post(format!("{}/indexes", target.endpoint.trim_end_matches('/')))
        .bearer_auth(&*token)
        .json(&json!({"uid":index}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let limited_key = http
        .post(format!("{}/keys", target.endpoint.trim_end_matches('/')))
        .bearer_auth(&*token)
        .json(&json!({
            "actions": ["indexes.get", "stats.get", "documents.get", "search"],
            "indexes": [&index],
            "expiresAt": null,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let result = async {
        await_task(&client, &index, created["taskUid"].as_u64().unwrap()).await?;
        assert!(client.index(&index).await.unwrap().primary_key.is_none());
        let first_document = json!({"id":1,"note":"alpha","status":"open","private":"fixture"});
        let error = client
            .edit_document(&index, None, Some(first_document.clone()), None)
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("请指定首条文档的主键字段"));
        let error = client
            .edit_document(&index, None, Some(first_document.clone()), Some("missing"))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("文档须包含字符串或整数主键"));
        let accepted = client
            .edit_document(&index, None, Some(first_document), Some("id"))
            .await
            .unwrap();
        await_task(&client, &index, accepted.task_uid).await?;
        let error = client
            .edit_document(&index, None, Some(json!({"other":99})), Some("other"))
            .await
            .err()
            .unwrap();
        assert!(error.to_string().contains("索引已设置其他主键"));
        let rejected_by_indexer = client
            .edit_document(&index, None, Some(json!({"id":"invalid id"})), None)
            .await
            .unwrap();
        let error = await_task(&client, &index, rejected_by_indexer.task_uid)
            .await
            .unwrap_err();
        assert_eq!(error, "invalid_document_id");
        assert_eq!(observer.documents(&index, 0, 2).await.unwrap().total, 1);
        let settings = http
            .put(format!("{route}/settings/filterable-attributes"))
            .bearer_auth(&*token)
            .json(&json!(["status"]))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        await_task(&client, &index, settings["taskUid"].as_u64().unwrap()).await?;
        assert_eq!(
            client.index(&index).await.unwrap().primary_key.as_deref(),
            Some("id")
        );
        assert!(
            client
                .indexes(0, 100)
                .await
                .unwrap()
                .results
                .iter()
                .any(|item| item.uid == index)
        );
        assert!(client.documents(&index, 0, 101).await.is_err());
        let accepted = client
            .edit_document(
                &index,
                None,
                Some(json!({"id":2,"note":"beta","status":"closed"})),
                None,
            )
            .await
            .unwrap();
        await_task(&client, &index, accepted.task_uid).await?;
        assert!(
            client
                .task("another-index", accepted.task_uid)
                .await
                .is_err()
        );
        let page = client
            .search(
                &index,
                Search {
                    text: "alpha".into(),
                    filter: Some(json!("status = open")),
                    fields: Some(vec!["id".into(), "note".into()]),
                    offset: 0,
                    limit: 1,
                },
            )
            .await
            .unwrap();
        assert_eq!(page.hits, vec![json!({"id":1,"note":"alpha"})]);
        let original = observer.document(&index, "1").await.unwrap();
        assert!(
            client
                .edit_document(&index, Some(&original), Some(json!({"id":3})), None)
                .await
                .is_err()
        );
        let accepted = client
            .edit_document(
                &index,
                Some(&original),
                Some(json!({"id":1,"note":"edited"})),
                None,
            )
            .await
            .unwrap();
        await_task(&client, &index, accepted.task_uid).await?;
        let document = observer.document(&index, "1").await.unwrap();
        assert_eq!(document["note"], "edited");
        assert_eq!(document["status"], "open");
        assert!(
            observer
                .write(&index, Write::Delete { id: "1".into() })
                .await
                .is_err()
        );
        let accepted = client
            .edit_document(&index, Some(&document), None, None)
            .await
            .unwrap();
        await_task(&client, &index, accepted.task_uid).await?;
        let page = observer.documents(&index, 0, 2).await.unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(page.results[0]["id"], 2);
        let accepted = client
            .edit_document(&index, Some(&document), Some(document.clone()), None)
            .await
            .unwrap();
        await_task(&client, &index, accepted.task_uid).await?;
        assert!(observer.document(&index, "1").await.is_err());

        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path().join("workspace.sqlite3")).unwrap();
        support::allow_query_grants(&store);
        let profile = store
            .save_search(
                None,
                SearchInput {
                    name: "Meilisearch fixture".into(),
                    read_only: false,
                    target: target.clone(),
                    api_key: Some(limited_key["key"].as_str().unwrap().into()),
                },
            )
            .await
            .unwrap();
        let scoped_client = SearchClient::from_profile(&profile, false).unwrap();
        let visible = scoped_client.indexes(0, 10).await.unwrap();
        assert_eq!(visible.total, 1);
        assert_eq!(visible.results[0].uid, index);
        assert_eq!(
            scoped_client.documents(&index, 0, 2).await.unwrap().total,
            1
        );
        let denied = scoped_client
            .edit_document(&index, None, Some(json!({"id":3})), None)
            .await
            .err()
            .unwrap();
        assert!(denied.to_string().contains("缺少访问此 Meilisearch 资源的权限"), "{denied}");
        let object = |field: &str, query| ObjectGrant {
            name: index.clone(),
            schema: None,
            fields: vec![field.into()],
            query,
        };
        for query in [false, true] {
            let unconfirmed = store.pair_agent(
                "Unconfirmed".into(), profile.id.clone(), vec![object("note", query)],
            ).await;
            assert!(unconfirmed.err().unwrap().to_string().contains("请确认"));
        }
        let pair = |scope| store.pair_agent_with_binding(
            "Search structure".into(), profile.id.clone(), vec![scope], true,
        );
        assert!(pair(object("missing", false)).await.is_err());
        let pairing = pair(object("note", false)).await.unwrap();
        assert!(pairing.grant.by_name);
        let session = Session::new(
            store.clone(),
            pairing.grant.id.clone(),
            Zeroizing::new(pairing.token),
        );
        assert_eq!(session.objects(&profile.id).await.unwrap().len(), 1);
        let columns = session.describe(&profile.id, None, &index).await.unwrap();
        assert_eq!(columns.len(), 1);
        assert_eq!(columns[0].name, "note");
        assert!(
            session
                .describe(&profile.id, Some("other"), &index)
                .await
                .is_err()
        );
        assert!(
            session
                .describe(&profile.id, None, "another-index")
                .await
                .is_err()
        );
        assert_eq!(
            session.connection().await.unwrap()["connections"][0]["query"],
            false
        );

        let exact = 9_007_199_254_740_993_u64;
        let accepted = client
            .edit_document(&index, None, Some(json!({"id":exact,"note":"first","status":"closed","private":"hidden","nested":{"name":"visible within the granted property"}})), None)
            .await
            .unwrap();
        await_task(&client, &index, accepted.task_uid).await?;
        let accepted = client
            .edit_document(&index, None, Some(json!({"id":4,"note":"null status","status":null})), None)
            .await
            .unwrap();
        await_task(&client, &index, accepted.task_uid).await?;
        let settings = http
            .put(format!("{route}/settings/sortable-attributes"))
            .bearer_auth(&*token)
            .json(&json!(["id", "status", "private"]))
            .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        await_task(&client, &index, settings["taskUid"].as_u64().unwrap()).await?;
        let read_pairing = pair(ObjectGrant {
            fields: vec!["id".into(), "note".into(), "status".into(), "nested".into()],
            ..object("id", true)
        }).await.unwrap();
        let reader = Session::new(store.clone(), read_pairing.grant.id.clone(), Zeroizing::new(read_pairing.token));
        let args = json!({"connection":profile.id,"object":index,"fields":["note","id","nested"],"equals":[{"field":"status","value":{"type":"text","value":"closed"}}],"sort":[{"field":"id","descending":true}],"limit":1});
        let request: RecordsRequest = serde_json::from_value(args.clone()).unwrap();
        let notes: RecordsRequest = serde_json::from_value(json!({
            "connection":profile.id, "object":index, "fields":["note"], "limit":1,
        })).unwrap();
        // 各阶段的异步状态按需在堆上分配，限制测试线程栈的峰值。
        Box::pin(async {
            // 旧版本保存索引创建时间，未取得按名称确认。升级后所有读取入口都须拒绝。
            let legacy = pair(object("note", true)).await.unwrap();
            let legacy_scope = json!({
                "objects": legacy.grant.objects,
                "search_targets": [{"index":index, "created_at":client.index(&index).await.unwrap().created_at}],
            });
            rusqlite::Connection::open(directory.path().join("workspace.sqlite3")).unwrap().execute(
                "UPDATE agent_grants SET scope=? WHERE id=?",
                [legacy_scope.to_string(), legacy.grant.id.clone()],
            ).unwrap();
            let old = Session::new(store.clone(), legacy.grant.id.clone(), Zeroizing::new(legacy.token));
            assert_eq!(old.connection().await.unwrap()["connections"],json!([]));
            assert!(old.objects(&profile.id).await.is_err());
            assert!(old.describe(&profile.id, None, &index).await.is_err());
            assert!(old.read(&notes, 0).await.is_err());
            store.revoke_agent(&legacy.grant.id).unwrap();
        }).await;

        // 投影、筛选与分页
        Box::pin(async {
            assert!(session.read(&request, 0).await.is_err());
            let first = reader.read(&request, 0).await.unwrap();
            assert!(first.has_more);
            assert_eq!(serde_json::to_value(&first.rows).unwrap()[0][1]["value"], exact.to_string());
            assert_eq!(serde_json::to_value(&first.rows).unwrap()[0][2]["value"], r#"{"name":"visible within the granted property"}"#);
            let second = reader.read(&request, 1).await.unwrap();
            assert!(!second.has_more);
            assert_eq!(serde_json::to_value(&second.rows).unwrap()[0][0]["value"], "beta");

            for (key, value) in [
                ("fields", json!(["private"])),
                ("fields", json!(["*"])),
                ("fields", json!(["nested.name"])),
                ("equals", json!([{"field":"private","value":{"type":"text","value":"hidden"}}])),
                ("sort", json!([{"field":"private"}])),
            ] {
                let mut denied = args.clone();
                denied[key] = value;
                assert!(reader.read(&serde_json::from_value(denied).unwrap(), 0).await.is_err());
            }
            let mut unfiltered = args.clone();
            unfiltered["equals"] = json!([]);
            unfiltered["limit"] = json!(100);
            unfiltered["sort"] = json!([{"field":"status"}]);
            let mismatch = reader.read(&serde_json::from_value(unfiltered.clone()).unwrap(), 0).await.err().unwrap();
            assert!(mismatch.to_string().contains("页长与总数"));
            unfiltered["sort"] = json!([]);
            let all = reader.read(&serde_json::from_value(unfiltered).unwrap(), 0).await.unwrap();
            assert_eq!(all.rows.len(), 3);
            assert!(!all.has_more);

            let match_text = r#"quoted "value" \ path"#;
            let accepted = client
                .edit_document(&index, None, Some(json!({"id":5,"note":"literal","status":match_text})), None)
                .await.unwrap();
            await_task(&client, &index, accepted.task_uid).await?;
            let stale_page = reader
                .read_at_revision(&request, 1, first.source_revision.as_deref())
                .await
                .err()
                .unwrap();
            assert!(stale_page.to_string().contains("索引在分页期间已变化"));
            let mut quoted = args.clone();
            quoted["equals"][0]["value"]["value"] = json!(match_text);
            let literal = reader.read(&serde_json::from_value(quoted).unwrap(), 0).await.unwrap();
            assert_eq!(serde_json::to_value(&literal.rows).unwrap()[0][0]["value"], "literal");
            assert!(!literal.has_more);

            Ok::<(), String>(())
        }).await?;

        // 单行和分页大小上限
        Box::pin(async {
            let settings = http.post(format!("{route}/documents"))
                .bearer_auth(&*token)
                .json(&json!([
                    {"id":6,"note":"a".repeat(140_000),"status":"large"},
                    {"id":7,"note":"b".repeat(140_000),"status":"large"},
                    {"id":8,"note":"c".repeat(270_000),"status":"oversize"},
                ]))
                .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
            await_task(&client, &index, settings["taskUid"].as_u64().unwrap()).await?;
            let mut large = args.clone();
            large["limit"] = json!(100);
            large["equals"][0]["value"]["value"] = json!("large");
            let pages: RecordsRequest = serde_json::from_value(large.clone()).unwrap();
            let first = reader.read(&pages, 0).await.unwrap();
            assert_eq!(first.rows.len(), 1);
            assert!(first.has_more);
            let next = reader.read(&pages, 1).await.unwrap();
            assert_eq!(next.rows.len(), 1);
            assert!(!next.has_more);
            large["equals"][0]["value"]["value"] = json!("oversize");
            let error = reader.read(&serde_json::from_value(large).unwrap(), 0).await.err().unwrap();
            assert!(error.to_string().contains("单行超过返回大小限制"));

            Ok::<(), String>(())
        }).await?;

        let extra: RecordsRequest = serde_json::from_value(json!({
            "connection":profile.id, "object":index, "fields":["extra"],
        })).unwrap();
        // 交换索引
        Box::pin(async {
            let created = http.post(format!("{}/indexes", target.endpoint.trim_end_matches('/')))
                .bearer_auth(&*token).json(&json!({"uid":other,"primaryKey":"id"}))
                .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
            await_task(&client, &other, created["taskUid"].as_u64().unwrap()).await?;
            let replacement = client.edit_document(&other, None,
                Some(json!({"id":10,"note":"swapped","extra":"hidden"})), None,
            ).await.unwrap();
            await_task(&client, &other, replacement.task_uid).await?;
            let before_swap = reader.read(&notes, 0).await.unwrap();
            assert!(before_swap.has_more);
            let swap = || async {
                let accepted = http.post(format!("{}/swap-indexes", target.endpoint.trim_end_matches('/')))
                    .bearer_auth(&*token).json(&json!([{"indexes":[index,other]}]))
                    .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
                for _ in 0..50 {
                    let task = http.get(format!("{}/tasks/{}", target.endpoint.trim_end_matches('/'), accepted["taskUid"]))
                        .bearer_auth(&*token).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
                    match task["status"].as_str() {
                        Some("succeeded") => return Ok::<(), String>(()),
                        Some("processing" | "enqueued") => tokio::time::sleep(Duration::from_millis(100)).await,
                        _ => return Err("swap failed".into()),
                    }
                }
                Err("swap did not finish".into())
            };
            swap().await?;
            let stale = reader.read_at_revision(&notes, 1, before_swap.source_revision.as_deref()).await.err().unwrap();
            assert!(stale.to_string().contains("索引在分页期间已变化"));
            let swapped = reader.read(&notes, 0).await.unwrap();
            assert_eq!(serde_json::to_value(swapped.rows).unwrap()[0][0]["value"], "swapped");
            assert!(session.read(&notes, 0).await.is_err());
            let columns = reader.describe(&profile.id, None, &index).await.unwrap();
            assert_eq!(columns.iter().map(|column| column.name.as_str()).collect::<Vec<_>>(), ["id", "note"]);
            assert_eq!(reader.objects(&profile.id).await.unwrap()[0].name, index);
            assert!(reader.describe(&profile.id, None, &other).await.is_err());
            assert!(reader.read(&extra, 0).await.is_err());
            assert!(reader.read(&request, 0).await.is_err());
            swap().await?;
            assert!(reader.read(&request, 0).await.is_ok());

            Ok::<(), String>(())
        }).await?;

        // 同名重建
        Box::pin(async {
            let removed = http
                .delete(&route)
                .bearer_auth(&*token)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            await_task(&client, &index, removed["taskUid"].as_u64().unwrap()).await?;
            assert!(session.objects(&profile.id).await.unwrap().is_empty());
            assert!(session.describe(&profile.id, None, &index).await.is_err());
            assert!(reader.read(&notes, 0).await.is_err());
            let recreated = http
                .post(format!("{}/indexes", target.endpoint.trim_end_matches('/')))
                .bearer_auth(&*token)
                .json(&json!({"uid":index,"primaryKey":"note"}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap();
            await_task(&client, &index, recreated["taskUid"].as_u64().unwrap()).await?;
            let replacement = client.edit_document(&index, None,
                Some(json!({"note":"rebuilt","extra":"hidden"})), None,
            ).await.unwrap();
            await_task(&client, &index, replacement.task_uid).await?;
            assert_eq!(session.objects(&profile.id).await.unwrap().len(), 1);
            assert_eq!(session.describe(&profile.id, None, &index).await.unwrap()[0].name, "note");
            assert!(session.read(&notes, 0).await.is_err());
            let rebuilt = reader.read(&notes, 0).await.unwrap();
            assert_eq!(serde_json::to_value(rebuilt.rows).unwrap()[0][0]["value"], "rebuilt");
            assert!(reader.read(&extra, 0).await.is_err());
            assert!(reader.read(&request, 0).await.is_err());
            Ok::<(), String>(())
        }).await?;
        store.revoke_agent(&read_pairing.grant.id).unwrap();
        assert!(reader.read(&notes, 0).await.is_err());
        store.revoke_agent(&pairing.grant.id).unwrap();
        assert_eq!(session.connection().await.unwrap()["connections"],json!([]));
        store.delete(&profile.id).unwrap();
        Ok::<(), String>(())
    }
    .await;
    let removed_other = http
        .delete(format!(
            "{}/indexes/{other}",
            target.endpoint.trim_end_matches('/')
        ))
        .bearer_auth(&*token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    await_task(&client, &other, removed_other["taskUid"].as_u64().unwrap())
        .await
        .unwrap();
    http.delete(format!(
        "{}/keys/{}",
        target.endpoint.trim_end_matches('/'),
        limited_key["uid"].as_str().unwrap()
    ))
    .bearer_auth(&*token)
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    let removed = http
        .delete(&route)
        .bearer_auth(&*token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    await_task(&client, &index, removed["taskUid"].as_u64().unwrap())
        .await
        .unwrap();
    result.unwrap();
}

async fn await_task(client: &SearchClient, index: &str, uid: u64) -> Result<(), String> {
    for _ in 0..50 {
        let task = client
            .task(index, uid)
            .await
            .map_err(|error| error.to_string())?;
        match task.status {
            TaskStatus::Succeeded => return Ok(()),
            TaskStatus::Failed | TaskStatus::Canceled => {
                return Err(task
                    .error
                    .map_or_else(|| "task canceled".into(), |error| error.code));
            }
            TaskStatus::Enqueued | TaskStatus::Processing => {
                tokio::time::sleep(Duration::from_millis(100)).await
            }
        }
    }
    Err("task did not finish".into())
}
