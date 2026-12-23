//! M1 CRUD 示例：需要可达的 DM8。
//!
//! ```bash
//! export DM_DATABASE_URL='dm://SYSDBA:SYSDBA@127.0.0.1:5236'
//! cargo run -p tin-sqlx-dameng --example crud
//! ```

use sqlx_core::query::query;
use sqlx_core::row::Row;
use sqlx_dameng::{Dameng, DmPool};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sqlx_dameng=info".into()),
        )
        .init();

    let url = std::env::var("DM_DATABASE_URL")
        .unwrap_or_else(|_| "dm://SYSDBA:SYSDBA@127.0.0.1:5236".into());

    let pool = DmPool::connect(&url).await?;

    query::<Dameng>(
        "CREATE TABLE IF NOT EXISTS sqlx_dm_example (
            id INT PRIMARY KEY,
            name VARCHAR(64)
        )",
    )
    .execute(&pool)
    .await?;

    let _ = query::<Dameng>("DELETE FROM sqlx_dm_example WHERE id = ?")
        .bind(1_i32)
        .execute(&pool)
        .await;

    query::<Dameng>("INSERT INTO sqlx_dm_example(id, name) VALUES(?, ?)")
        .bind(1_i32)
        .bind("alice")
        .execute(&pool)
        .await?;

    let row = query::<Dameng>("SELECT id, name FROM sqlx_dm_example WHERE id = ?")
        .bind(1_i32)
        .fetch_one(&pool)
        .await?;

    let id: i32 = row.try_get(0)?;
    let name: String = row.try_get(1)?;
    println!("row: id={id}, name={name}");

    Ok(())
}
