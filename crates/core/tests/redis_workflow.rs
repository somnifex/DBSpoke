mod support;

use dbspoke_core::redis_store::{Bytes, Client, Target};
use dbspoke_core::{AdapterId, RedisInput, Store, TlsMode};
use redis::{AsyncCommands, cmd};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    time::timeout,
};
use zeroize::Zeroizing;

fn text(value: &str) -> Bytes {
    Bytes::Utf8(value.into())
}

#[tokio::test]
#[ignore = "requires an independent Redis 7.4 fixture on loopback port 36379"]
async fn reports_an_unknown_outcome_when_redis_write_ack_is_lost() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let proxy = tokio::spawn(async move {
        let (mut downstream, _) = listener.accept().await.unwrap();
        let mut upstream = TcpStream::connect("127.0.0.1:36379").await.unwrap();
        // DB 0 without authentication sends no handshake commands with CLIENT SETINFO disabled.
        let transfer = async {
            let mut bytes = [0; 4096];
            loop {
                let count = downstream.read(&mut bytes).await.unwrap();
                assert!(count > 0);
                upstream.write_all(&bytes[..count]).await.unwrap();
                let count = upstream.read(&mut bytes).await.unwrap();
                assert!(count > 0);
                if bytes[..count].starts_with(b"+OK") {
                    return;
                }
                downstream.write_all(&bytes[..count]).await.unwrap();
            }
        };
        timeout(std::time::Duration::from_secs(8), transfer)
            .await
            .unwrap();
    });
    let target = Target {
        host: "127.0.0.1".into(),
        port: proxy_port,
        database: 0,
        user: String::new(),
        tls: TlsMode::Disabled,
        ca_file: None,
    };
    let key = format!("dbspoke:lost-ack:{}", uuid::Uuid::new_v4());
    let mut client = Client::open(&target, Zeroizing::default(), false)
        .await
        .unwrap();
    let error = client
        .create_string(text(&key), text("applied"), Some(60_000))
        .await
        .unwrap_err();
    proxy.await.unwrap();
    assert!(matches!(error, dbspoke_core::Error::RedisWriteUnknown));
    let mut fixture = redis::Client::open("redis://127.0.0.1:36379/")
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    assert_eq!(fixture.get::<_, String>(&key).await.unwrap(), "applied");
    let _: usize = fixture.del(&key).await.unwrap();
}

