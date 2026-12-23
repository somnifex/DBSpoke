use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use futures_util::TryStreamExt;
use sqlx::{AssertSqlSafe, Column, ConnectOptions, Connection, Either, Row, TypeInfo, ValueRef};
use sqlx_core::transaction::TransactionManager;
use sqlx_dameng::{Dameng, DmConnectOptions, DmConnection, DmRow, DmTransactionManager};

use crate::{Cell, Error, NetworkCredentials, NetworkTarget, Result, ResultSet, grid, native_sql};

pub(crate) async fn open(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
) -> Result<DmConnection> {
    DmConnectOptions::new(
        &target.host,
        target.port,
        &target.user,
        credentials.database.as_str(),
    )
    .schema(&target.database)
    .auto_commit(false)
    .connect()
    .await
    .map_err(|_| Error::Invalid("达梦登录失败，请核对地址、账号和 Schema".into()))
}

pub(crate) async fn statement(
    connection: &mut DmConnection,
    sql: &str,
    cells: Vec<Cell>,
    limit: usize,
) -> Result<ResultSet> {
    let mut bytes = crate::sqlite::RESULT_BYTES;
    statement_with_budget(connection, sql, cells, limit, &mut bytes).await
}

async fn statement_with_budget(
    connection: &mut DmConnection,
    sql: &str,
    cells: Vec<Cell>,
    limit: usize,
    bytes: &mut usize,
) -> Result<ResultSet> {
    connection.set_result_row_limit(limit.saturating_add(1));
    let sql = AssertSqlSafe(sql.to_owned());
    let mut stream = if cells.is_empty() {
        sqlx::raw_sql(sql).fetch_many(&mut *connection)
    } else {
        let mut query = sqlx::query::<Dameng>(sql);
        for cell in cells {
            query = match cell {
                Cell::Null => query.bind(None::<String>),
                Cell::Blob(value) => query.bind(grid::decode_grid_blob(&value)?),
                Cell::Integer(value) => {
                    query.bind(value.parse::<i64>().map_err(|_| invalid_value())?)
                }
                Cell::Real(value) => query.bind(value.parse::<f64>().map_err(|_| invalid_value())?),
                Cell::Decimal(value) => query.bind(
                    value
                        .parse::<rust_decimal::Decimal>()
                        .map_err(|_| invalid_value())?,
                ),
                Cell::Text(value) => query.bind(value),
            };
        }
        sqlx::Executor::fetch_many(&mut *connection, query)
    };
    let mut result = native_sql::empty_set();
    while let Some(item) = stream.try_next().await.map_err(database_error)? {
        match item {
            Either::Left(status) => {
                result.columns = status
                    .columns()
                    .iter()
                    .map(|column| column.name().into())
                    .collect();
                result.affected = result.columns.is_empty().then(|| status.rows_affected());
            }
            Either::Right(row) => {
                let values = row
                    .columns()
                    .iter()
                    .enumerate()
                    .map(|(index, column)| value(&row, index, column.type_info().name()))
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(database_error)?;
                native_sql::push_row(&mut result, values, limit, bytes);
            }
        }
    }
    Ok(result)
}

pub(crate) async fn transaction(connection: &mut DmConnection, command: &str) -> Result<()> {
    match command {
        "BEGIN" if connection.is_in_transaction() => {
            Err(Error::Invalid("达梦查询标签已有事务".into()))
        }
        "BEGIN" => DmTransactionManager::begin(connection, None)
            .await
            .map_err(database_error),
        // A lost commit acknowledgement leaves the write outcome unknown.
        "COMMIT" => DmTransactionManager::commit(connection)
            .await
            .map_err(|_| Error::ConnectionLost),
        "ROLLBACK" => DmTransactionManager::rollback(connection)
            .await
            .map_err(database_error),
        _ => unreachable!(),
    }
}

fn value(row: &DmRow, index: usize, kind: &str) -> std::result::Result<Cell, sqlx::Error> {
    if row.try_get_raw(index)?.is_null() {
        return Ok(Cell::Null);
    }
    Ok(match kind {
        "BOOLEAN" | "BIT" => {
            Cell::Integer(u8::from(row.try_get_unchecked::<bool, _>(index)?).to_string())
        }
        "TINYINT" | "SMALLINT" | "INT" | "INTEGER" | "BIGINT" => {
            Cell::Integer(row.try_get_unchecked::<i64, _>(index)?.to_string())
        }
        "FLOAT" | "REAL" => Cell::Real(row.try_get_unchecked::<f32, _>(index)?.to_string()),
        "DOUBLE" | "DOUBLE PRECISION" => {
            Cell::Real(row.try_get_unchecked::<f64, _>(index)?.to_string())
        }
        "DECIMAL" | "NUMERIC" | "NUMBER" => Cell::Decimal(
            row.try_get_unchecked::<rust_decimal::Decimal, _>(index)?
                .to_string(),
        ),
        "DATE" => Cell::Text(row.try_get_unchecked::<NaiveDate, _>(index)?.to_string()),
        "TIME" => Cell::Text(row.try_get_unchecked::<NaiveTime, _>(index)?.to_string()),
        "DATETIME" | "TIMESTAMP" => Cell::Text(
            row.try_get_unchecked::<NaiveDateTime, _>(index)?
                .to_string(),
        ),
        "BINARY" | "VARBINARY" | "RAW" | "BLOB" => {
            crate::sqlite::blob(&row.try_get_unchecked::<Vec<u8>, _>(index)?)
        }
        _ => Cell::Text(row.try_get_unchecked::<String, _>(index)?),
    })
}

fn invalid_value() -> Error {
    Error::Invalid("字段值与达梦类型不匹配".into())
}

pub(crate) async fn execute(
    connection: &mut DmConnection,
    sql: &str,
    read_only: bool,
    bytes: &mut usize,
) -> Result<ResultSet> {
    let command = sql.trim().trim_end_matches(';').trim();
    if !read_only
        && let Some(command) = ["BEGIN", "COMMIT", "ROLLBACK"]
            .into_iter()
            .find(|name| command.eq_ignore_ascii_case(name))
    {
        transaction(connection, command).await?;
        return Ok(native_sql::empty_set());
    }
    let explicit = connection.is_in_transaction();
    if !explicit {
        transaction(connection, "BEGIN").await?;
    }
    let result =
        statement_with_budget(connection, sql, vec![], crate::sqlite::ROW_LIMIT, bytes).await;
    if explicit || matches!(result, Err(Error::ConnectionLost)) {
        return result;
    }
    transaction(
        connection,
        if result.is_ok() && !read_only {
            "COMMIT"
        } else {
            "ROLLBACK"
        },
    )
    .await?;
    result
}

fn database_error(error: sqlx::Error) -> Error {
    match error {
        sqlx::Error::Database(error) => {
            Error::Invalid(format!("达梦返回错误 {}", error.code().unwrap_or_default()))
        }
        sqlx::Error::ColumnDecode { .. } | sqlx::Error::Encode(_) => invalid_value(),
        _ => Error::ConnectionLost,
    }
}
