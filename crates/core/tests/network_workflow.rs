use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use dbspoke_core::{
    AdapterId, Cell, Change, Driver, GridWriteMode, NetworkCredentials, NetworkInput,
    NetworkSession, NetworkTarget, Profile, SshAuth, SshTarget, Store, TlsMode,
    apply_network_changes, commit_network_grid, mysql_current_statement, parse_network_dsn,
};
use rusqlite::Connection;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::oneshot,
};

async fn next_http_check(listener: &TcpListener, method: &str) -> TcpStream {
    let (mut client, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let end = if method == "POST" {
        b"SELECT 1".as_slice()
    } else {
        b"\r\n\r\n"
    };
    while !request.ends_with(end) {
        assert!(request.len() < 4096 && client.read_buf(&mut request).await.unwrap() > 0);
    }
    let path = if method == "POST" {
        "/v1/statement"
    } else {
        "/v1/statement/probe"
    };
    assert!(request.starts_with(format!("{method} {path} ").as_bytes()));
    client
}

#[tokio::test]
async fn connection_checks_distinguish_http_denials_and_allow_retry() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("workspace.sqlite3")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://fixture@{}/memory", listener.local_addr().unwrap());
    let input = || NetworkInput {
        name: "probe".into(),
        target: parse_network_dsn(&url, Some(Driver::Trino)).unwrap().target,
        password: None,
        ssh_secret: None,
        read_only: true,
    };
    let replies = tokio::spawn(async move {
        for status in ["401 Unauthorized", "403 Forbidden", "200 OK"] {
            let mut client = next_http_check(&listener, "POST").await;
            let body = if status == "200 OK" {
                "{}"
            } else {
                "server-private"
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            client.write_all(response.as_bytes()).await.unwrap();
        }
    });
    for (code, reason) in [("401", "认证失败"), ("403", "访问被拒绝")] {
        let error = store
            .save_network(None, input())
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains(code) && error.contains(reason), "{error}");
        assert!(!error.contains("server-private"));
        assert!(store.list().unwrap().is_empty());
    }
    store.save_network(None, input()).await.unwrap();
    assert_eq!(store.list().unwrap().len(), 1);
    replies.await.unwrap();
}

#[tokio::test]
#[ignore = "requires a dedicated SQL Server fixture with a locally untrusted test certificate"]
async fn sqlserver_connection_checks_report_database_and_tls_errors() {
    let dsn = zeroize::Zeroizing::new(std::env::var("DBSPOKE_TEST_SQLSERVER_URI").unwrap());
    let mut target = parse_network_dsn(&dsn, Some(Driver::Sqlserver))
        .unwrap()
        .target;
    let password =
        zeroize::Zeroizing::new(std::env::var("DBSPOKE_TEST_SQLSERVER_PASSWORD").unwrap());
    let credentials = NetworkCredentials::from_password(&password);
    target.test(&credentials).await.unwrap();

    let mut missing = target.clone();
    missing.database = format!("dbspoke_missing_{}", uuid::Uuid::new_v4().simple());
    let error = missing.test(&credentials).await.unwrap_err().to_string();
    assert!(
        error.contains("4060") && error.contains("目标数据库"),
        "{error}"
    );
    assert!(!error.contains(&missing.database));

    target.tls = TlsMode::Verified;
    target.ca_file = None;
    let error = target.test(&credentials).await.unwrap_err().to_string();
    assert!(error.contains("TLS") && error.contains("证书"), "{error}");
}

#[tokio::test]
#[ignore = "waits for the production connection check deadline"]
async fn stalled_connection_check_cancels_the_page_and_preserves_the_saved_profile() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("workspace.sqlite3")).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://fixture@{}/memory", listener.local_addr().unwrap());
    let input = |name: &str| NetworkInput {
        name: name.into(),
        target: parse_network_dsn(&url, Some(Driver::Presto))
            .unwrap()
            .target,
        password: None,
        ssh_secret: None,
        read_only: true,
    };
    let server = async {
        let success = b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 2\r\n\r\n{}";
        next_http_check(&listener, "POST")
            .await
            .write_all(success)
            .await
            .unwrap();
        let mut first = next_http_check(&listener, "POST").await;
        first.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"nextUri\":\"/v1/statement/probe\"}").await.unwrap();
        first.shutdown().await.unwrap();
        let _pending = next_http_check(&listener, "GET").await;
        next_http_check(&listener, "DELETE")
            .await
            .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        next_http_check(&listener, "POST")
            .await
            .write_all(success)
            .await
            .unwrap();
    };
    let client = async {
        let saved = store.save_network(None, input("before")).await.unwrap();
        let error = store
            .save_network(Some(saved.id.clone()), input("after"))
            .await
            .unwrap_err();
        assert!(error.to_string().contains("连接检查超时"), "{error}");
        assert_eq!(store.get(&saved.id).unwrap().name, "before");
        let retried = store
            .save_network(Some(saved.id), input("after"))
            .await
            .unwrap();
        assert_eq!(retried.name, "after");
        assert_eq!(store.list().unwrap().len(), 1);
    };
    tokio::time::timeout(Duration::from_secs(35), async {
        tokio::join!(server, client)
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL, MySQL and MariaDB TLS fixtures and a local SSH forwarding server"]
async fn verifies_ssh_tunnel_identity_and_saved_connection() {
    let fixture = std::path::PathBuf::from(std::env::var_os("DBSPOKE_TEST_SSH_DIR").unwrap());
    let fingerprint = std::fs::read_to_string(fixture.join("fingerprint.txt")).unwrap();
    let ca = std::env::var_os("DBSPOKE_TEST_TLS_CA").unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let path = workspace.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    for (driver, port) in [
        (Driver::Postgres, 35432),
        (Driver::Mysql, 33306),
        (Driver::Mariadb, 33307),
    ] {
        let mut target = NetworkTarget {
            driver,
            host: "127.0.0.1".into(),
            port,
            database: "dbspoke".into(),
            user: "dbspoke".into(),
            tls: TlsMode::Verified,
            ca_file: Some(ca.clone().into()),
            influx: None,
            server_name: None,
            hive_transport: None,
            hive_http_path: None,
            ssh: Some(SshTarget {
                host: "127.0.0.1".into(),
                port: std::env::var("DBSPOKE_TEST_SSH_PORT")
                    .map_or(32223, |port| port.parse().unwrap()),
                user: "fixture".into(),
                host_fingerprint: fingerprint.trim().into(),
                auth: SshAuth::Password,
            }),
        };
        let input =
            |target: NetworkTarget, password: Option<&str>, secret: Option<&str>| NetworkInput {
                name: format!("{driver:?} SSH fixture"),
                read_only: false,
                target,
                password: password.map(str::to_owned),
                ssh_secret: secret.map(str::to_owned),
            };
        let db_password = "dbspoke-test-only";
        let ssh_password = Some("test-ssh-password");
        let mut wrong_host_key = target.clone();
        wrong_host_key.ssh.as_mut().unwrap().host_fingerprint =
            format!("SHA256:{}", "A".repeat(43));
        let error = store
            .test_network(None, input(wrong_host_key, Some(db_password), ssh_password))
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("SSH 主机指纹不匹配"),
            "{driver:?}: {error}"
        );
        let error = store
            .test_network(
                None,
                input(
                    target.clone(),
                    Some(db_password),
                    Some("invalid-test-password"),
                ),
            )
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("SSH 认证失败"),
            "{driver:?}: {error}"
        );
        let mut wrong_database_identity = target.clone();
        wrong_database_identity.host = "dbspoke-fixture.test".into();
        let error = store
            .test_network(
                None,
                input(wrong_database_identity, Some(db_password), ssh_password),
            )
            .await
            .unwrap_err();
        assert!(error.to_string().contains("TLS"), "{driver:?}: {error}");
        if driver == Driver::Postgres {
            target.ssh.as_mut().unwrap().auth = SshAuth::KeyFile {
                path: fixture.join("client.openssh"),
            };
        }
        let ssh_secret = if driver == Driver::Postgres {
            Some("test-key-passphrase")
        } else {
            ssh_password
        };
        let saved = store
            .save_network(None, input(target.clone(), Some(db_password), ssh_secret))
            .await
            .unwrap();
        let duplicate = store.duplicate(&saved.id).await.unwrap();
        store.delete(&duplicate.id).unwrap();
        assert!(duplicate.network_credentials().is_err());
        let reopened = Store::open(path.clone()).unwrap().get(&saved.id).unwrap();
        let saved_target = reopened.network.as_ref().unwrap();
        verify_ssh_grid(&reopened, saved_target).await;
        let profile_json = serde_json::to_string(&reopened).unwrap();
        assert!(!profile_json.contains(ssh_secret.unwrap()) && !profile_json.contains(db_password));
        let objects = saved_target
            .objects(reopened.network_credentials().unwrap())
            .await
            .unwrap();
        assert!(objects.iter().all(|object| !object.name.is_empty()));
        let stop = Arc::default();
        let mut session = NetworkSession::open(
            target.clone(),
            reopened.network_credentials().unwrap(),
            true,
            Arc::clone(&stop),
        )
        .await
        .unwrap()
        .unwrap();
        let output = session
            .execute("SELECT 42", Arc::clone(&stop))
            .await
            .unwrap();
        assert_eq!(output.results[0].rows[0][0].display(), "42");
        let slow_query = if driver == Driver::Postgres {
            "SELECT pg_sleep(8)"
        } else {
            "SELECT 1 WHERE SLEEP(8) = 0"
        };
        let (output, ()) = tokio::join!(session.execute(slow_query, Arc::clone(&stop)), async {
            tokio::time::sleep(Duration::from_millis(450)).await;
            stop.store(true, Ordering::Relaxed);
        });
        let output = output.unwrap();
        assert!(output.cancelled, "{driver:?}: {:?}", output.error);
        session.close().await.unwrap();
        verify_ssh_disconnect(&reopened, &target, slow_query).await;
        target.ssh = None;
        let direct = store
            .save_network(Some(saved.id.clone()), input(target, None, None))
            .await
            .unwrap();
        assert!(direct.network.unwrap().ssh.is_none());
        assert!(reopened.network_credentials().is_err());
        store.delete(&saved.id).unwrap();
    }
}

