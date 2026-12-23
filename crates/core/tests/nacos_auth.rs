use std::time::Duration;

use dbspoke_core::meilisearch::{Search, SearchClient, SearchEngine, import_uri};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};

async fn fixture(
    version: &str,
    authenticated: bool,
    responses: Vec<(u16, &'static str)>,
) -> (SearchClient, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut target = import_uri(
        &format!("http://{address}/nacos?version={version}"),
        SearchEngine::Nacos,
    )
    .unwrap()
    .target;
    if authenticated {
        target.user = "fixture-reader".into();
    }
    let client = SearchClient::new(
        &target,
        if authenticated {
            "fixture-password".to_string().into()
        } else {
            Default::default()
        },
        true,
    )
    .unwrap();
    let server = tokio::spawn(async move {
        let mut paths = Vec::new();
        for (status, body) in responses {
            let (stream, _) = tokio::time::timeout(Duration::from_secs(3), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut stream = BufReader::new(stream);
            let mut header = String::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                assert!(stream.read_line(&mut line).await.unwrap() > 0);
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    length = value.trim().parse::<usize>().unwrap();
                }
                header.push_str(&line);
                assert!(header.len() < 8192);
            }
            paths.push(
                header
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .to_owned(),
            );
            let mut body_bytes = vec![0; length];
            stream.read_exact(&mut body_bytes).await.unwrap();
            let newline = String::from_utf8(vec![13, 10]).unwrap();
            let reply = [
                format!("HTTP/1.1 {status} Fixture"),
                "Content-Type: application/json".into(),
                format!("Content-Length: {}", body.len()),
                "Connection: close".into(),
                String::new(),
                body.into(),
            ]
            .join(&newline);
            let mut stream = stream.into_inner();
            stream.write_all(reply.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
        paths
    });
    (client, server)
}

const TOKEN: &str = r#"{"accessToken":"fixture-token"}"#;
const DENIED: &str = r#"{"code":10001,"message":"access denied"}"#;

#[tokio::test]
async fn nacos3_explains_directory_permission_without_retrying_or_changing_endpoint() {
    let (client, server) = fixture("3", true, vec![(200, TOKEN), (403, DENIED)]).await;
    let error = client.indexes(0, 1).await.err().unwrap().to_string();
    assert!(error.contains("命名空间目录访问被拒绝"), "{error}");
    assert!(error.contains("/v3/admin/core/namespace"), "{error}");
    assert!(error.contains("读取权限（r）"), "{error}");
    assert!(error.contains("配置读取和写入权限需单独配置"), "{error}");
    let paths = server.await.unwrap();
    assert_eq!(paths.len(), 2);
    assert!(paths[0].starts_with("/nacos/v3/auth/user/login?"));
    assert!(paths[1].starts_with("/nacos/v3/admin/core/namespace/list?"));
    assert!(paths[1].contains("accessToken=fixture-token"));
    assert!(!error.contains("fixture-token"));
    assert!(!error.contains("fixture-password"));
}

#[tokio::test]
async fn nacos_keeps_login_version_and_other_http_errors_distinct() {
    for (version, authenticated, responses, expected) in [
        ("3", true, vec![(403, DENIED)], "登录失败"),
        (
            "3",
            true,
            vec![(200, TOKEN), (401, DENIED)],
            "认证失败或账号缺少权限",
        ),
        ("3", false, vec![(403, DENIED)], "认证失败或账号缺少权限"),
        (
            "2",
            true,
            vec![(200, TOKEN), (403, DENIED)],
            "认证失败或账号缺少权限",
        ),
        (
            "1",
            true,
            vec![(200, TOKEN), (403, DENIED)],
            "认证失败或账号缺少权限",
        ),
        (
            "3",
            true,
            vec![(200, TOKEN), (500, DENIED)],
            "返回 HTTP 500",
        ),
    ] {
        let expected_requests = responses.len();
        let (client, server) = fixture(version, authenticated, responses).await;
        let error = client.indexes(0, 1).await.err().unwrap().to_string();
        assert!(
            error.contains(expected),
            "{version} {authenticated} {error}"
        );
        assert!(!error.contains("/v3/admin/core/namespace"), "{error}");
        assert_eq!(server.await.unwrap().len(), expected_requests);
    }
}

#[tokio::test]
async fn nacos3_directory_success_preserves_namespace_pagination() {
    let (client, server) = fixture(
        "3",
        true,
        vec![
            (200, TOKEN),
            (
                200,
                r#"{"code":0,"data":[{"namespace":"public"},{"namespace":"allowed"}]}"#,
            ),
        ],
    )
    .await;
    let page = client.indexes(1, 1).await.unwrap();
    assert_eq!(page.total, 2);
    assert_eq!(page.results.len(), 1);
    assert_eq!(page.results[0].uid, "public");
    assert_eq!(server.await.unwrap().len(), 2);
}

#[tokio::test]
async fn nacos_accepts_rest_result_and_openapi_success_envelopes() {
    for (version, body) in [
        (
            "1",
            r#"{"code":200,"message":null,"data":[{"namespace":""},{"namespace":"allowed"}]}"#,
        ),
        (
            "2",
            r#"{"code":0,"message":"success","data":[{"namespace":""},{"namespace":"allowed"}]}"#,
        ),
        (
            "3",
            r#"{"code":0,"data":[{"namespaceId":"public"},{"namespaceId":"allowed"}]}"#,
        ),
    ] {
        let (client, server) = fixture(version, true, vec![(200, TOKEN), (200, body)]).await;
        let page = client.indexes(0, 10).await.unwrap();
        assert_eq!(page.total, 2, "{version}");
        assert_eq!(
            page.results
                .into_iter()
                .map(|item| item.uid)
                .collect::<Vec<_>>(),
            ["allowed", "public"],
            "{version}"
        );
        assert_eq!(server.await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn nacos_rejects_application_errors_inside_http_success() {
    for body in [
        r#"{"code":403,"message":"authorization failed!","data":[]}"#,
        r#"{"code":500,"message":"internal error","data":[]}"#,
    ] {
        let (client, server) = fixture("1", true, vec![(200, TOKEN), (200, body)]).await;
        let error = client.indexes(0, 10).await.err().unwrap().to_string();
        assert!(error.contains("Nacos 拒绝请求"), "{error}");
        assert_eq!(server.await.unwrap().len(), 2);
    }
}

#[tokio::test]
async fn nacos1_search_accepts_null_configuration_type() {
    for version in ["1", "2"] {
        let page = r#"{"totalCount":1,"pageNumber":1,"pagesAvailable":1,"pageItems":[{"dataId":"visible","group":"DBSPOKE_AUTH","content":"fixture: original","type":null,"appName":"dbspoke-auth","md5":null}]}"#;
        let (client, server) = fixture(version, true, vec![(200, TOKEN), (200, page)]).await;
        let result = client
            .search(
                "allowed",
                Search {
                    text: "visible".into(),
                    filter: Some(serde_json::json!("DBSPOKE_AUTH")),
                    fields: None,
                    offset: 0,
                    limit: 50,
                },
            )
            .await
            .unwrap();
        assert_eq!(result.estimated_total_hits, 1);
        assert_eq!(result.hits.len(), 1);
        assert_eq!(result.hits[0]["dataId"], "visible");
        assert_eq!(result.hits[0]["content"], "fixture: original");
        assert_eq!(result.hits[0]["type"], "");
        let paths = server.await.unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths[1].contains("tenant=allowed"));
        assert!(paths[1].contains("group=DBSPOKE_AUTH"));
        assert!(paths[1].contains("dataId=visible"));
    }
}

#[tokio::test]
async fn nacos1_detail_accepts_null_type_and_rejects_invalid_content_or_type() {
    for (body, accepted) in [
        (
            r#"{"dataId":"visible","group":"DBSPOKE_AUTH","content":"original","type":null}"#,
            true,
        ),
        (
            r#"{"dataId":"visible","group":"DBSPOKE_AUTH","content":"original"}"#,
            true,
        ),
        (
            r#"{"dataId":"visible","group":"DBSPOKE_AUTH","content":"original","type":"yaml"}"#,
            true,
        ),
        (
            r#"{"dataId":"visible","group":"DBSPOKE_AUTH","content":null,"type":null}"#,
            false,
        ),
        (
            r#"{"dataId":"visible","group":"DBSPOKE_AUTH","type":null}"#,
            false,
        ),
        (
            r#"{"dataId":"visible","group":"DBSPOKE_AUTH","content":"original","type":123}"#,
            false,
        ),
    ] {
        let (client, server) = fixture("1", true, vec![(200, TOKEN), (200, body)]).await;
        let result = client.document("allowed", "DBSPOKE_AUTH/visible").await;
        assert_eq!(result.is_ok(), accepted, "{body}");
        if let Ok(value) = result {
            assert_eq!(value["content"], "original");
            assert_eq!(
                value["type"],
                if body.contains("yaml") { "yaml" } else { "" }
            );
        }
        assert_eq!(server.await.unwrap().len(), 2);
    }
}
