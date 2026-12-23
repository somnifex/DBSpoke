//! 真实 DM8 集成测试。
//!
//! 数据库用例由 `integration-dm8` feature 启用，不使用 `#[ignore]`。
//!
//! ```bash
//! export DM_DATABASE_URL='dm://SYSDBA:SYSDBA@127.0.0.1:5236'
//! just test-integration
//! ```

mod common;

#[cfg(feature = "integration-dm8")]
use sqlx_core::acquire::Acquire;
use sqlx_core::connection::ConnectOptions;
#[cfg(feature = "integration-dm8")]
use sqlx_core::connection::Connection;
#[cfg(feature = "integration-dm8")]
use sqlx_core::query::query;
#[cfg(feature = "integration-dm8")]
use sqlx_core::row::Row;
use sqlx_dameng::DmConnectOptions;
#[cfg(feature = "integration-dm8")]
use sqlx_dameng::{Dameng, DmPool};

#[cfg(feature = "integration-dm8")]
fn require_db() -> String {
    common::init_tracing();
    common::database_url().expect("DM_DATABASE_URL must be set for ignored integration tests")
}

/// 不依赖真实库：无 `tls` feature 时 ssl=true 应给出明确配置错误。
#[tokio::test]
async fn ssl_option_requires_tls_implementation() {
    common::init_tracing();
    let opts = DmConnectOptions::new("127.0.0.1", 5236, "u", "p").ssl(true);
    let err = opts
        .connect()
        .await
        .expect_err("TLS must not silently downgrade");
    let msg = err.to_string();
    assert!(
        msg.contains("tls") || msg.contains("TLS") || msg.contains("ssl"),
        "unexpected error: {msg}"
    );
}

#[cfg(feature = "integration-dm8")]
#[tokio::test]
async fn connect_ping_select_one() {
    let url = require_db();
    let mut conn = DmConnectOptions::from_url_str(&url)
        .expect("parse url")
        .connect()
        .await
        .expect("connect");

    conn.ping().await.expect("ping");

    let row = query::<Dameng>("SELECT 1 FROM DUAL")
        .fetch_one(&mut conn)
        .await
        .expect("SELECT 1");
    let v: i32 = row.try_get(0).expect("col0");
    assert_eq!(v, 1);

    conn.close().await.expect("close");
}

#[cfg(feature = "integration-dm8")]
#[tokio::test]
async fn utf8_text_is_sent_as_utf8_bytes() {
    let pool = DmPool::connect(&require_db()).await.expect("pool");

    let hex: String = query::<Dameng>("SELECT RAWTOHEX(CAST(? AS VARCHAR(100))) FROM DUAL")
        .bind("系统根节点")
        .fetch_one(&pool)
        .await
        .expect("encoding probe")
        .try_get(0)
        .expect("hex value");

    assert_eq!(hex, "E7B3BBE7BB9FE6A0B9E88A82E782B9");
}