async fn verify_ssh_disconnect(profile: &Profile, target: &NetworkTarget, slow_query: &str) {
    let mut target = target.clone();
    let ssh = target.ssh.as_mut().unwrap();
    let ssh_port = ssh.port;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    ssh.port = listener.local_addr().unwrap().port();
    let proxy = tokio::spawn(async move {
        let (mut local, _) = listener.accept().await.unwrap();
        let mut remote = TcpStream::connect(("127.0.0.1", ssh_port)).await.unwrap();
        tokio::io::copy_bidirectional(&mut local, &mut remote).await
    });
    let mut session = NetworkSession::open(
        target,
        profile.network_credentials().unwrap(),
        false,
        Arc::default(),
    )
    .await
    .unwrap()
    .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(4), async {
        tokio::join!(session.execute(slow_query, Arc::default()), async {
            tokio::time::sleep(Duration::from_millis(450)).await;
            proxy.abort();
            assert!(proxy.await.unwrap_err().is_cancelled());
        })
        .0
    })
    .await
    .unwrap()
    .unwrap();
    assert!(result.outcome_unknown && result.error.is_some());
    assert!(!session.in_transaction());
    assert!(session.execute("SELECT 1", Arc::default()).await.is_err());
}

async fn verify_ssh_grid(profile: &Profile, target: &NetworkTarget) {
    let table = "dbspoke_ssh_grid";
    let schema = if target.driver == Driver::Postgres {
        "public"
    } else {
        "dbspoke"
    };
    let charset = if target.driver == Driver::Postgres {
        ""
    } else {
        " DEFAULT CHARSET=utf8mb4"
    };
    let execute = |sql| {
        target.execute(
            profile.network_credentials().unwrap(),
            sql,
            false,
            Arc::default(),
        )
    };
    let setup = format!(
        "DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (id INT PRIMARY KEY, note VARCHAR(40)){charset}"
    );
    let output = execute(&setup).await.unwrap();
    assert!(output.error.is_none(), "{:?}", output.error);
    let column_names = ["id".into(), "note".into()];
    let insert = serde_json::from_value(serde_json::json!({ "kind": "insert", "values": [
        { "column": 0, "value": { "type": "integer", "value": "1" } },
        { "column": 1, "value": { "type": "text", "value": "SSH 网格" } }
    ] }))
    .unwrap();
    assert_eq!(
        apply_network_changes(profile, schema, table, &column_names, vec![insert])
            .await
            .unwrap(),
        1
    );
    let page = target
        .browse(
            profile.network_credentials().unwrap(),
            schema,
            table,
            0,
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(page).unwrap()["rows"][0][1]["value"],
        "SSH 网格"
    );
    assert!(
        execute("DROP TABLE dbspoke_ssh_grid")
            .await
            .unwrap()
            .error
            .is_none()
    );
}

#[tokio::test]
async fn sql_hostname_uses_one_socket_for_the_entire_handshake() {
    let ipv4 = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = ipv4.local_addr().unwrap().port();
    let ipv6 = TcpListener::bind(("::1", port)).await.unwrap();
    for (driver, scheme) in [(Driver::Postgres, "postgres"), (Driver::Mysql, "mysql")] {
        let uri = format!("{scheme}://dbspoke@localhost:{port}/dbspoke");
        let target = parse_network_dsn(&uri, Some(driver)).unwrap().target;
        let reject = async {
            let (mut socket, other) = tokio::select! {
                v4 = ipv4.accept() => (v4.unwrap().0, &ipv6),
                v6 = ipv6.accept() => (v6.unwrap().0, &ipv4),
            };
            // 握手期间另一地址族也可用。拒绝第一个握手后不能重新选择地址。
            tokio::time::sleep(Duration::from_millis(350)).await;
            if driver == Driver::Postgres {
                let mut ssl_request = [0; 8];
                socket.read_exact(&mut ssl_request).await.unwrap();
                assert_eq!(ssl_request, [0, 0, 0, 8, 4, 210, 22, 47]);
                socket.write_all(b"N").await.unwrap();
            }
            drop(socket);
            assert!(
                tokio::time::timeout(Duration::from_millis(300), other.accept())
                    .await
                    .is_err()
            );
        };
        let credentials = NetworkCredentials::from_password("");
        let (result, ()) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(target.test(&credentials), reject)
        })
        .await
        .unwrap();
        assert!(result.is_err());
    }
}

#[tokio::test]
#[ignore = "requires local PostgreSQL and MySQL fixtures configured with a private CA"]
async fn verifies_tls_ca_and_server_identity() {
    for (driver, port) in [(Driver::Postgres, 35432), (Driver::Mysql, 33306)] {
        verify_tls_workflow(driver, port).await;
    }
}

#[tokio::test]
#[ignore = "requires a local MariaDB fixture configured with a private CA"]
async fn verifies_mariadb_tls_ca_and_server_identity() {
    verify_tls_workflow(Driver::Mariadb, 33307).await;
}