#[tokio::test]
#[ignore = "requires an independent Redis 7.4 fixture on loopback port 36379"]
async fn deletes_whole_redis_keys_with_a_watched_confirmation() {
    let fixture_url = "redis://127.0.0.1:36379/";
    let mut fixture = redis::Client::open(fixture_url)
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let mut target = Target {
        host: "127.0.0.1".into(),
        port: 36379,
        database: 0,
        user: String::new(),
        tls: TlsMode::Disabled,
        ca_file: None,
    };
    let key = format!("dbspoke:whole-key:{}", uuid::Uuid::new_v4());
    let large = vec![b'x'; 2 * 1024 * 1024];
    for (name, kind, arguments) in [
        ("SET", "string", vec![large.as_slice()]),
        ("HSET", "hash", vec![b"field".as_slice(), large.as_slice()]),
        ("RPUSH", "list", vec![b"one".as_slice(), b"two"]),
        ("SADD", "set", vec![b"one".as_slice(), b"two"]),
        ("ZADD", "zset", vec![b"1".as_slice(), b"member"]),
        ("XADD", "stream", vec![b"*".as_slice(), b"field", b"value"]),
    ] {
        let _: redis::Value = cmd(name)
            .arg(&key)
            .arg(arguments)
            .query_async(&mut fixture)
            .await
            .unwrap();
        let (pending, actual_kind) = Client::open(&target, Zeroizing::default(), false)
            .await
            .unwrap()
            .prepare_delete(text(&key), None, None)
            .await
            .unwrap();
        assert_eq!(actual_kind, kind);
        assert!(fixture.exists::<_, bool>(&key).await.unwrap());
        pending.commit().await.unwrap();
        assert!(!fixture.exists::<_, bool>(&key).await.unwrap());
    }

    let _: () = fixture.set(&key, "original").await.unwrap();
    let read_only = Client::open(&target, Zeroizing::default(), true)
        .await
        .unwrap();
    assert!(
        matches!(read_only.prepare_delete(text(&key), Some("string"), None).await,
        Err(error) if error.to_string().contains("只读"))
    );
    let client = Client::open(&target, Zeroizing::default(), false)
        .await
        .unwrap();
    assert!(
        matches!(client.prepare_delete(text(&key), Some("hash"), None).await,
        Err(error) if error.to_string().contains("已变化"))
    );
    let client = Client::open(&target, Zeroizing::default(), false)
        .await
        .unwrap();
    assert!(matches!(
        client.prepare_delete(text(&key), Some("string"), Some(text("previous"))).await,
        Err(error) if error.to_string().contains("已变化")
    ));
    let (pending, _) = Client::open(&target, Zeroizing::default(), false)
        .await
        .unwrap()
        .prepare_delete(text(&key), Some("string"), None)
        .await
        .unwrap();
    drop(pending);
    assert_eq!(fixture.get::<_, String>(&key).await.unwrap(), "original");
    let (pending, _) = Client::open(&target, Zeroizing::default(), false)
        .await
        .unwrap()
        .prepare_delete(text(&key), Some("string"), None)
        .await
        .unwrap();
    let _: usize = fixture.del(&key).await.unwrap();
    let _: () = fixture.set(&key, "original").await.unwrap();
    assert!(
        pending
            .commit()
            .await
            .unwrap_err()
            .to_string()
            .contains("已变化")
    );
    assert_eq!(fixture.get::<_, String>(&key).await.unwrap(), "original");

    let _: bool = fixture.pexpire(&key, 500).await.unwrap();
    let (pending, _) = Client::open(&target, Zeroizing::default(), false)
        .await
        .unwrap()
        .prepare_delete(text(&key), Some("string"), None)
        .await
        .unwrap();
    timeout(std::time::Duration::from_secs(4), async {
        while fixture.exists::<_, bool>(&key).await.unwrap() {
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        pending
            .commit()
            .await
            .unwrap_err()
            .to_string()
            .contains("已变化")
    );

    let _: () = fixture.set(&key, "original").await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    target.port = listener.local_addr().unwrap().port();
    let proxy = tokio::spawn(async move {
        let (downstream, _) = listener.accept().await.unwrap();
        let upstream = TcpStream::connect("127.0.0.1:36379").await.unwrap();
        let (mut requests, mut replies) = downstream.into_split();
        let (server_replies, mut server_requests) = upstream.into_split();
        let relay_requests = tokio::spawn(async move {
            let _ = tokio::io::copy(&mut requests, &mut server_requests).await;
        });
        let mut reader = BufReader::new(server_replies);
        let mut frame = Vec::new();
        timeout(std::time::Duration::from_secs(8), async {
            loop {
                frame.clear();
                assert!(reader.read_until(b'\n', &mut frame).await.unwrap() > 0);
                if frame == b"*1\r\n" {
                    frame.clear();
                    reader.read_until(b'\n', &mut frame).await.unwrap();
                    assert_eq!(frame, b":1\r\n");
                    return;
                }
                replies.write_all(&frame).await.unwrap();
            }
        })
        .await
        .unwrap();
        relay_requests.abort();
    });
    let (pending, _) = Client::open(&target, Zeroizing::default(), false)
        .await
        .unwrap()
        .prepare_delete(text(&key), Some("string"), None)
        .await
        .unwrap();
    assert!(matches!(
        pending.commit().await,
        Err(dbspoke_core::Error::RedisWriteUnknown)
    ));
    proxy.await.unwrap();
    assert!(!fixture.exists::<_, bool>(&key).await.unwrap());
}

#[tokio::test]
#[ignore = "requires the loopback Redis TLS fixture and DBSPOKE_TEST_REDIS_CA"]
async fn verifies_redis_private_ca_and_server_identity() {
    let ca = std::env::var_os("DBSPOKE_TEST_REDIS_CA").expect("set the fixture CA path");
    let mut target = Target {
        host: "127.0.0.1".into(),
        port: 36380,
        database: 0,
        user: String::new(),
        tls: TlsMode::Verified,
        ca_file: None,
    };
    assert!(
        Client::open(&target, Zeroizing::default(), true)
            .await
            .is_err()
    );
    target.ca_file = Some(ca.into());
    Client::open(&target, Zeroizing::default(), true)
        .await
        .unwrap()
        .test()
        .await
        .unwrap();
    target.host = "localhost".into();
    assert!(
        Client::open(&target, Zeroizing::default(), true)
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires an independent Redis 7.4 fixture on loopback port 36379"]
async fn browses_and_edits_redis_keys_with_saved_credentials() {
    let mut fixture = redis::Client::open("redis://127.0.0.1:36379/")
        .unwrap()
        .get_multiplexed_async_connection()
        .await
        .unwrap();
    let seed = format!("dbspoke:{}", uuid::Uuid::new_v4());
    let password = uuid::Uuid::new_v4().to_string();
    let key = format!("{seed}:string");
    let hash = format!("{seed}:hash");
    let list = format!("{seed}:list");
    let set = format!("{seed}:set");
    let zset = format!("{seed}:zset");
    let stream = format!("{seed}:stream");
    let outside = format!("outside:{seed}");
    let _: () = cmd("ACL")
        .arg("SETUSER")
        .arg(&seed)
        .arg("on")
        .arg(format!(">{password}"))
        .arg(format!("~{seed}:*"))
        .arg(&[
            "+ping",
            "+scan",
            "+type",
            "+pttl",
            "+pexpiretime",
            "+pexpire",
            "+persist",
            "+strlen",
            "+getrange",
            "+hscan",
            "+hget",
            "+hstrlen",
            "+hset",
            "+hdel",
            "+lrange",
            "+lindex",
            "+lpos",
            "+lset",
            "+lrem",
            "+rpush",
            "+rpushx",
            "+eval",
            "+sscan",
            "+sismember",
            "+sadd",
            "+srem",
            "+zrange",
            "+zscore",
            "+zadd",
            "+zrem",
            "+xrange",
            "+xadd",
            "+xdel",
            "+set",
            "+unlink",
            "+watch",
            "+multi",
            "+exec",
        ])
        .query_async(&mut fixture)
        .await
        .unwrap();
    let _: () = fixture.set(&outside, "outside").await.unwrap();
    let _: () = fixture.hset(&hash, "字段", "值").await.unwrap();
    let _: () = fixture
        .rpush(&list, (0..101).collect::<Vec<_>>())
        .await
        .unwrap();
    let _: () = fixture.sadd(&set, "成员").await.unwrap();
    let _: () = fixture.zadd(&zset, "成员", 1.25).await.unwrap();
    for sequence in 0..101 {
        let _: String = cmd("XADD")
            .arg(&stream)
            .arg(format!("1-{sequence}"))
            .arg("字段")
            .arg("值")
            .query_async(&mut fixture)
            .await
            .unwrap();
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workspace.sqlite3");
    let store = Store::open(path.clone()).unwrap();
    support::allow_query_grants(&store);
    let target = Target {
        host: "127.0.0.1".into(),
        port: 36379,
        database: 0,
        user: seed.clone(),
        tls: TlsMode::Disabled,
        ca_file: None,
    };
    let input = |password: Option<&str>, read_only| RedisInput {
        name: "Redis 测试".into(),
        read_only,
        target: target.clone(),
        password: password.map(str::to_owned),
    };
    let denied = store
        .test_redis(None, input(Some("wrong"), false))
        .await
        .unwrap_err()
        .to_string();
    assert!(denied.contains("认证"), "{denied}");
    let profile = store
        .save_redis(None, input(Some(&password), false))
        .await
        .unwrap();
    assert_eq!(profile.adapter().id, AdapterId::Redis);
    assert!(profile.adapter().agent_structure && profile.adapter().agent_query_by_name);
    assert!(!serde_json::to_string(&profile).unwrap().contains(&password));
    let store = Store::open(path).unwrap();
    support::allow_query_grants(&store);
    let mut saved = store.get(&profile.id).unwrap();
    let duplicate = store.duplicate(&profile.id).await.unwrap();
    store.delete(&duplicate.id).unwrap();
    let mut client = Client::from_profile(&saved).await.unwrap();
    let mut cursor = "0".to_owned();
    let pattern = text(&format!("{seed}:*"));
    let mut keys = Vec::new();
    loop {
        let page = client.keys(&cursor, Some(pattern.clone())).await.unwrap();
        keys.extend(page.keys);
        let Some(next) = page.next_cursor else { break };
        cursor = next;
    }
    assert!(keys.contains(&text(&hash)));
    let connection = redis::parse_redis_url("redis://127.0.0.1:36379/").unwrap();
    let mut restricted = redis::Client::open(
        redis::IntoConnectionInfo::into_connection_info(connection)
            .unwrap()
            .set_redis_settings(
                redis::RedisConnectionInfo::default()
                    .set_username(&seed)
                    .set_password(&password)
                    .set_skip_set_lib_name(),
            ),
    )
    .unwrap()
    .get_multiplexed_async_connection()
    .await
    .unwrap();
    let mut cursor = "0".to_owned();
    let mut outside_visible = false;
    loop {
        let (next, keys): (u64, Vec<String>) = cmd("SCAN")
            .arg(&cursor)
            .arg("MATCH")
            .arg(&outside)
            .query_async(&mut restricted)
            .await
            .unwrap();
        outside_visible |= keys.contains(&outside);
        let page = client.keys(&cursor, Some(text(&outside))).await.unwrap();
        assert!(page.keys.is_empty());
        if next == 0 {
            break;
        }
        cursor = next.to_string();
    }
    assert!(
        outside_visible,
        "Redis 7.4 SCAN exposes key names outside the key ACL"
    );
    assert!(client.read(text(&outside), "0").await.is_err());
    {
        use dbspoke_core::agent::{ObjectGrant, RecordsRequest, Session};
        use zeroize::Zeroizing;

        let _: () = fixture.set(&key, "初始值").await.unwrap();
        let grant = |name: &str| ObjectGrant {
            name: name.into(),
            schema: None,
            fields: vec!["value".into()],
            query: true,
        };
        assert!(
            store
                .pair_agent("Unconfirmed".into(), saved.id.clone(), vec![grant(&key)])
                .await
                .is_err()
        );
        assert!(
            store
                .pair_agent_with_binding(
                    "Outside".into(),
                    saved.id.clone(),
                    vec![grant(&outside)],
                    true
                )
                .await
                .is_err()
        );
        assert!(
            store
                .pair_agent_with_binding("Hash".into(), saved.id.clone(), vec![grant(&hash)], true)
                .await
                .is_err()
        );
        let pairing = store
            .pair_agent_with_binding("By name".into(), saved.id.clone(), vec![grant(&key)], true)
            .await
            .unwrap();
        let session = Session::new(
            store.clone(),
            pairing.grant.id.clone(),
            Zeroizing::new(pairing.token),
        );
        let mut request = RecordsRequest {
            connection: saved.id.clone(),
            object: key.clone(),
            schema: None,
            fields: vec!["value".into()],
            equals: vec![],
            sort: vec![],
            limit: None,
            cursor: None,
        };
        let objects = session.objects(&saved.id).await.unwrap();
        assert_eq!(objects.len(), 1);
        assert_eq!(objects[0].name, key);
        assert_eq!(
            session.describe(&saved.id, None, &key).await.unwrap()[0].name,
            "value"
        );
        assert_eq!(
            session.read(&request, 0).await.unwrap().rows[0][0].display(),
            "初始值"
        );
        request.fields = vec!["ttl".into()];
        assert!(session.read(&request, 0).await.is_err());
        request.fields = vec!["value".into()];
        request.object = outside.clone();
        assert!(session.read(&request, 0).await.is_err());
        request.object = key.clone();
        let _: () = fixture.del(&key).await.unwrap();
        assert!(session.objects(&saved.id).await.unwrap().is_empty());
        assert!(session.read(&request, 0).await.is_err());
        let _: () = fixture.hset(&key, "field", "other type").await.unwrap();
        assert!(session.objects(&saved.id).await.unwrap().is_empty());
        assert!(session.read(&request, 0).await.is_err());
        let _: () = fixture.set(&key, "替换值").await.unwrap();
        assert_eq!(
            session.read(&request, 0).await.unwrap().rows[0][0].display(),
            "替换值"
        );
        let _: () = fixture.set(&key, vec![b'x'; 256 * 1024 + 1]).await.unwrap();
        assert!(session.read(&request, 0).await.is_err());
        let _: () = fixture.set(&key, "").await.unwrap();
        assert_eq!(
            session.read(&request, 0).await.unwrap().rows[0][0].display(),
            ""
        );
        store.revoke_agent(&pairing.grant.id).unwrap();
        assert!(session.read(&request, 0).await.is_err());

        let scan_hash = format!("{seed}:agent-hash");
        let scan_set = format!("{seed}:agent-set");
        let _: () = fixture
            .hset_multiple(&scan_hash, &[("a", "one"), ("b", "two"), ("c", "three")])
            .await
            .unwrap();
        let _: () = fixture
            .sadd(&scan_set, ["one", "two", "three"].as_slice())
            .await
            .unwrap();
        let binary_member = [0xff, 0x00];
        let _: () = fixture
            .zadd(&zset, binary_member.as_slice(), -2.0)
            .await
            .unwrap();
        let _: String = cmd("XADD")
            .arg(&stream)
            .arg("2-0")
            .arg("duplicate")
            .arg("first")
            .arg("duplicate")
            .arg(binary_member.as_slice())
            .query_async(&mut fixture)
            .await
            .unwrap();
        let grants = [
            (&scan_hash, vec!["field"]),
            (&scan_set, vec!["member"]),
            (&list, vec!["position", "item"]),
            (&zset, vec!["sorted_member", "score"]),
            (&stream, vec!["id", "entries"]),
        ];
        let collection = store
            .create_pairing(
                "Redis collections".into(),
                saved.id.clone(),
                grants
                    .iter()
                    .map(|(name, fields)| ObjectGrant {
                        name: name.to_string(),
                        schema: None,
                        fields: fields.iter().map(ToString::to_string).collect(),
                        query: true,
                    })
                    .collect(),
                true,
                None,
                dbspoke_core::agent::policy::PairOptions {
                    page_kib: Some(1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let collections = Session::new(
            store.clone(),
            collection.grant.id.clone(),
            Zeroizing::new(collection.token),
        );
        assert_eq!(
            collections.objects(&saved.id).await.unwrap().len(),
            grants.len()
        );
        for (name, fields) in grants {
            request.object = name.clone();
            request.fields = fields.iter().map(ToString::to_string).collect();
            request.limit = Some(1);
            let page = collections.read(&request, 0).await.unwrap();
            assert!(page.has_more);
            assert_eq!(page.rows.len(), 1);
            let next = collections
                .read_at_revision(&request, 1, page.source_revision.as_deref())
                .await
                .unwrap();
            assert_eq!(next.rows.len(), 1);
            assert_ne!(
                serde_json::to_value(&page.rows).unwrap(),
                serde_json::to_value(&next.rows).unwrap()
            );
            if name == &scan_hash || name == &scan_set {
                let last = collections
                    .read_at_revision(&request, 2, next.source_revision.as_deref())
                    .await
                    .unwrap();
                assert_eq!(last.rows.len(), 1);
                assert!(!last.has_more);
                let returned = [page, next, last].map(|page| page.rows[0][0].display().to_owned());
                let expected = if name == &scan_hash {
                    ["a", "b", "c"]
                } else {
                    ["one", "two", "three"]
                };
                assert!(
                    expected
                        .iter()
                        .all(|value| returned.iter().any(|row| row == value))
                );
            } else if name == &list {
                assert_eq!(page.rows[0][0].display(), "0");
                assert_eq!(next.rows[0][0].display(), "1");
            } else if name == &zset {
                assert_eq!(page.rows[0][0].display(), "0xff00");
                assert_eq!(page.rows[0][1].display(), "-2");
                assert!(!next.has_more);
            } else {
                assert_eq!(page.rows[0][0].display(), "1-0");
                assert_eq!(next.rows[0][0].display(), "1-1");
                let last = collections
                    .read_at_revision(&request, 101, Some("stream:1-100/0"))
                    .await
                    .unwrap();
                assert_eq!(last.rows[0][0].display(), "2-0");
                let entries: serde_json::Value =
                    serde_json::from_str(last.rows[0][1].display()).unwrap();
                assert_eq!(entries[0][0]["value"], "duplicate");
                assert_eq!(entries[1][0]["value"], "duplicate");
                assert_eq!(
                    entries[1][1],
                    serde_json::json!({"type":"blob","value":"0xff00"})
                );
            }
        }
        // 数据量先于行数耗尽时，原生 Stream 游标仍须停在最后一条已交付的记录。
        for id in ["3-0", "4-0", "5-0"] {
            let _: String = cmd("XADD")
                .arg(&stream)
                .arg(id)
                .arg("payload")
                .arg("字".repeat(200))
                .query_async(&mut fixture)
                .await
                .unwrap();
        }
        request.object = stream.clone();
        request.fields = vec!["id".into(), "entries".into()];
        request.limit = Some(20);
        let mut cursor = Some("stream:2-0/0".to_owned());
        for (position, expected) in [(102, "3-0"), (103, "4-0"), (104, "5-0")] {
            let page = collections
                .read_at_revision(&request, position, cursor.as_deref())
                .await
                .unwrap();
            assert_eq!(page.rows.len(), 1);
            assert_eq!(page.rows[0][0].display(), expected);
            assert!(serde_json::to_vec(&page.rows).unwrap().len() <= 1024);
            assert_eq!(page.has_more, expected != "5-0");
            cursor = page.source_revision;
        }
        let _: usize = cmd("XDEL")
            .arg(&stream)
            .arg(&["3-0", "4-0", "5-0"])
            .query_async(&mut fixture)
            .await
            .unwrap();
        request.limit = Some(1);
        request.object = scan_hash.clone();
        request.fields = vec!["field_value".into()];
        assert!(collections.read(&request, 0).await.is_err());
        let _: () = cmd("ACL")
            .arg("SETUSER")
            .arg(&seed)
            .arg("-hscan")
            .query_async(&mut fixture)
            .await
            .unwrap();
        request.fields = vec!["field".into()];
        assert!(collections.read(&request, 0).await.is_err());
        let _: () = cmd("ACL")
            .arg("SETUSER")
            .arg(&seed)
            .arg("+hscan")
            .query_async(&mut fixture)
            .await
            .unwrap();
        let _: () = fixture.del((&scan_hash, &scan_set)).await.unwrap();
        let _: () = fixture.zrem(&zset, binary_member.as_slice()).await.unwrap();
        let _: usize = cmd("XDEL")
            .arg(&stream)
            .arg("2-0")
            .query_async(&mut fixture)
            .await
            .unwrap();
        store.revoke_agent(&collection.grant.id).unwrap();
        assert!(collections.read(&request, 0).await.is_err());

        let pair = store
            .pair_agent_with_binding(
                "Bound to credential".into(),
                saved.id.clone(),
                vec![grant(&key)],
                true,
            )
            .await
            .unwrap();
        saved = store
            .save_redis(Some(saved.id.clone()), input(Some(&password), false))
            .await
            .unwrap();
        assert!(
            store
                .authenticate_agent(&pair.grant.id, &pair.token)
                .is_err()
        );
        let _: () = fixture.del(&key).await.unwrap();
    }
    assert_eq!(
        client.read(text(&hash), "0").await.unwrap().rows,
        vec![vec![text("字段"), text("值")]]
    );
    assert_eq!(
        client.read(text(&set), "0").await.unwrap().rows,
        vec![vec![text("成员")]]
    );
    assert_eq!(
        client.read(text(&zset), "0").await.unwrap().rows,
        vec![vec![text("成员"), text("1.25")]]
    );
    let first = client.read(text(&list), "0").await.unwrap();
    assert_eq!(first.rows.len(), 100);
    assert_eq!(
        client
            .read(text(&list), first.next_cursor.as_deref().unwrap())
            .await
            .unwrap()
            .rows,
        vec![vec![text("100")]]
    );
    let first = client.read(text(&stream), "0").await.unwrap();
    assert_eq!(first.rows.len(), 100);
    assert_eq!(first.rows[0], vec![text("1-0"), text("字段"), text("值")]);
    let last = client
        .read(text(&stream), first.next_cursor.as_deref().unwrap())
        .await
        .unwrap();
    assert_eq!(
        last.rows,
        vec![vec![text("1-100"), text("字段"), text("值")]]
    );
    assert!(last.next_cursor.is_none());
    let reopen = || Client::from_profile(&saved);
    let new_list = format!("{seed}:new-list");
    for (value, new_key) in [("重复", true), ("中间", false), ("重复", false)] {
        reopen()
            .await
            .unwrap()
            .append_list(text(&new_list), text(value), new_key)
            .await
            .unwrap();
    }
    reopen()
        .await
        .unwrap()
        .update_list_item(text(&new_list), "1", text("中间"), text("更新"))
        .await
        .unwrap();
    let stale = reopen()
        .await
        .unwrap()
        .delete_list_item(text(&new_list), "1", text("中间"))
        .await
        .unwrap_err();
    assert!(stale.to_string().contains("已变化"));
    let _: () = cmd("ACL")
        .arg("SETUSER")
        .arg(&seed)
        .arg("-lrem")
        .query_async(&mut fixture)
        .await
        .unwrap();
    let denied = reopen()
        .await
        .unwrap()
        .delete_list_item(text(&new_list), "1", text("更新"))
        .await
        .unwrap_err();
    assert!(denied.to_string().contains("权限不足"));
    let values: Vec<String> = fixture.lrange(&new_list, 0, -1).await.unwrap();
    assert_eq!(values, ["重复", "更新", "重复"]);
    let _: () = cmd("ACL")
        .arg("SETUSER")
        .arg(&seed)
        .arg("+lrem")
        .query_async(&mut fixture)
        .await
        .unwrap();
    reopen()
        .await
        .unwrap()
        .delete_list_item(text(&new_list), "2", text("重复"))
        .await
        .unwrap();
    let values: Vec<String> = fixture.lrange(&new_list, 0, -1).await.unwrap();
    assert_eq!(values, ["重复", "更新"]);
    let expiry = client
        .read(text(&new_list), "0")
        .await
        .unwrap()
        .expiry
        .unwrap();
    assert_eq!(expiry, "-1");
    reopen()
        .await
        .unwrap()
        .change_expiry(text(&new_list), "list", &expiry, Some(60_000))
        .await
        .unwrap();
    let expires_at = client
        .read(text(&new_list), "0")
        .await
        .unwrap()
        .expiry
        .unwrap();
    assert_ne!(expires_at, "-1");
    let rejected = reopen()
        .await
        .unwrap()
        .change_expiry(text(&new_list), "list", &expiry, None)
        .await
        .unwrap_err();
    assert!(rejected.to_string().contains("到期时间已变化"));
    reopen()
        .await
        .unwrap()
        .change_expiry(text(&new_list), "list", &expires_at, None)
        .await
        .unwrap();
    let ttl: i64 = fixture.pttl(&new_list).await.unwrap();
    assert_eq!(ttl, -1);
    let new_set = format!("{seed}:new-set");
    let member = Bytes::Hex("00ff".into());
    reopen()
        .await
        .unwrap()
        .change_set_member(text(&new_set), member.clone(), false, true)
        .await
        .unwrap();
    assert!(
        fixture
            .sismember::<_, _, bool>(&new_set, &[0_u8, 255][..])
            .await
            .unwrap()
    );
    let rejected = reopen()
        .await
        .unwrap()
        .change_set_member(text(&new_set), member.clone(), false, false)
        .await
        .unwrap_err();
    assert!(rejected.to_string().contains("已变化"));
    reopen()
        .await
        .unwrap()
        .change_set_member(text(&new_set), member, true, false)
        .await
        .unwrap();
    assert!(!fixture.exists::<_, bool>(&new_set).await.unwrap());
    let new_sorted = format!("{seed}:new-sorted");
    let member = Bytes::Hex("00ff".into());
    reopen()
        .await
        .unwrap()
        .change_sorted_member(
            text(&new_sorted),
            member.clone(),
            None,
            Some("-1.25".into()),
            true,
        )
        .await
        .unwrap();
    let score: f64 = fixture.zscore(&new_sorted, &[0_u8, 255][..]).await.unwrap();
    assert_eq!(score, -1.25);
    let rejected = reopen()
        .await
        .unwrap()
        .change_sorted_member(
            text(&new_sorted),
            member.clone(),
            Some("0".into()),
            Some("1".into()),
            false,
        )
        .await
        .unwrap_err();
    assert!(rejected.to_string().contains("已变化"));
    let rejected = reopen()
        .await
        .unwrap()
        .change_sorted_member(
            text(&new_sorted),
            member.clone(),
            Some("-1.25".into()),
            Some("NaN".into()),
            false,
        )
        .await
        .unwrap_err();
    assert!(rejected.to_string().contains("分数"));
    reopen()
        .await
        .unwrap()
        .change_sorted_member(
            text(&new_sorted),
            member.clone(),
            Some("-1.25".into()),
            Some("+inf".into()),
            false,
        )
        .await
        .unwrap();
    let score: f64 = fixture.zscore(&new_sorted, &[0_u8, 255][..]).await.unwrap();
    assert_eq!(score, f64::INFINITY);
    reopen()
        .await
        .unwrap()
        .change_sorted_member(text(&new_sorted), member, Some("inf".into()), None, false)
        .await
        .unwrap();
    assert!(!fixture.exists::<_, bool>(&new_sorted).await.unwrap());

    let new_stream = format!("{seed}:new-stream");
    let fields = vec![
        (text("字段"), text("值")),
        (text("字段"), Bytes::Hex("00ff".into())),
    ];
    reopen()
        .await
        .unwrap()
        .append_stream(text(&new_stream), fields.clone(), true)
        .await
        .unwrap();
    assert!(
        reopen()
            .await
            .unwrap()
            .append_stream(text(&new_stream), fields.clone(), true)
            .await
            .is_err()
    );
    reopen()
        .await
        .unwrap()
        .append_stream(text(&new_stream), fields, false)
        .await
        .unwrap();
    let count: usize = cmd("XLEN")
        .arg(&new_stream)
        .query_async(&mut fixture)
        .await
        .unwrap();
    assert_eq!(count, 2);
    let first = client
        .read(text(&new_stream), "0")
        .await
        .unwrap()
        .rows
        .remove(0);
    assert_eq!(
        &first[1..],
        &[
            text("字段"),
            text("值"),
            text("字段"),
            Bytes::Hex("00ff".into())
        ]
    );
    let mut stale = first.clone();
    stale[2] = text("陈旧值");
    assert!(
        reopen()
            .await
            .unwrap()
            .delete_stream_entry(text(&new_stream), stale)
            .await
            .unwrap_err()
            .to_string()
            .contains("已变化")
    );
    reopen()
        .await
        .unwrap()
        .delete_stream_entry(text(&new_stream), first)
        .await
        .unwrap();
    let count: usize = cmd("XLEN")
        .arg(&new_stream)
        .query_async(&mut fixture)
        .await
        .unwrap();
    assert_eq!(count, 1);
    let binary = Bytes::Hex("00ff0d".into());
    client
        .create_string(text(&key), binary.clone(), Some(60_000))
        .await
        .unwrap();
    assert!(
        client
            .create_string(text(&key), text("duplicate"), None)
            .await
            .is_err()
    );
    let value = client.read(text(&key), "0").await.unwrap();
    assert!(value.string_editable);
    assert_eq!(value.rows, vec![vec![binary.clone()]]);
    let ttl = value.ttl_ms.unwrap().parse::<u64>().unwrap();
    let mut read_only = Client::open(&target, Zeroizing::new(password.clone()), true)
        .await
        .unwrap();
    assert!(
        read_only
            .create_string(text(&key), text("denied"), None)
            .await
            .unwrap_err()
            .to_string()
            .contains("只读")
    );
    assert!(
        Client::from_profile(&saved)
            .await
            .unwrap()
            .change_string(text(&key), text("stale"), text("lost"))
            .await
            .unwrap_err()
            .to_string()
            .contains("已变化")
    );
    Client::from_profile(&saved)
        .await
        .unwrap()
        .change_string(text(&key), binary, text("更新"))
        .await
        .unwrap();
    let actual: Vec<u8> = fixture.get(&key).await.unwrap();
    assert_eq!(actual, "更新".as_bytes());
    let preserved: u64 = fixture.pttl(&key).await.unwrap();
    assert!(preserved > 0 && preserved <= ttl);
    let (pending, kind) = Client::from_profile(&saved)
        .await
        .unwrap()
        .prepare_delete(text(&key), Some("string"), None)
        .await
        .unwrap();
    assert_eq!(kind, "string");
    pending.commit().await.unwrap();
    assert!(!fixture.exists::<_, bool>(&key).await.unwrap());
    let field = text("字段");
    assert!(
        Client::from_profile(&saved)
            .await
            .unwrap()
            .change_hash_field(text(&hash), field.clone(), None, Some(text("覆盖")), true)
            .await
            .is_err()
    );
    Client::from_profile(&saved)
        .await
        .unwrap()
        .change_hash_field(
            text(&hash),
            field.clone(),
            Some(text("值")),
            Some(text("新值")),
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        fixture.hget::<_, _, String>(&hash, "字段").await.unwrap(),
        "新值"
    );
    Client::from_profile(&saved)
        .await
        .unwrap()
        .change_hash_field(text(&hash), field.clone(), Some(text("新值")), None, false)
        .await
        .unwrap();
    assert!(!fixture.exists::<_, bool>(&hash).await.unwrap());
    assert!(
        Client::from_profile(&saved)
            .await
            .unwrap()
            .change_hash_field(text(&hash), field.clone(), None, Some(text("值")), false)
            .await
            .is_err()
    );
    Client::from_profile(&saved)
        .await
        .unwrap()
        .change_hash_field(text(&hash), field, None, Some(text("首个值")), true)
        .await
        .unwrap();
    assert_eq!(
        fixture.hget::<_, _, String>(&hash, "字段").await.unwrap(),
        "首个值"
    );
    store.delete(&saved.id).unwrap();
    let _: () = fixture
        .del((
            &hash,
            &list,
            &set,
            &zset,
            &stream,
            &outside,
            &new_stream,
            &new_list,
        ))
        .await
        .unwrap();
    let _: usize = cmd("ACL")
        .arg("DELUSER")
        .arg(&seed)
        .query_async(&mut fixture)
        .await
        .unwrap();
}