#[cfg(feature = "integration-dm8")]
#[tokio::test]
async fn pool_crud_and_bind() {
    let url = require_db();
    let pool = DmPool::connect(&url).await.expect("pool connect");

    query::<Dameng>(
        "CREATE TABLE IF NOT EXISTS sqlx_dm_it_crud (
            id INT PRIMARY KEY,
            name VARCHAR(64)
        )",
    )
    .execute(&pool)
    .await
    .expect("create table");

    let _ = query::<Dameng>("DELETE FROM sqlx_dm_it_crud WHERE id IN (1, 2)")
        .execute(&pool)
        .await;

    let inserted = query::<Dameng>("INSERT INTO sqlx_dm_it_crud(id, name) VALUES(?, ?)")
        .bind(1_i32)
        .bind("alice")
        .execute(&pool)
        .await
        .expect("insert");
    assert!(inserted.rows_affected() >= 1);

    let row = query::<Dameng>("SELECT id, name FROM sqlx_dm_it_crud WHERE id = ?")
        .bind(1_i32)
        .fetch_one(&pool)
        .await
        .expect("select");
    let id: i32 = row.try_get(0).unwrap();
    let name: String = row.try_get(1).unwrap();
    assert_eq!((id, name.as_str()), (1, "alice"));

    query::<Dameng>("INSERT INTO sqlx_dm_it_crud(id, name) VALUES(?, ?)")
        .bind(2_i32)
        .bind("carol")
        .execute(&pool)
        .await
        .expect("insert second row");
    let rows = query::<Dameng>("SELECT id, name FROM sqlx_dm_it_crud WHERE id >= ? ORDER BY id")
        .bind(1_i32)
        .fetch_all(&pool)
        .await
        .expect("multi-row parameterized select");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].try_get::<i32, _>(0).unwrap(), 1);
    assert_eq!(rows[1].try_get::<i32, _>(0).unwrap(), 2);
    assert_eq!(rows[1].try_get::<String, _>(1).unwrap(), "carol");

    query::<Dameng>("UPDATE sqlx_dm_it_crud SET name = ? WHERE id = ?")
        .bind("bob")
        .bind(1_i32)
        .execute(&pool)
        .await
        .expect("update");

    let name: String = query::<Dameng>("SELECT name FROM sqlx_dm_it_crud WHERE id = ?")
        .bind(1_i32)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(name, "bob");

    query::<Dameng>("DELETE FROM sqlx_dm_it_crud WHERE id IN (1, 2)")
        .execute(&pool)
        .await
        .expect("delete");
}

#[cfg(feature = "integration-dm8")]
#[tokio::test]
async fn transaction_commit_and_rollback() {
    let url = require_db();
    let pool = DmPool::connect(&url).await.expect("pool");

    query::<Dameng>(
        "CREATE TABLE IF NOT EXISTS sqlx_dm_it_txn (
            id INT PRIMARY KEY,
            note VARCHAR(32)
        )",
    )
    .execute(&pool)
    .await
    .expect("create");

    let _ = query::<Dameng>("DELETE FROM sqlx_dm_it_txn WHERE id IN (10, 11)")
        .execute(&pool)
        .await;

    {
        let mut tx = pool.begin().await.expect("begin");
        query::<Dameng>("INSERT INTO sqlx_dm_it_txn(id, note) VALUES(?, ?)")
            .bind(10_i32)
            .bind("commit-me")
            .execute(&mut *tx)
            .await
            .expect("insert");
        tx.commit().await.expect("commit");
    }

    let n: i32 = query::<Dameng>("SELECT COUNT(*) FROM sqlx_dm_it_txn WHERE id = 10")
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(n, 1);

    {
        let mut tx = pool.begin().await.expect("begin2");
        query::<Dameng>("INSERT INTO sqlx_dm_it_txn(id, note) VALUES(?, ?)")
            .bind(11_i32)
            .bind("rollback-me")
            .execute(&mut *tx)
            .await
            .expect("insert2");
        tx.rollback().await.expect("rollback");
    }

    let n: i32 = query::<Dameng>("SELECT COUNT(*) FROM sqlx_dm_it_txn WHERE id = 11")
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(n, 0);

    let _ = query::<Dameng>("DELETE FROM sqlx_dm_it_txn WHERE id = 10")
        .execute(&pool)
        .await;
}