async fn verify_tls_workflow(driver: Driver, port: u16) {
    let ca = std::env::var_os("DBSPOKE_TEST_TLS_CA")
        .expect("set DBSPOKE_TEST_TLS_CA to the fixture CA PEM");
    let password = "dbspoke-test-only";
    let dsn = match driver {
        Driver::Postgres => format!(
            "host=127.0.0.1 port={port} user=dbspoke dbname=dbspoke password='{password}' sslmode=verify-full"
        ),
        Driver::Mysql | Driver::Mariadb => {
            format!("dbspoke:{password}@tcp(127.0.0.1:{port})/dbspoke?tls=true")
        }
        _ => {
            unreachable!("adapter has a separate fixture")
        }
    };
    let mut imported = parse_network_dsn(&dsn, Some(driver)).unwrap();
    assert_eq!(imported.target.tls, TlsMode::Verified);
    let ca = std::path::PathBuf::from(ca);
    imported.target.ca_file = Some(ca.clone());
    let odbc = match driver {
        Driver::Postgres => {
            let path = ca
                .to_str()
                .unwrap()
                .replace('\\', "\\\\")
                .replace('\'', "\\'");
            let options = format!("sslrootcert='{path}'").replace('}', "}}");
            format!(
                "odbc:Servername=127.0.0.1;Port={port};Database=dbspoke;UID=dbspoke;PWD={password};SSLmode=verify-full;PQopt={{{options}}}"
            )
        }
        Driver::Mysql | Driver::Mariadb => {
            let tls = if driver == Driver::Mysql {
                "SSL_MODE=VERIFY_IDENTITY"
            } else {
                "SSLVERIFY=1"
            };
            let path = ca.to_str().unwrap().replace('}', "}}");
            format!(
                "odbc:Server=127.0.0.1;Port={port};Database=dbspoke;UID=dbspoke;PWD={password};{tls};SSLCA={{{path}}}"
            )
        }
        _ => unreachable!("adapter has a separate fixture"),
    };
    let odbc = parse_network_dsn(&odbc, Some(driver)).unwrap();
    assert_eq!(odbc.target, imported.target);
    assert_eq!(odbc.password.as_deref(), Some(password));
    let (scheme, tls_option) = match driver {
        Driver::Postgres => ("postgresql", "ssl=true"),
        Driver::Mysql => ("mysql", "sslMode=VERIFY_IDENTITY"),
        Driver::Mariadb => ("mariadb", "sslMode=verify-full"),
        _ => unreachable!("adapter has a separate fixture"),
    };
    let url = format!(
        "jdbc:{scheme}://127.0.0.1:{port}/dbspoke?user=dbspoke&password={password}&{tls_option}"
    );
    let dbspoke_core::ImportedCustom::Network(mut connection) =
        dbspoke_core::parse_custom_uri(&url).unwrap()
    else {
        panic!("expected a network connection");
    };
    connection.target.ca_file = Some(ca);
    assert_eq!(connection.target, odbc.target);
    assert_eq!(connection.password.as_deref(), Some(password));
    let mut target = connection.target.clone();
    for (format, connection) in [("ODBC", odbc), ("JDBC", connection)] {
        connection
            .target
            .test(&NetworkCredentials::from_password(password))
            .await
            .unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let path = workspace.path().join("workspace.sqlite3");
        let store = Store::open(path.clone()).unwrap();
        let saved = store
            .save_network(
                None,
                NetworkInput {
                    name: format!("{format} TLS fixture"),
                    target: connection.target,
                    password: connection.password,
                    ssh_secret: None,
                    read_only: true,
                },
            )
            .await
            .unwrap();
        drop(store);
        let store = Store::open(path).unwrap();
        let reopened = store.get(&saved.id).unwrap();
        let credential = reopened.network_credentials().unwrap();
        store.delete(&saved.id).unwrap();
        let output = reopened
            .network
            .unwrap()
            .execute(credential, "SELECT 1", reopened.read_only, Arc::default())
            .await
            .unwrap();
        assert!(
            output.error.is_none(),
            "{driver:?} {format}: {:?}",
            output.error
        );
        assert_eq!(output.results[0].rows[0][0].display(), "1");
    }

    // 通过临时 IPv6 回环端口转发到同一夹具，仍由驱动验证服务端证书。
    let listener = TcpListener::bind(("::1", 0)).await.unwrap();
    target.host = "::1".into();
    target.port = listener.local_addr().unwrap().port();
    let forward = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut server = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        tokio::io::copy_bidirectional(&mut client, &mut server)
            .await
            .unwrap();
    });
    let result = target
        .test(&NetworkCredentials::from_password(password))
        .await;
    forward.abort();
    let error = result.unwrap_err();
    assert!(error.to_string().contains("TLS"), "{driver:?}: {error}");

    target.host = "127.0.0.1".into();
    target.port = port;
    target.ca_file = None;
    let error = target
        .test(&NetworkCredentials::from_password(password))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("TLS"), "{driver:?}: {error}");
}

#[test]
#[ignore = "requires dedicated local PostgreSQL and MySQL fixtures"]
fn verifies_network_connections_catalog_values_and_readonly_sessions() {
    for (driver, port) in [(Driver::Postgres, 35432), (Driver::Mysql, 33306)] {
        run_network_workflow(driver, port);
    }
}

#[test]
#[ignore = "requires a dedicated local MariaDB fixture"]
fn verifies_mariadb_connections_catalog_values_and_readonly_sessions() {
    run_network_workflow(Driver::Mariadb, 33307);
}

#[tokio::test]
#[ignore = "requires the read-only PostgreSQL column fixture described in verification.md"]
async fn postgres_column_batches_match_visible_columns_by_schema() {
    let port: u16 = std::env::var("DBSPOKE_TEST_PG_COLUMNS_PORT")
        .unwrap()
        .parse()
        .unwrap();
    let mut target = parse_network_dsn(
        &format!("postgresql://uxreader@127.0.0.1:{port}/postgres?sslmode=disable"),
        Some(Driver::Postgres),
    )
    .unwrap()
    .target;
    let password =
        zeroize::Zeroizing::new(std::env::var("DBSPOKE_TEST_PG_COLUMNS_PASSWORD").unwrap());
    let credentials = || NetworkCredentials::from_password(&password);
    let objects = [
        ("乙", "同名表"),
        ("甲", "不可见"),
        ("甲", "同名表"),
        ("甲", "空缺"),
        ("乙", "同名表"),
        ("甲", "带'引号"),
    ]
    .map(|(schema, table)| (schema.to_owned(), table.to_owned()));
    let columns = target
        .describe_postgres_tables(credentials(), &objects)
        .await
        .unwrap();
    assert_eq!(columns.len(), objects.len());
    for ((schema, name), group) in objects.iter().zip(&columns) {
        let single = target.describe(credentials(), schema, name).await.unwrap();
        assert_eq!(
            serde_json::to_value(group).unwrap(),
            serde_json::to_value(single).unwrap()
        );
    }
    assert!(columns[1].is_empty() && columns[3].is_empty());
    assert_eq!(columns[0].len(), 1);
    assert_eq!(columns[0][0].name, "编号");
    assert_eq!(columns[2].len(), 2);
    assert_eq!(columns[2][0].name, "z");
    assert_eq!(columns[2][1].name, "a");
    assert_eq!(columns[5][0].name, "正常");
    let full = vec![objects[0].clone(); 21];
    assert_eq!(
        target
            .describe_postgres_tables(credentials(), &full[..20])
            .await
            .unwrap()
            .len(),
        20
    );
    assert!(
        target
            .describe_postgres_tables(credentials(), &full)
            .await
            .is_err()
    );
    assert!(
        target
            .describe_postgres_tables(credentials(), &[])
            .await
            .is_err()
    );
    target.driver = Driver::Timescaledb;
    assert!(
        target
            .describe_postgres_tables(credentials(), &objects)
            .await
            .is_err()
    );
}

#[cfg(windows)]
#[tokio::test]
#[ignore = "run several test processes concurrently against the local PostgreSQL fixture"]
async fn windows_credential_copy_and_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    let imported = parse_network_dsn(
        "postgresql://dbspoke@127.0.0.1:35432/dbspoke?sslmode=disable",
        Some(Driver::Postgres),
    )
    .unwrap();
    for _ in 0..10 {
        let result = async {
            let saved = store
                .save_network(
                    None,
                    NetworkInput {
                        name: "Credential fixture".into(),
                        read_only: true,
                        target: imported.target.clone(),
                        password: Some("dbspoke-test-only".into()),
                        ssh_secret: None,
                    },
                )
                .await?;
            let duplicate = store.duplicate(&saved.id).await?;
            let reopened = Store::open(path.clone())?;
            let copy = reopened.get(&duplicate.id)?;
            imported.target.test(&copy.network_credentials()?).await?;
            reopened.delete(&copy.id)?;
            if copy.password().is_ok() {
                return Err(dbspoke_core::Error::Invalid("副本凭据未删除".into()));
            }
            let original = reopened.get(&saved.id)?;
            imported
                .target
                .test(&original.network_credentials()?)
                .await?;
            Ok::<_, dbspoke_core::Error>(())
        }
        .await;
        for profile in store.list().unwrap() {
            store.delete(&profile.id).unwrap();
            assert!(profile.password().is_err());
        }
        result.unwrap();
    }
}

