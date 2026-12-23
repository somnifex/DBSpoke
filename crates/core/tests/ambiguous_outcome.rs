use dbspoke_core::{Driver, NetworkCredentials, NetworkSession, QueryStatus, parse_network_dsn};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

async fn packet(socket: &mut TcpStream, kind: u8, body: &[u8]) {
    let mut bytes = vec![kind];
    bytes.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
    bytes.extend_from_slice(body);
    socket.write_all(&bytes).await.unwrap();
}

async fn scalar(socket: &mut TcpStream, value: &str) {
    let mut column = 1_i16.to_be_bytes().to_vec();
    column.extend_from_slice(b"transaction_status\0");
    column.extend_from_slice(&0_i32.to_be_bytes());
    column.extend_from_slice(&0_i16.to_be_bytes());
    column.extend_from_slice(&25_i32.to_be_bytes());
    column.extend_from_slice(&(-1_i16).to_be_bytes());
    column.extend_from_slice(&(-1_i32).to_be_bytes());
    column.extend_from_slice(&0_i16.to_be_bytes());
    packet(socket, b'T', &column).await;
    let mut row = 1_i16.to_be_bytes().to_vec();
    row.extend_from_slice(&(value.len() as i32).to_be_bytes());
    row.extend_from_slice(value.as_bytes());
    packet(socket, b'D', &row).await;
    packet(socket, b'C', b"SHOW\0").await;
}

async fn verify(code: &'static str, sql: &'static str, read_only: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let size = socket.read_u32().await.unwrap();
        assert!((8..8192).contains(&size));
        let mut startup = vec![0; size as usize - 4];
        socket.read_exact(&mut startup).await.unwrap();
        assert_eq!(&startup[..4], &196608_u32.to_be_bytes());
        packet(&mut socket, b'R', &0_i32.to_be_bytes()).await;
        packet(&mut socket, b'S', b"server_version\x0013.0\0").await;
        packet(&mut socket, b'S', b"client_encoding\0UTF8\0").await;
        packet(&mut socket, b'Z', b"I").await;
        let mut received = Vec::new();
        loop {
            let kind = match socket.read_u8().await {
                Ok(kind) => kind,
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) => panic!("读取测试消息 {error}"),
            };
            let size = socket.read_u32().await.unwrap();
            assert!((4..8192).contains(&size));
            let mut body = vec![0; size as usize - 4];
            socket.read_exact(&mut body).await.unwrap();
            if kind == b'X' {
                break;
            }
            assert_eq!(kind, b'Q');
            assert_eq!(body.pop(), Some(0));
            let query = String::from_utf8(body).unwrap();
            received.push(query.clone());
            match query.as_str() {
                "BEGIN READ ONLY" => {
                    packet(&mut socket, b'C', b"BEGIN\0").await;
                    packet(&mut socket, b'Z', b"T").await;
                }
                "SHOW TRANSACTION STATUS" => {
                    scalar(&mut socket, "NoTxn").await;
                    packet(&mut socket, b'Z', b"I").await;
                }
                "ROLLBACK" => {
                    packet(&mut socket, b'C', b"ROLLBACK\0").await;
                    packet(&mut socket, b'Z', b"I").await;
                }
                "SELECT 'recovered'" => {
                    scalar(&mut socket, "recovered").await;
                    packet(&mut socket, b'Z', b"I").await;
                }
                query => {
                    assert_eq!(query, sql, "不得自动重放业务 SQL");
                    let mut error = b"SERROR\0VERROR\0C".to_vec();
                    error.extend_from_slice(code.as_bytes());
                    error.extend_from_slice(b"\0Mserver-private-detail\0\0");
                    packet(&mut socket, b'E', &error).await;
                    packet(&mut socket, b'Z', b"I").await;
                }
            }
        }
        received
    });
    let target = parse_network_dsn(
        &format!("cockroach://fixture@127.0.0.1:{port}/synthetic?sslmode=disable"),
        Some(Driver::Cockroachdb),
    )
    .unwrap()
    .target;
    let mut session = NetworkSession::open(
        target,
        NetworkCredentials::from_password(""),
        read_only,
        Arc::default(),
    )
    .await
    .unwrap()
    .unwrap();
    let output = session.execute(sql, Arc::default()).await.unwrap();
    let unknown = code == "40003" && !read_only;
    assert_eq!(output.outcome_unknown, unknown, "{code} {sql}");
    assert!(!output.cancelled);
    let error = output.error.as_deref().unwrap();
    assert!(error.contains(code));
    assert!(!error.contains("server-private-detail"));
    let result = Ok(output);
    assert!(matches!(
        (QueryStatus::from_result(&result), unknown),
        (QueryStatus::Unknown, true) | (QueryStatus::Failed, false)
    ));
    assert!(!session.in_transaction());
    let recovered = session
        .execute("SELECT 'recovered'", Arc::default())
        .await
        .unwrap();
    assert!(recovered.error.is_none());
    assert!(!recovered.outcome_unknown);
    assert_eq!(recovered.results[0].rows[0][0].display(), "recovered");
    session.close().await.unwrap();
    let received = server.await.unwrap();
    assert_eq!(
        received
            .iter()
            .filter(|query| query.as_str() == sql)
            .count(),
        1
    );
}

#[tokio::test]
async fn ambiguous_commit_savepoint_and_autocommit_are_unknown_without_replay() {
    tokio::time::timeout(Duration::from_secs(10), async {
        for sql in [
            "COMMIT",
            "RELEASE SAVEPOINT cockroach_restart",
            "UPDATE accounts SET balance=balance+1",
        ] {
            verify("40003", sql, false).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn retry_denial_and_read_only_errors_are_failed_without_replay() {
    tokio::time::timeout(Duration::from_secs(10), async {
        verify("40001", "COMMIT", false).await;
        verify("42501", "UPDATE accounts SET balance=balance+1", false).await;
        verify("40003", "SELECT 1", true).await;
    })
    .await
    .unwrap();
}