#[cfg(feature = "integration-dm8")]
#[tokio::test]
async fn nested_transactions_use_savepoints() {
    let url = require_db();
    let pool = DmPool::connect(&url).await.expect("pool");

    query::<Dameng>(
        "CREATE TABLE IF NOT EXISTS sqlx_dm_it_savepoint (
            id INT PRIMARY KEY,
            note VARCHAR(32)
        )",
    )
    .execute(&pool)
    .await
    .expect("create");
    let _ = query::<Dameng>("DELETE FROM sqlx_dm_it_savepoint WHERE id IN (20, 21, 22)")
        .execute(&pool)
        .await;

    {
        let mut tx = pool.begin().await.expect("begin");
        query::<Dameng>("INSERT INTO sqlx_dm_it_savepoint(id, note) VALUES(?, ?)")
            .bind(20_i32)
            .bind("outer")
            .execute(&mut *tx)
            .await
            .expect("outer insert");

        {
            let mut savepoint = (&mut tx).begin().await.expect("savepoint");
            query::<Dameng>("INSERT INTO sqlx_dm_it_savepoint(id, note) VALUES(?, ?)")
                .bind(21_i32)
                .bind("rolled-back")
                .execute(&mut *savepoint)
                .await
                .expect("savepoint insert");
            savepoint.rollback().await.expect("rollback to savepoint");
        }

        let rolled_back: i32 =
            query::<Dameng>("SELECT COUNT(*) FROM sqlx_dm_it_savepoint WHERE id = 21")
                .fetch_one(&mut *tx)
                .await
                .unwrap()
                .try_get(0)
                .unwrap();
        assert_eq!(rolled_back, 0);

        {
            let mut savepoint = (&mut tx).begin().await.expect("savepoint 2");
            query::<Dameng>("INSERT INTO sqlx_dm_it_savepoint(id, note) VALUES(?, ?)")
                .bind(22_i32)
                .bind("released")
                .execute(&mut *savepoint)
                .await
                .expect("savepoint 2 insert");
            savepoint.commit().await.expect("release savepoint");
        }

        tx.commit().await.expect("outer commit");
    }

    let count: i32 =
        query::<Dameng>("SELECT COUNT(*) FROM sqlx_dm_it_savepoint WHERE id IN (20, 21, 22)")
            .fetch_one(&pool)
            .await
            .unwrap()
            .try_get(0)
            .unwrap();
    assert_eq!(count, 2);

    let _ = query::<Dameng>("DELETE FROM sqlx_dm_it_savepoint WHERE id IN (20, 22)")
        .execute(&pool)
        .await;
}

#[cfg(feature = "integration-dm8")]
#[tokio::test]
async fn scalar_types_roundtrip() {
    use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
    use rust_decimal::{Decimal, prelude::FromPrimitive};

    let pool = DmPool::connect(&require_db()).await.expect("pool");

    let bigint: i64 = query::<Dameng>("SELECT CAST(? AS BIGINT) FROM DUAL")
        .bind(9_223_372_036_i64)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(bigint, 9_223_372_036_i64);

    let float: f64 = query::<Dameng>("SELECT CAST(? AS DOUBLE) FROM DUAL")
        .bind(1.25_f64)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(float, 1.25);

    let boolean: bool = query::<Dameng>("SELECT CAST(? AS BIT) FROM DUAL")
        .bind(true)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert!(boolean);

    let text: String = query::<Dameng>("SELECT CAST(? AS VARCHAR(100)) FROM DUAL")
        .bind("达梦 Rust")
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(text, "达梦 Rust");

    let bytes: Vec<u8> = query::<Dameng>("SELECT CAST(? AS VARBINARY(100)) FROM DUAL")
        .bind(vec![0_u8, 1, 2, 255])
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(bytes, [0, 1, 2, 255]);

    let date = NaiveDate::from_ymd_opt(2026, 12, 4).unwrap();
    let date_out: NaiveDate = query::<Dameng>("SELECT CAST(? AS DATE) FROM DUAL")
        .bind(date)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(date_out, date);

    let time = NaiveTime::from_hms_milli_opt(12, 34, 56, 789).unwrap();
    let time_out: NaiveTime = query::<Dameng>("SELECT CAST(? AS TIME) FROM DUAL")
        .bind(time)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(time_out, time);

    let timestamp = NaiveDateTime::new(date, time);
    let timestamp_out: NaiveDateTime = query::<Dameng>("SELECT CAST(? AS TIMESTAMP) FROM DUAL")
        .bind(timestamp)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(timestamp_out, timestamp);

    let decimal = Decimal::from_f64(12345.6789).unwrap();
    let decimal_out: Decimal = query::<Dameng>("SELECT CAST(? AS DECIMAL(20, 4)) FROM DUAL")
        .bind(decimal)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(decimal_out, decimal);

    let null_out: Option<i32> = query::<Dameng>("SELECT CAST(? AS INT) FROM DUAL")
        .bind(Option::<i32>::None)
        .fetch_one(&pool)
        .await
        .unwrap()
        .try_get(0)
        .unwrap();
    assert_eq!(null_out, None);
}