fn run_network_workflow(driver: Driver, port: u16) {
    // 调试构建的数据库分派需要与桌面运行时相同的线程栈。
    std::thread::Builder::new()
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(verify_network_workflow(driver, port));
        })
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

async fn verify_network_workflow(driver: Driver, port: u16) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    let (scheme, tls_option) = match driver {
        Driver::Postgres => ("postgresql", "sslmode=disable"),
        Driver::Mysql => ("mysql", "ssl-mode=DISABLED"),
        Driver::Mariadb => ("mariadb", "ssl-mode=DISABLED"),
        _ => {
            unreachable!("adapter has a separate fixture")
        }
    };
    let password = "dbspoke-test-only";
    let imported = parse_network_dsn(
        &format!("{scheme}://dbspoke:{password}@127.0.0.1:{port}/dbspoke?{tls_option}"),
        Some(driver),
    )
    .unwrap();
    assert_eq!(imported.password.as_deref(), Some(password));
    assert_eq!(imported.target.driver, driver);
    let dsn = match driver {
        Driver::Postgres => format!(
            "host=127.0.0.1 port={port} user=dbspoke dbname=dbspoke password='{password}' sslmode=disable"
        ),
        Driver::Mysql | Driver::Mariadb => {
            format!("dbspoke:{password}@tcp(127.0.0.1:{port})/dbspoke?tls=false")
        }
        _ => {
            unreachable!("adapter has a separate fixture")
        }
    };
    let dsn = parse_network_dsn(&dsn, Some(driver)).unwrap();
    assert_eq!(dsn.target, imported.target);
    assert_eq!(dsn.password.as_deref(), Some(password));
    let target = dsn.target;
    let input = |password: Option<&str>, read_only| NetworkInput {
        name: "Test database".into(),
        read_only,
        target: target.clone(),
        password: password.map(str::to_owned),
        ssh_secret: None,
    };
    let error = store
        .test_network(None, input(Some("incorrect"), false))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("拒绝认证"),
        "{driver:?}: {error}"
    );
    let mut tls = target.clone();
    tls.tls = TlsMode::Verified;
    assert!(
        tls.test(&NetworkCredentials::from_password(password))
            .await
            .is_err()
    );

    let profile = store
        .save_network(None, input(Some(password), false))
        .await
        .unwrap_or_else(|error| panic!("{driver:?}: {error}"));
    let profile_id = profile.id.clone();
    let result = async {
        let stored = store.list().unwrap().remove(0);
        assert_eq!(stored.id, profile_id);
        assert_eq!(stored.network.as_ref(), Some(&target));
        assert_eq!(stored.password().unwrap().as_str(), password);
        assert!(!serde_json::to_string(&stored).unwrap().contains(password));
        let duplicate = store.duplicate(&stored.id).await.unwrap();
        assert_ne!(duplicate.id, stored.id);
        assert_eq!(duplicate.password().unwrap().as_str(), password);
        assert_eq!(duplicate.network, stored.network);
        store.delete(&duplicate.id).unwrap();
        assert!(duplicate.password().is_err());
        assert_eq!(stored.password().unwrap().as_str(), password);
        let sqlite = Connection::open(&path).unwrap();
        let record: (String, String) = sqlite
            .query_row("SELECT network, credential FROM profiles", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .unwrap();
        assert!(!record.0.contains(password) && !record.1.contains(password));
        if driver == Driver::Mariadb {
            assert_eq!(stored.adapter().id, AdapterId::Mariadb);
            let version = target
                .execute(
                    stored.network_credentials().unwrap(),
                    "SELECT VERSION()",
                    true,
                    Arc::default(),
                )
                .await
                .unwrap();
            assert!(version.error.is_none(), "{:?}", version.error);
            assert!(version.results[0].rows[0][0].display().contains("MariaDB"));
        }
        let sql = "DROP VIEW IF EXISTS dbspoke_probe_view;
               DROP TABLE IF EXISTS dbspoke_probe;
                       CREATE TABLE dbspoke_probe (id BIGINT PRIMARY KEY, value DECIMAL(24, 4));
                       INSERT INTO dbspoke_probe VALUES (9223372036854775807, 12345678901234567890.1234);
               SELECT id AS same, value AS same, NULL FROM dbspoke_probe;
               CREATE VIEW dbspoke_probe_view AS SELECT id, value FROM dbspoke_probe;";
        let out = target
            .execute(
                stored.network_credentials().unwrap(),
                sql,
                false,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(out.error.is_none(), "{:?}: {:?}", driver, out.error);
        assert_eq!(out.results.len(), 6, "{driver:?}");
        if matches!(driver, Driver::Mysql | Driver::Mariadb) {
            verify_delimited_routine(&stored, &target).await;
        }
        assert_eq!(out.results[4].columns[..2], ["same", "same"]);
        let row = &out.results[4].rows[0];
        assert!(
            matches!(&row[0], Cell::Integer(value) if value == "9223372036854775807"),
            "{:?}: {}",
            driver,
            row[0].display()
        );
        assert!(
            matches!(&row[1], Cell::Decimal(value) if value == "12345678901234567890.1234"),
            "{:?}: {}",
            driver,
            row[1].display()
        );
        assert!(matches!(row[2], Cell::Null));
        let out = target
            .execute(
                stored.network_credentials().unwrap(),
                "SELECT id AS empty_id FROM dbspoke_probe WHERE 1 = 0;
                 UPDATE dbspoke_probe SET value = 0 WHERE 1 = 0;
                 SELECT value AS existing_value FROM dbspoke_probe;",
                false,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(out.error.is_none(), "{driver:?}: {:?}", out.error);
        assert_eq!(out.results.len(), 3);
        assert_eq!(out.completed_statements, Some(3));
        assert_eq!(out.stopped_at_statement, None);
        assert_eq!(out.results[0].columns, ["empty_id"]);
        assert!(out.results[0].rows.is_empty());
        assert_eq!(out.results[0].affected, None);
        assert_eq!(out.results[1].affected, Some(0));
        assert_eq!(out.results[2].columns, ["existing_value"]);
        assert_eq!(out.results[2].rows.len(), 1);
        let failed = target
            .execute(
                stored.network_credentials().unwrap(),
                "SELECT 'a;b'; SELECT missing_column FROM dbspoke_probe; SELECT 3",
                false,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(failed.error.is_some());
        assert_eq!(failed.results.len(), 1);
        assert_eq!(failed.completed_statements, Some(1));
        assert_eq!(failed.stopped_at_statement, Some(2));
        let capped = "SELECT 1;".repeat(64);
        let exact = target
            .execute(
                stored.network_credentials().unwrap(),
                &capped,
                false,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(exact.error.is_none(), "{driver:?}: {:?}", exact.error);
        assert_eq!(exact.results.len(), 64, "{driver:?}");
        assert!(!exact.results_truncated, "{driver:?}");

        let script = format!("{capped} INSERT INTO dbspoke_probe VALUES (1, 42);");
        let excess = target
            .execute(
                stored.network_credentials().unwrap(),
                &script,
                false,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(excess.error.is_none(), "{driver:?}: {:?}", excess.error);
        assert_eq!(excess.results.len(), 64, "{driver:?}");
        assert!(excess.results_truncated, "{driver:?}");
        assert_eq!(excess.completed_statements, Some(65));
        assert_eq!(excess.stopped_at_statement, None);
        let persisted = target
            .execute(
                stored.network_credentials().unwrap(),
                "SELECT COUNT(*) FROM dbspoke_probe WHERE id = 1; DELETE FROM dbspoke_probe WHERE id = 1;",
                false,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(
            persisted.error.is_none(),
            "{driver:?}: {:?}",
            persisted.error
        );
        assert_eq!(persisted.results[0].rows[0][0].display(), "1");
        let objects = target
            .objects(stored.network_credentials().unwrap())
            .await
            .unwrap();
        assert!(
            objects
                .iter()
                .any(|object| object.name == "dbspoke_probe_view" && object.kind == "view")
        );
        let object = objects
            .iter()
            .find(|object| object.name == "dbspoke_probe")
            .unwrap();
        let schema = object.schema.as_deref().unwrap();
        let schemas = target
            .schemas(stored.network_credentials().unwrap())
            .await
            .unwrap();
        assert!(schemas.iter().any(|name| name == schema));
        let scoped = target
            .schema_objects(stored.network_credentials().unwrap(), Some(schema))
            .await
            .unwrap();
        assert!(
            scoped
                .iter()
                .all(|object| object.schema.as_deref() == Some(schema))
        );
        assert!(scoped.iter().any(|object| object.name == "dbspoke_probe"));
        let indexes = target
            .indexes(stored.network_credentials().unwrap(), schema, &object.name)
            .await
            .unwrap();
        assert!(
            indexes
                .iter()
                .any(|index| index.primary_key && index.unique)
        );
        let fields = target
            .describe(
                stored.network_credentials().unwrap(),
                object.schema.as_deref().unwrap(),
                &object.name,
            )
            .await
            .unwrap();
        assert_eq!(
            fields
                .iter()
                .map(|field| field.name.as_str())
                .collect::<Vec<_>>(),
            ["id", "value"]
        );

        let quoted_name = match driver {
            Driver::Postgres => "\"dbspoke\"\"grid\"".to_owned(),
            Driver::Mysql | Driver::Mariadb => {
                let mark = char::from(96);
                format!("{mark}dbspoke{mark}{mark}grid{mark}")
            }
            _ => {
                unreachable!("adapter has a separate fixture")
            }
        };
        let values = (1..=103)
            .rev()
            .map(|id| {
                if id == 1 {
                    "(1, NULL)".to_owned()
                } else {
                    format!("({id}, 12345678901234567890.1234)")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        let setup = format!("DROP TABLE IF EXISTS {quoted_name}; CREATE TABLE {quoted_name} (
                id BIGINT PRIMARY KEY, value DECIMAL(24,4)); INSERT INTO {quoted_name} VALUES {values}");
        let output = target
            .execute(
                stored.network_credentials().unwrap(),
                &setup,
                false,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(output.error.is_none(), "{driver:?}: {:?}", output.error);
        let raw_name = match driver {
            Driver::Postgres => "dbspoke\"grid".to_owned(),
            Driver::Mysql | Driver::Mariadb => format!("dbspoke{}grid", char::from(96)),
            _ => {
                unreachable!("adapter has a separate fixture")
            }
        };
        let schema = object.schema.as_deref().unwrap();
        let catalog = target
            .sql_catalog(stored.network_credentials().unwrap())
            .await
            .unwrap();
        assert_eq!(catalog.default_schema.as_deref(), Some(schema));
        assert!(catalog.fields.iter().any(|field| {
            field.schema == schema && field.table == raw_name && field.name == "value"
        }));
        let first = target
            .browse(
                stored.network_credentials().unwrap(),
                schema,
                &raw_name,
                0,
                false,
            )
            .await
            .unwrap();
        let first = serde_json::to_value(first).unwrap();
        assert_eq!(first["columns"][0]["primaryKey"], true);
        assert_eq!(first["columns"][1]["writable"], true);
        assert_eq!(first["rows"].as_array().unwrap().len(), 100);
        assert_eq!(first["rows"][0][0]["value"], "1");
        assert_eq!(first["rows"][0][1]["type"], "null");
        assert_eq!(first["rows"][1][1]["value"], "12345678901234567890.1234");
        assert_eq!(first["hasMore"], true);
        let next = target
            .browse(
                stored.network_credentials().unwrap(),
                schema,
                &raw_name,
                100,
                false,
            )
            .await
            .unwrap();
        let next = serde_json::to_value(next).unwrap();
        assert_eq!(next["rows"].as_array().unwrap().len(), 3);
        assert_eq!(next["rows"][0][0]["value"], "101");
        assert_eq!(next["hasMore"], false);
        let empty = target
            .browse(
                stored.network_credentials().unwrap(),
                schema,
                &raw_name,
                103,
                false,
            )
            .await
            .unwrap();
        let empty = serde_json::to_value(empty).unwrap();
        assert_eq!(empty["columns"].as_array().unwrap().len(), 2);
        assert!(empty["rows"].as_array().unwrap().is_empty());
        if driver == Driver::Mariadb {
            let sql = "DROP TABLE IF EXISTS dbspoke_generated;
                   CREATE TABLE dbspoke_generated (id INT PRIMARY KEY, value INT,
                       doubled INT GENERATED ALWAYS AS (value * 2) VIRTUAL);
                   INSERT INTO dbspoke_generated (id, value) VALUES (1, 5)";
            let output = target
                .execute(
                    stored.network_credentials().unwrap(),
                    sql,
                    false,
                    Arc::default(),
                )
                .await
                .unwrap();
            assert!(output.error.is_none(), "{:?}", output.error);
            let generated = target
                .browse(
                    stored.network_credentials().unwrap(),
                    schema,
                    "dbspoke_generated",
                    0,
                    false,
                )
                .await
                .unwrap();
            let generated = serde_json::to_value(generated).unwrap();
            assert_eq!(generated["columns"][1]["writable"], true);
            assert_eq!(generated["columns"][2]["writable"], false);
            assert_eq!(generated["rows"][0][2]["value"], "10");
        }
        {
            use serde_json::json;
            assert_eq!(first["editable"], true);
            let columns = ["id".to_owned(), "value".to_owned()];
            let draft = |value| serde_json::from_value::<Vec<Change>>(value).unwrap();
            let update = json!({"kind":"update", "original":first["rows"][0],
                    "values":[{"column":1,"value":{"type":"decimal","value":"98765432109876543210.9876"}}]});
            let insert = json!({"kind":"insert", "values":[{"column":0,"value":{"type":"integer","value":"104"}}]});
            let delete = json!({"kind":"delete", "original":first["rows"][1]});
            let apply =
                |changes| apply_network_changes(&stored, schema, &raw_name, &columns, changes);
            let applied = apply(draft(json!([update.clone(), delete, insert])))
                .await
                .unwrap();
            assert_eq!(applied, 3);
            let current = target
                .browse(
                    stored.network_credentials().unwrap(),
                    schema,
                    &raw_name,
                    0,
                    false,
                )
                .await
                .unwrap();
            let current = serde_json::to_value(current).unwrap();
            assert_eq!(current["rows"][0][1]["value"], "98765432109876543210.9876");
            assert_eq!(current["rows"][1][0]["value"], "3");
            let rollback_insert = json!({"kind":"insert", "values":[{"column":0,"value":{"type":"integer","value":"105"}}]});
            let error = apply(draft(json!([rollback_insert, update])))
                .await
                .unwrap_err();
            assert!(error.to_string().contains("本批变更已回滚"));
            let last = target
                .browse(
                    stored.network_credentials().unwrap(),
                    schema,
                    &raw_name,
                    100,
                    false,
                )
                .await
                .unwrap();
            let last = serde_json::to_value(last).unwrap();
            assert_eq!(last["rows"].as_array().unwrap().len(), 3);
            assert_eq!(last["rows"][2][0]["value"], "104");
        }

        verify_grid_binary(&stored, &target, schema).await;
        if driver != Driver::Postgres {
            verify_grid_per_row(&store, &stored, &target, schema).await;
        }
        let protected = store
            .save_network(Some(profile_id.clone()), input(None, true))
            .await
            .unwrap();
        assert!(protected.read_only);
        assert!(
            target
                .execute(
                    protected.network_credentials().unwrap(),
                    "DELETE FROM dbspoke_probe",
                    true,
                    Arc::default()
                )
                .await
                .is_err()
        );
        let out = target
            .execute(
                protected.network_credentials().unwrap(),
                "SELECT id FROM dbspoke_probe",
                true,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(out.error.is_none(), "{:?}: {:?}", driver, out.error);
        assert_eq!(out.results[0].rows.len(), 1);

        let sleep = match driver {
            Driver::Postgres => "SELECT pg_sleep(6)",
            Driver::Mysql | Driver::Mariadb => "SELECT id FROM dbspoke_probe WHERE SLEEP(6) = 0",
            _ => {
                unreachable!("adapter has a separate fixture")
            }
        };
        verify_tab_transactions(&stored, &target, sleep).await;
        verify_lost_commit_reply(&stored, &target).await;
        let script = format!("{sleep}; DELETE FROM dbspoke_probe");
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let cancel = async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            stop.store(true, Ordering::Relaxed);
        };
        let (interrupted, ()) = tokio::time::timeout(Duration::from_secs(4), async {
            tokio::join!(
                target.execute(
                    protected.network_credentials().unwrap(),
                    &script,
                    false,
                    Arc::clone(&stop)
                ),
                cancel
            )
        })
        .await
        .unwrap();
        let interrupted = interrupted.unwrap();
        assert!(interrupted.cancelled, "{driver:?}: {:?}", interrupted.error);
        assert_eq!(interrupted.completed_statements, Some(0));
        assert_eq!(interrupted.stopped_at_statement, Some(1));
        assert!(!interrupted.outcome_unknown);
        assert!(interrupted.error.is_none());
        let remaining = target
            .execute(
                protected.network_credentials().unwrap(),
                "SELECT COUNT(*) FROM dbspoke_probe",
                true,
                Arc::default(),
            )
            .await
            .unwrap();
        assert!(
            remaining.error.is_none(),
            "{driver:?}: {:?}",
            remaining.error
        );
        assert_eq!(remaining.results[0].rows[0][0].display(), "2", "{driver:?}");
    };
    use futures_util::FutureExt;
    let result = std::panic::AssertUnwindSafe(result).catch_unwind().await;
    store.delete(&profile_id).unwrap();
    assert!(profile.password().is_err());
    assert!(store.list().unwrap().is_empty());
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

async fn verify_grid_binary(profile: &Profile, target: &NetworkTarget, schema: &str) {
    let types = match target.driver {
        Driver::Postgres => "bytes BYTEA, document JSONB",
        Driver::Mysql | Driver::Mariadb => "bytes VARBINARY(16), document JSON",
        _ => {
            unreachable!("adapter has a separate fixture")
        }
    };
    let execute = |sql| {
        target.execute(
            profile.network_credentials().unwrap(),
            sql,
            false,
            Arc::default(),
        )
    };
    let setup = format!(
        "DROP TABLE IF EXISTS dbspoke_grid_binary;
         CREATE TABLE dbspoke_grid_binary (id INT PRIMARY KEY, {types});
         INSERT INTO dbspoke_grid_binary (id) VALUES (1), (2)"
    );
    let output = execute(&setup).await.unwrap();
    assert!(output.error.is_none(), "{:?}", output.error);
    let table = "dbspoke_grid_binary";
    let browse = || {
        target.browse(
            profile.network_credentials().unwrap(),
            schema,
            table,
            0,
            false,
        )
    };
    let data = serde_json::to_value(browse().await.unwrap()).unwrap();
    let columns = ["id".into(), "bytes".into(), "document".into()];
    let fields = |row: usize, hex: &str| {
        serde_json::from_value(serde_json::json!({
            "kind": "update", "original": data["rows"][row],
            "values": [
                {"column": 1, "value": {"type": "blob", "value": hex}},
                {"column": 2, "value": {"type": "text", "value": r#"{"name":"字","values":[1,null]}"#}}
            ]
        })).unwrap()
    };
    let apply = |changes| apply_network_changes(profile, schema, table, &columns, changes);
    let error = apply(vec![fields(0, "0x00ff80"), fields(1, "0x0G")])
        .await
        .unwrap_err();
    assert!(error.to_string().contains("十六进制"), "{error}");
    let unchanged = serde_json::to_value(browse().await.unwrap()).unwrap();
    assert_eq!(unchanged["rows"][0][1]["type"], "null");
    assert_eq!(
        apply(vec![fields(0, "0x00ff80"), fields(1, "0x")])
            .await
            .unwrap(),
        2
    );
    let data = serde_json::to_value(browse().await.unwrap()).unwrap();
    let rows = &data["rows"];
    assert_eq!(
        rows[0][1],
        serde_json::json!({"type":"blob","value":"0x00ff80"})
    );
    assert_eq!(rows[1][1], serde_json::json!({"type":"blob","value":"0x"}));
    let json: serde_json::Value =
        serde_json::from_str(rows[0][2]["value"].as_str().unwrap()).unwrap();
    assert_eq!(json, serde_json::json!({"name":"字","values":[1,null]}));
    let output = execute("DROP TABLE dbspoke_grid_binary").await.unwrap();
    assert!(output.error.is_none(), "{:?}", output.error);
}

async fn verify_grid_per_row(
    store: &Store,
    profile: &Profile,
    target: &NetworkTarget,
    schema: &str,
) {
    use serde_json::{json, to_value};

    let engine = if target.driver == Driver::Mariadb {
        "Aria"
    } else {
        "MyISAM"
    };
    let table = "dbspoke_grid_per_row";
    let execute = |sql| {
        target.execute(
            profile.network_credentials().unwrap(),
            sql,
            false,
            Arc::default(),
        )
    };
    let setup = format!(
        "DROP TABLE IF EXISTS {table}; CREATE TABLE {table} (id INT PRIMARY KEY, note VARCHAR(25)) ENGINE={engine}; INSERT INTO {table} VALUES (1, 'old'), (2, 'delete me')"
    );
    assert!(execute(&setup).await.unwrap().error.is_none());
    let data = to_value(
        target
            .browse(
                profile.network_credentials().unwrap(),
                schema,
                table,
                0,
                false,
            )
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(data["writeMode"], "perRow");
    let columns = ["id".to_owned(), "note".to_owned()];
    let insert = |id: &str| json!({"kind":"insert", "values":[{"column":0,"value":{"type":"integer", "value":id}}]});
    let changes = json!([
        {"kind":"update","original":data["rows"][0],"values":[{"column":1,"value":{"type":"text","value":"new"}}]},
        insert("1"),
        {"kind":"delete","original":data["rows"][1]},
        insert("3"),
    ]);
    let result = commit_network_grid(
        profile,
        schema,
        table,
        &columns,
        serde_json::from_value(changes).unwrap(),
        GridWriteMode::PerRow,
    )
    .await
    .unwrap();
    let result = to_value(result).unwrap();
    assert_eq!(result["mode"], "perRow");
    let rows = result["rows"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["status"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["applied", "failed", "applied", "applied"]
    );
    let data = execute("SELECT id, note FROM dbspoke_grid_per_row ORDER BY id")
        .await
        .unwrap();
    assert!(data.error.is_none());
    let rows = &data.results[0].rows;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0][1].display(), "new");
    assert_eq!(rows[1][0].display(), "3");
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut proxy_target = target.clone();
    proxy_target.port = listener.local_addr().unwrap().port();
    let server_port = target.port;
    let proxy = tokio::spawn(async move {
        let (mut client, _) = listener.accept().await.unwrap();
        let mut server = TcpStream::connect(("127.0.0.1", server_port))
            .await
            .unwrap();
        tokio::io::copy_bidirectional(&mut client, &mut server)
            .await
            .unwrap();
        let (client, _) = listener.accept().await.unwrap();
        let server = TcpStream::connect(("127.0.0.1", server_port))
            .await
            .unwrap();
        let (mut requests, mut responses) = client.into_split();
        let (mut replies, mut commands) = server.into_split();
        let (write_sent, hold_reply) = oneshot::channel();
        let forward = async move {
            let mut insert_prepared = false;
            let mut write_sent = Some(write_sent);
            loop {
                let mut header = [0; 4];
                requests.read_exact(&mut header).await.unwrap();
                let size = u32::from_le_bytes([header[0], header[1], header[2], 0]) as usize;
                let mut packet = vec![0; size];
                requests.read_exact(&mut packet).await.unwrap();
                if header[3] == 0 && packet.starts_with(b"INSERT INTO ") {
                    insert_prepared = true;
                }
                if insert_prepared && header[3] == 0 && packet.first() == Some(&0x17) {
                    write_sent.take().unwrap().send(()).unwrap();
                }
                commands.write_all(&header).await.unwrap();
                commands.write_all(&packet).await.unwrap();
            }
        };
        let suppress = async move {
            tokio::select! {
                biased;
                result = hold_reply => result.unwrap(),
                result = tokio::io::copy(&mut replies, &mut responses) => panic!("{result:?}"),
            }
            let mut reply = [0];
            replies.read_exact(&mut reply).await.unwrap();
        };
        tokio::select! { () = forward => unreachable!(), () = suppress => {} }
    });
    let forwarded = store
        .save_network(
            None,
            NetworkInput {
                name: "Grid fault fixture".into(),
                read_only: false,
                target: proxy_target,
                password: Some(profile.password().unwrap().to_string()),
                ssh_secret: None,
            },
        )
        .await
        .unwrap();
    let dropped = tokio::time::timeout(
        Duration::from_secs(5),
        commit_network_grid(
            &forwarded,
            schema,
            table,
            &columns,
            serde_json::from_value(json!([insert("4"), insert("5")])).unwrap(),
            GridWriteMode::PerRow,
        ),
    )
    .await;
    store.delete(&forwarded.id).unwrap();
    let dropped = to_value(dropped.unwrap().unwrap()).unwrap();
    assert_eq!(dropped["rows"][0]["status"], "unknown");
    assert_eq!(dropped["rows"][1]["status"], "skipped");
    proxy.await.unwrap();
    let stored = execute("SELECT id FROM dbspoke_grid_per_row WHERE id >= 4 ORDER BY id")
        .await
        .unwrap();
    assert_eq!(stored.results[0].rows.len(), 1);
    assert_eq!(stored.results[0].rows[0][0].display(), "4");
    assert!(
        execute("ALTER TABLE dbspoke_grid_per_row ENGINE=InnoDB")
            .await
            .unwrap()
            .error
            .is_none()
    );
    let error = commit_network_grid(
        profile,
        schema,
        table,
        &columns,
        serde_json::from_value(json!([insert("4")])).unwrap(),
        GridWriteMode::PerRow,
    )
    .await;
    assert!(matches!(error, Err(error) if error.to_string().contains("写入方式已变更")));
    assert!(
        execute("DROP TABLE dbspoke_grid_per_row")
            .await
            .unwrap()
            .error
            .is_none()
    );
}

async fn verify_delimited_routine(profile: &Profile, target: &NetworkTarget) {
    let name = format!("dbspoke_routine_{}", std::process::id());
    let script = format!(
        "DROP PROCEDURE IF EXISTS {name};
         DELIMITER //
         CREATE PROCEDURE {name}() BEGIN SELECT '正文//;'; SELECT 2; END//
         DELIMITER ;
         CALL {name}();
         DROP PROCEDURE {name};"
    );
    let mut session = NetworkSession::open(
        target.clone(),
        profile.network_credentials().unwrap(),
        false,
        Arc::default(),
    )
    .await
    .unwrap()
    .unwrap();
    let cursor = script[..script.find("SELECT 2").unwrap()]
        .encode_utf16()
        .count();
    let statement = mysql_current_statement(&script, cursor).unwrap();
    let result = session.execute(&statement, Arc::default()).await.unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    let result = session
        .execute(&format!("CALL {name}()"), Arc::default())
        .await
        .unwrap();
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.results[0].rows[0][0].display(), "正文//;");
    assert_eq!(result.results[1].rows[0][0].display(), "2");
    assert_eq!(result.completed_statements, None);
    assert_eq!(result.stopped_at_statement, None);

    let result = session.execute(&script, Arc::default()).await.unwrap();
    let cleanup = session
        .execute(&format!("DROP PROCEDURE IF EXISTS {name}"), Arc::default())
        .await
        .unwrap();
    assert!(cleanup.error.is_none(), "{:?}", cleanup.error);
    assert!(result.error.is_none(), "{:?}", result.error);
    assert_eq!(result.results[2].rows[0][0].display(), "正文//;");
    assert_eq!(result.results[3].rows[0][0].display(), "2");
    assert_eq!(result.completed_statements, None);
}

async fn verify_tab_transactions(profile: &Profile, target: &NetworkTarget, sleep: &str) {
    let open = || {
        NetworkSession::open(
            target.clone(),
            profile.network_credentials().unwrap(),
            false,
            Arc::default(),
        )
    };
    let outside = |sql| {
        target.execute(
            profile.network_credentials().unwrap(),
            sql,
            false,
            Arc::default(),
        )
    };
    let exists = "SELECT COUNT(*) FROM dbspoke_probe WHERE id = 1";
    let mut session = open().await.unwrap().unwrap();
    let started = session
        .execute(
            "BEGIN; INSERT INTO dbspoke_probe (id) VALUES (1)",
            Arc::default(),
        )
        .await
        .unwrap();
    assert!(
        started.error.is_none(),
        "{:?}: {:?}",
        target.driver,
        started.error
    );
    assert!(session.in_transaction());
    let own = session.execute(exists, Arc::default()).await.unwrap();
    assert_eq!(own.results[0].rows[0][0].display(), "1");
    assert_eq!(
        outside(exists).await.unwrap().results[0].rows[0][0].display(),
        "0"
    );
    let commit = session.execute("COMMIT", Arc::default()).await.unwrap();
    assert!(commit.error.is_none(), "{:?}", commit.error);
    assert!(!session.in_transaction());
    assert_eq!(
        outside(exists).await.unwrap().results[0].rows[0][0].display(),
        "1"
    );

    let delete = "BEGIN; DELETE FROM dbspoke_probe WHERE id = 1";
    let mut session = open().await.unwrap().unwrap();
    assert!(
        session
            .execute(delete, Arc::default())
            .await
            .unwrap()
            .error
            .is_none()
    );
    assert!(session.in_transaction());
    let failed = session
        .execute(
            "SELECT * FROM dbspoke_fixture_missing_table",
            Arc::default(),
        )
        .await
        .unwrap();
    assert!(failed.error.is_some());
    assert!(session.in_transaction());
    assert_eq!(
        session.transaction_aborted(),
        target.driver == Driver::Postgres
    );
    assert!(
        session
            .execute("ROLLBACK", Arc::default())
            .await
            .unwrap()
            .error
            .is_none()
    );
    assert!(!session.in_transaction());
    assert!(!session.transaction_aborted());
    assert_eq!(
        outside(exists).await.unwrap().results[0].rows[0][0].display(),
        "1"
    );

    let mut session = open().await.unwrap().unwrap();
    assert!(
        session
            .execute(delete, Arc::default())
            .await
            .unwrap()
            .error
            .is_none()
    );
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let rows = match target.driver {
        Driver::Postgres => "SELECT id, repeat('x', 1024) FROM generate_series(1, 130) AS id",
        Driver::Mysql | Driver::Mariadb => {
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<130) SELECT i, repeat('x', 1024) FROM n"
        }
        _ => {
            unreachable!("adapter has a separate fixture")
        }
    };
    // 让 PostgreSQL 刷出第一个结果集的完成消息，再进入等待语句。
    let script = format!("{rows}; SELECT repeat('y', 32768); {sleep}; COMMIT");
    let mut received = 0;
    let (batch_sent, preview) = oneshot::channel();
    let mut batch_sent = Some(batch_sent);
    let mut on_batch = |index, _: &dbspoke_core::ResultSet, range: std::ops::Range<usize>| {
        if index != 0 {
            return;
        }
        assert_eq!(range.start, received);
        received = range.end;
        if let Some(batch_sent) = batch_sent.take() {
            let _ = batch_sent.send(());
        }
    };
    let (interrupted, previewed) = tokio::join!(
        session.execute_with_batches(&script, Arc::clone(&stop), &mut on_batch),
        async {
            let previewed = tokio::time::timeout(Duration::from_secs(3), preview).await;
            stop.store(true, Ordering::Relaxed);
            previewed.is_ok_and(|signal| signal.is_ok())
        }
    );
    assert!(previewed, "{:?}: 没有在取消前收到结果", target.driver);
    let interrupted = interrupted.unwrap();
    assert!(
        interrupted.cancelled,
        "{:?}: {:?}",
        target.driver, interrupted.error
    );
    assert!(
        interrupted.error.is_none(),
        "{:?}: {:?}",
        target.driver,
        interrupted.error
    );
    assert!(!interrupted.outcome_unknown);
    assert_eq!(received, 130);
    assert_eq!(interrupted.results[0].rows.len(), 130);
    assert!(session.in_transaction());
    session.close().await.unwrap();
    assert_eq!(
        outside(exists).await.unwrap().results[0].rows[0][0].display(),
        "1"
    );
}

async fn verify_lost_commit_reply(profile: &Profile, target: &NetworkTarget) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let mut proxy_target = target.clone();
    proxy_target.port = listener.local_addr().unwrap().port();
    let server_port = target.port;
    let (drop_reply, mut drop_reply_signal) = oneshot::channel();
    let (armed, wait_for_armed) = oneshot::channel();
    let proxy = tokio::spawn(async move {
        let (client, _) = listener.accept().await.unwrap();
        let server = TcpStream::connect(("127.0.0.1", server_port))
            .await
            .unwrap();
        let (mut client_read, mut client_write) = client.into_split();
        let (mut server_read, mut server_write) = server.into_split();
        tokio::select! {
            result = tokio::io::copy(&mut server_read, &mut client_write) => {
                panic!("连接在注入故障前已结束：{result:?}");
            }
            result = tokio::io::copy(&mut client_read, &mut server_write) => {
                panic!("连接在注入故障前已结束：{result:?}");
            }
            signal = &mut drop_reply_signal => signal.unwrap(),
        }
        armed.send(()).unwrap();
        let mut packet = [0; 512];
        let bytes = client_read.read(&mut packet).await.unwrap();
        assert!(bytes > 0);
        server_write.write_all(&packet[..bytes]).await.unwrap();
        // 收到数据库响应后关闭连接，客户端不能把已执行的 COMMIT 当成失败重试。
        assert!(server_read.read(&mut packet).await.unwrap() > 0);
    });
    let mut session = NetworkSession::open(
        proxy_target,
        profile.network_credentials().unwrap(),
        false,
        Arc::default(),
    )
    .await
    .unwrap()
    .unwrap();
    let pending = session
        .execute(
            "BEGIN; INSERT INTO dbspoke_probe (id) VALUES (2)",
            Arc::default(),
        )
        .await
        .unwrap();
    assert!(pending.error.is_none(), "{:?}", pending.error);
    assert!(session.in_transaction());
    drop_reply.send(()).unwrap();
    wait_for_armed.await.unwrap();
    let commit = tokio::time::timeout(
        Duration::from_secs(5),
        session.execute("COMMIT", Arc::default()),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(commit.outcome_unknown);
    assert!(!session.in_transaction());
    assert!(matches!(
        session.execute("SELECT 1", Arc::default()).await,
        Err(dbspoke_core::Error::ConnectionLost)
    ));
    proxy.await.unwrap();
    let stored = target
        .execute(
            profile.network_credentials().unwrap(),
            "SELECT COUNT(*) FROM dbspoke_probe WHERE id = 2",
            true,
            Arc::default(),
        )
        .await
        .unwrap();
    assert_eq!(stored.results[0].rows[0][0].display(), "1");
    let cleaned = target
        .execute(
            profile.network_credentials().unwrap(),
            "DELETE FROM dbspoke_probe WHERE id = 2",
            false,
            Arc::default(),
        )
        .await
        .unwrap();
    assert!(cleaned.error.is_none());
}

#[test]
fn refuses_unmarked_workspaces_without_overwriting_profiles() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workspace.sqlite3");
    Connection::open(&path).unwrap().execute_batch(
        "CREATE TABLE profiles (id TEXT PRIMARY KEY, name TEXT NOT NULL, path TEXT NOT NULL, read_only INTEGER NOT NULL);
         INSERT INTO profiles VALUES ('legacy', 'Existing profile', 'example.sqlite3', 1);",
    ).unwrap();
    assert!(Store::open(path.clone()).is_err());
    assert!(Store::open_for_agent(path.clone()).is_err());
    let db = Connection::open(path).unwrap();
    let value: String = db
        .query_row("SELECT path FROM profiles WHERE id='legacy'", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(value, "example.sqlite3");
    assert_eq!(
        db.prepare("SELECT * FROM profiles").unwrap().column_count(),
        4
    );
}

#[tokio::test]
#[ignore = "requires an isolated MySQL server with an empty dbspoke_ui database"]
async fn mysql_server_login_and_database_selection() {
    let url = std::env::var("DBSPOKE_TEST_MYSQL_URI").unwrap();
    let target = parse_network_dsn(&url, Some(Driver::Mysql)).unwrap().target;
    assert!(target.mysql_server());
    let dsn = parse_network_dsn(
        "ODBC:Server=localhost;Port=3306;UID=root;SSL_MODE=DISABLED",
        Some(Driver::Mysql),
    )
    .unwrap();
    assert!(dsn.target.mysql_server());
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path().join("workspace.sqlite3")).unwrap();
    let profile = store
        .save_network(
            None,
            NetworkInput {
                name: "mysql-server".into(),
                target: target.clone(),
                password: Some(std::env::var("DBSPOKE_TEST_MYSQL_PASSWORD").unwrap()),
                ssh_secret: None,
                read_only: false,
            },
        )
        .await
        .unwrap();
    let saved = store.get(&profile.id).unwrap();
    assert_eq!(saved.network.as_ref(), Some(&target));
    let result = check_mysql_server(&saved, target).await;
    store.delete(&profile.id).unwrap();
    result.unwrap();

    store.set_query_history_enabled(true).unwrap();
    let mut fixed = saved.clone();
    fixed.network.as_mut().unwrap().database = "dbspoke_ui".into();
    for (connection, schema, expected) in [
        (&saved, None, "mysql-server"),
        (&saved, Some("dbspoke_ui"), "mysql-server / dbspoke_ui"),
        (&fixed, None, "mysql-server / dbspoke_ui"),
    ] {
        store
            .record_query(
                connection,
                schema,
                dbspoke_core::QueryStatus::Completed,
                1,
                1,
            )
            .unwrap();
        let entries = store.query_history("mysql-server").unwrap();
        assert_eq!(
            serde_json::to_value(&entries[0]).unwrap()["target"],
            expected
        );
    }
}

async fn check_mysql_server(profile: &Profile, target: NetworkTarget) -> dbspoke_core::Result<()> {
    let credentials = || profile.network_credentials().unwrap();
    let db = "dbspoke_ui";
    let table = "server_login_probe";

    let output = target
        .execute(credentials(), "SELECT DATABASE()", false, Arc::default())
        .await?;
    assert!(matches!(output.results[0].rows[0][0], Cell::Null));
    assert!(
        target
            .schemas(credentials())
            .await?
            .iter()
            .any(|name| name == db)
    );
    assert!(target.schema_objects(credentials(), None).await?.is_empty());
    let mut session = NetworkSession::open_in_schema(
        target.clone(),
        credentials(),
        false,
        Arc::default(),
        Some(db),
    )
    .await?
    .unwrap();
    let output = session
        .execute(
            "SELECT DATABASE(); CREATE TABLE server_login_probe (id INT PRIMARY KEY)",
            Arc::default(),
        )
        .await?;
    assert!(output.error.is_none(), "{:?}", output.error);
    assert_eq!(output.results[0].rows[0][0].display(), db);
    assert!(
        target
            .schema_objects(credentials(), Some(db))
            .await?
            .iter()
            .any(|o| o.name == table)
    );
    assert_eq!(target.describe(credentials(), db, table).await?.len(), 1);
    assert!(!target.indexes(credentials(), db, table).await?.is_empty());
    let insert = serde_json::from_value(serde_json::json!({"kind":"insert","values":[{"column":0,"value":{"type":"integer","value":"1"}}]})).unwrap();
    assert_eq!(
        apply_network_changes(profile, db, table, &["id".into()], vec![insert]).await?,
        1
    );
    let page = target.browse(credentials(), db, table, 0, false).await?;
    assert_eq!(
        serde_json::to_value(page).unwrap()["rows"][0][0]["value"],
        "1"
    );
    let mut fixed = target.clone();
    fixed.database = db.into();
    assert_eq!(fixed.schemas(credentials()).await?, [db]);
    assert!(
        NetworkSession::open_in_schema(fixed, credentials(), false, Arc::default(), Some("mysql"))
            .await
            .is_err()
    );
    Ok(())
}
