# tin-sqlx-dameng

Pure Rust Dameng (DM8) database driver for
[SQLx Core](https://github.com/transact-rs/sqlx) **0.9.x**.

The package name is `tin-sqlx-dameng`; the Rust library name remains
`sqlx_dameng`.

> **Experimental 0.1.x.** Connection, CRUD, transactions, common scalar types,
> BLOB/CLOB, and DM Spatial values have been verified against DM8 8.1.4.200.
> Cursor pagination, TLS, SQLx CLI/offline metadata, and compile-time `query!`
> support are not complete. Do not use this release as a production driver.

## Install

```toml
[dependencies]
tin-sqlx-dameng = "0.1"
sqlx-core = "=0.9.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

## Connect and query

```rust
use sqlx_core::{query::query, row::Row};
use sqlx_dameng::{Dameng, DmPool};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pool = DmPool::connect(
        "dm://SYSDBA:Dameng123@127.0.0.1:5236"
    ).await?;

    let row = query::<Dameng>("SELECT 1 FROM DUAL")
        .fetch_one(&pool)
        .await?;

    let value: i32 = row.try_get(0)?;
    println!("value={value}");
    Ok(())
}
```

## Implemented

- Pure Rust STARTUP/LOGIN, TCP framing, and checksums
- SQLx `Database`, `Connection`, `Executor`, and `Transaction`
- Parameterized CRUD and affected-row counts
- Transactions and SAVEPOINT
- Integers, floats, booleans, strings, binary, date/time, DECIMAL, BLOB/CLOB
- DM Spatial WKB/EWKB/WKT/SRID and `ST_GEOMETRY` reads

## Known limitations

- Multi-frame cursor FETCH is still being completed.
- Compile-time `query!`, SQLx CLI/offline metadata, and migrations are absent.
- TLS is not implemented in the current release.
- Large out-of-row LOB streaming is not implemented.

Project source and documentation:

- [Gitee repository](https://gitee.com/J_Tang/sqlx-dameng)
- [Architecture and usage](https://gitee.com/J_Tang/sqlx-dameng/blob/master/README.md)
- [Verification checklist](https://gitee.com/J_Tang/sqlx-dameng/blob/master/docs/verification-checklist.md)

## License

MIT. See [LICENSE](LICENSE) and [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
