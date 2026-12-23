use std::time::Duration;

use dbspoke_core::meilisearch::{SearchClient, SearchEngine, import_uri};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};

async fn fixture(
    engine: SearchEngine,
    status: u16,
    body: &'static str,
) -> (SearchClient, JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut target = import_uri(&format!("http://{address}"), engine)
        .unwrap()
        .target;
    target.user = "fixture-reader".into();
    let client = SearchClient::new(&target, "fixture-password".to_string().into(), true).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut stream = BufReader::new(stream);
        let mut header = String::new();
        loop {
            let mut line = String::new();
            assert!(stream.read_line(&mut line).await.unwrap() > 0);
            if line.trim().is_empty() {
                break;
            }
            header.push_str(&line);
            assert!(header.len() < 8192);
        }
        let path = header
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_owned();
        let response = format!(
            "HTTP/1.1 {status} Fixture\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len(),
        );
        let mut stream = stream.into_inner();
        stream.write_all(response.as_bytes()).await.unwrap();
        stream.shutdown().await.unwrap();
        drop(stream);
        assert!(
            tokio::time::timeout(Duration::from_millis(150), listener.accept())
                .await
                .is_err(),
            "读取失败后不应自动重试或切换目录接口"
        );
        path
    });
    (client, server)
}

#[tokio::test]
async fn opensearch_directory_denial_explains_scope_without_retrying_or_exposing_body() {
    let (client, server) = fixture(
        SearchEngine::Opensearch,
        403,
        r#"{"error":"fixture-password and private-index"}"#,
    )
    .await;
    let error = client.indexes(0, 1).await.err().unwrap().to_string();
    assert!(error.contains("OpenSearch 索引目录访问被拒绝"), "{error}");
    assert!(
        error.contains("目录读取权限及未授权索引过滤设置"),
        "{error}"
    );
    assert!(error.contains("记录读取和写入权限需单独配置"), "{error}");
    assert!(!error.contains("fixture-password"));
    assert!(!error.contains("private-index"));
    let path = server.await.unwrap();
    assert!(path.starts_with("/_resolve/index/*?"), "{path}");
    assert!(path.contains("expand_wildcards=open"), "{path}");
    assert!(path.contains("filter_path=indices.name"), "{path}");
}

#[tokio::test]
async fn directory_preserves_other_statuses_and_elasticsearch_errors() {
    for (engine, status, expected) in [
        (SearchEngine::Opensearch, 401, "身份验证失败"),
        (SearchEngine::Opensearch, 404, "找不到请求"),
        (SearchEngine::Opensearch, 500, "返回 HTTP 500"),
        (
            SearchEngine::Elasticsearch,
            403,
            "缺少访问此 Elasticsearch 资源的权限",
        ),
    ] {
        let (client, server) = fixture(engine, status, "{}").await;
        let error = client.indexes(0, 1).await.err().unwrap().to_string();
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("未授权索引过滤设置"), "{error}");
        server.await.unwrap();
    }
}

#[tokio::test]
async fn opensearch_mapping_denial_keeps_resource_error() {
    let (client, server) = fixture(SearchEngine::Opensearch, 403, "{}").await;
    let error = client
        .index_structure("orders")
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("缺少访问此 OpenSearch 资源的权限"),
        "{error}"
    );
    assert!(!error.contains("索引目录"), "{error}");
    assert_eq!(server.await.unwrap(), "/orders/_mapping");
}

#[tokio::test]
async fn directory_success_preserves_sorted_pagination() {
    for engine in [SearchEngine::Opensearch, SearchEngine::Elasticsearch] {
        let (client, server) = fixture(
            engine,
            200,
            r#"{"indices":[{"name":"zebra"},{"name":"alpha"},{"name":"orders"}]}"#,
        )
        .await;
        let page = client.indexes(1, 1).await.unwrap();
        assert_eq!(page.total, 3);
        assert_eq!((page.offset, page.limit), (1, 1));
        assert_eq!(page.results.len(), 1);
        assert_eq!(page.results[0].uid, "orders");
        server.await.unwrap();
    }
}
