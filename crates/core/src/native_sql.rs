use std::{
    collections::HashSet,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};
use futures_util::TryStreamExt;
use rsfbclient::{Execute, SimpleConnection, SqlType, StmtType, builder_pure_rust};
use tiberius::{
    AuthMethod, Client, ColumnData, CommandItem, Config, EncryptionLevel, FromSql, Query,
};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::{
    Cell, Change, Driver, Error, GridWriteMode, NetworkCredentials, NetworkTarget, ObjectColumn,
    ObjectIndex, Profile, QueryOutput, Result, ResultSet, RowBatch, SchemaObject, SqlCatalog,
    SqlCatalogField, TableData, TlsMode, dameng, firebird_script, gauss,
    grid::{self, GridAccess, TableColumn},
    network::{readonly_sql, wait_to_stop},
    sqlite,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) enum Session {
    Tds(Box<Client<Compat<TcpStream>>>),
    Firebird(Option<Box<SimpleConnection>>, bool),
    Worker(Box<gauss::Connection>),
    Dameng(Box<sqlx_dameng::DmConnection>),
}

impl Session {
    pub(crate) async fn open(
        target: &NetworkTarget,
        credentials: &NetworkCredentials,
        read_only: bool,
    ) -> Result<Self> {
        target.validate()?;
        if target.driver.uses_gauss()
            || target.driver.uses_iris()
            || matches!(target.driver, Driver::Hive | Driver::Gbase8s)
        {
            return Ok(Self::Worker(Box::new(
                gauss::Connection::open(target, credentials, read_only).await?,
            )));
        }
        let connection = async {
            if target.driver == Driver::Dameng {
                return Ok(Self::Dameng(Box::new(
                    dameng::open(target, credentials).await?,
                )));
            }
            if target.driver == Driver::Sqlserver {
                let mut config = Config::new();
                config.host(&target.host);
                config.port(target.port);
                config.database(&target.database);
                config.authentication(AuthMethod::sql_server(
                    &target.user,
                    credentials.database.as_str(),
                ));
                config.encryption(if target.tls == TlsMode::Verified {
                    EncryptionLevel::Required
                } else {
                    EncryptionLevel::NotSupported
                });
                if let Some(path) = &target.ca_file {
                    config.trust_cert_ca(
                        path.to_str()
                            .ok_or_else(|| invalid("无法读取 SQL Server CA 路径"))?,
                    );
                }
                let stream = TcpStream::connect((target.host.as_str(), target.port))
                    .await
                    .map_err(|error| match error.kind() {
                        std::io::ErrorKind::TimedOut => invalid("SQL Server 连接超时"),
                        _ => invalid("无法连接 SQL Server 地址"),
                    })?;
                let stream = Client::connect(config, stream.compat_write())
                    .await
                    .map_err(tds_connect_error)?;
                return Ok(Self::Tds(Box::new(stream)));
            }
            let mut builder = builder_pure_rust();
            builder
                .host(&target.host)
                .port(target.port)
                .db_name(&target.database)
                .user(&target.user)
                .pass(credentials.database.as_str());
            if read_only {
                builder.with_transaction(|transaction| transaction.read_only());
            }
            let db =
                tokio::task::spawn_blocking(move || builder.connect().map(SimpleConnection::from))
                    .await
                    .map_err(|_| Error::ConnectionLost)?
                    .map_err(firebird_connect_error)?;
            Ok(Self::Firebird(Some(Box::new(db)), false))
        };
        tokio::time::timeout(CONNECT_TIMEOUT, connection)
            .await
            .map_err(|_| invalid("数据库连接超时"))?
    }

    pub(crate) async fn set_gauss_schema(&mut self, schema: &str) -> Result<()> {
        let configured = tokio::time::timeout(
            CONNECT_TIMEOUT,
            self.query(
                "SELECT pg_catalog.set_config('search_path', pg_catalog.quote_ident(nspname), false)
                 FROM pg_catalog.pg_namespace WHERE nspname = $1
                   AND pg_catalog.has_schema_privilege(oid, 'USAGE')",
                vec![schema.into()],
                1,
            ),
        )
        .await
        .map_err(|_| invalid("设置查询 Schema 超时"))??;
        if configured.rows.len() != 1 || configured.truncated {
            return Err(invalid("所选 Schema 已不存在或没有使用权限"));
        }
        Ok(())
    }

    async fn query(&mut self, sql: &str, params: Vec<String>, limit: usize) -> Result<ResultSet> {
        let params = params.into_iter().map(Cell::Text).collect();
        self.query_cells(sql, params, limit).await
    }

    async fn query_cells(
        &mut self,
        sql: &str,
        params: Vec<Cell>,
        limit: usize,
    ) -> Result<ResultSet> {
        match self {
            Self::Dameng(db) => dameng::statement(db, sql, params, limit).await,
            Self::Worker(db) => {
                let reply = db.statement(sql, &params, limit, true).await?;
                reply.status()?;
                Ok(reply
                    .results
                    .and_then(|sets| sets.into_iter().next())
                    .unwrap_or_else(empty_set))
            }
            Self::Tds(client) => {
                let query = tds_query(sql, params)?;
                let mut stream = query.query(client).await.map_err(tds_error)?;
                let mut result = empty_set();
                let mut bytes = sqlite::RESULT_BYTES;
                while let Some(item) = stream.try_next().await.map_err(tds_error)? {
                    if let Some(meta) = item.as_metadata() {
                        result.columns = meta
                            .columns()
                            .iter()
                            .map(|column| column.name().to_owned())
                            .collect();
                    } else if let Some(row) = item.into_row() {
                        let values = row.into_iter().map(tds_value).collect::<Result<_>>()?;
                        push_row(&mut result, values, limit, &mut bytes);
                    }
                }
                Ok(result)
            }
            Self::Firebird(db, _) => {
                let sql = sql.to_owned();
                let params = params
                    .into_iter()
                    .map(firebird_param)
                    .collect::<Result<_>>()?;
                let mut connection = db.take().ok_or(Error::ConnectionLost)?;
                let (connection, result) = tokio::task::spawn_blocking(move || {
                    let mut bytes = sqlite::RESULT_BYTES;
                    let result = firebird_query(&mut connection, &sql, params, limit, &mut bytes);
                    (connection, result)
                })
                .await
                .map_err(|_| Error::ConnectionLost)?;
                if !matches!(result, Err(Error::ConnectionLost)) {
                    *db = Some(connection);
                }
                result
            }
        }
    }

    async fn change(&mut self, sql: &str, params: Vec<Cell>) -> Result<usize> {
        match self {
            Self::Dameng(db) => dameng::statement(db, sql, params, 0)
                .await?
                .affected
                .and_then(|count| usize::try_from(count).ok())
                .ok_or(Error::ConnectionLost),
            Self::Worker(db) => {
                let reply = db.execute(sql, &params, 0).await?;
                reply.status()?;
                reply
                    .results
                    .and_then(|sets| sets.into_iter().next())
                    .and_then(|set| set.affected)
                    .and_then(|count| usize::try_from(count).ok())
                    .ok_or(Error::ConnectionLost)
            }
            Self::Tds(_) => {
                let sql = format!("{sql}; SELECT CAST(@@ROWCOUNT AS bigint) AS dbspoke_affected");
                let set = self.query_cells(&sql, params, 1).await?;
                if set.truncated || set.columns != ["dbspoke_affected"] {
                    return Err(invalid("无法确认 SQL Server 变更的行数"));
                }
                field(set.rows.first().ok_or(Error::ConnectionLost)?, 0)?
                    .parse()
                    .map_err(|_| Error::ConnectionLost)
            }
            Self::Firebird(db, _) => {
                let params = params
                    .into_iter()
                    .map(firebird_param)
                    .collect::<Result<Vec<_>>>()?;
                let mut connection = db.take().ok_or(Error::ConnectionLost)?;
                let sql = sql.to_owned();
                let (connection, result) = tokio::task::spawn_blocking(move || {
                    let result = connection.execute(&sql, params).map_err(firebird_error);
                    (connection, result)
                })
                .await
                .map_err(|_| Error::ConnectionLost)?;
                *db = Some(connection);
                result
            }
        }
    }

    async fn grid_transaction(&mut self, commit: bool) -> Result<()> {
        match self {
            Self::Dameng(db) => {
                dameng::transaction(db, if commit { "COMMIT" } else { "BEGIN" }).await
            }
            Self::Worker(db) => db
                .execute(if commit { "COMMIT" } else { "BEGIN" }, &[], 0)
                .await?
                .status(),
            Self::Tds(client) => if commit {
                client.commit_transaction().await
            } else {
                client.begin_transaction().await
            }
            .map_err(tds_error),
            Self::Firebird(db, active) => {
                let mut connection = db.take().ok_or(Error::ConnectionLost)?;
                let (connection, result) = tokio::task::spawn_blocking(move || {
                    let result = if commit {
                        connection.commit()
                    } else {
                        connection.begin_transaction()
                    };
                    (connection, result.map_err(firebird_error))
                })
                .await
                .map_err(|_| Error::ConnectionLost)?;
                *db = Some(connection);
                result?;
                *active = !commit;
                Ok(())
            }
        }
    }

    async fn firebird_delete(&mut self, sql: String, params: Vec<Cell>) -> Result<Vec<Cell>> {
        let Self::Firebird(db, _) = self else {
            unreachable!("Firebird returning requires a Firebird session");
        };
        let params = params
            .into_iter()
            .map(firebird_param)
            .collect::<Result<Vec<_>>>()?;
        let mut connection = db.take().ok_or(Error::ConnectionLost)?;
        let (connection, result) = tokio::task::spawn_blocking(move || {
            let row: std::result::Result<rsfbclient::Row, _> =
                connection.execute_returnable(&sql, params);
            let result = row
                .map(|row| {
                    row.cols
                        .into_iter()
                        .map(|column| firebird_value(column.value))
                        .collect()
                })
                .map_err(firebird_delete_error);
            (connection, result)
        })
        .await
        .map_err(|_| Error::ConnectionLost)?;
        *db = Some(connection);
        result
    }

    pub(crate) async fn run(
        &mut self,
        driver: Driver,
        read_only: bool,
        sql: &str,
        output: &mut QueryOutput,
        batch: &mut RowBatch<'_>,
        stop: Arc<AtomicBool>,
    ) -> Result<bool> {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(true);
        }
        let checked;
        let sql = if read_only && driver != Driver::Firebird {
            checked = readonly_sql(driver, sql)?;
            checked.as_str()
        } else {
            sql
        };
        if matches!(
            driver,
            Driver::Firebird | Driver::Dameng | Driver::Hive | Driver::Gbase8s
        ) || driver.uses_iris()
        {
            let statements = if driver == Driver::Firebird {
                firebird_script::statements(sql)?
                    .into_iter()
                    .map(|(range, _)| &sql[range])
                    .collect()
            } else {
                crate::native_script::statements(driver, sql)?
            };
            let mut bytes = sqlite::RESULT_BYTES;
            output.completed_statements = Some(0);
            for (position, statement) in statements.into_iter().enumerate() {
                output.stopped_at_statement = Some(position + 1);
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return Ok(true);
                }
                let index = output.results.len();
                let display = index < sqlite::RESULT_SETS;
                if !display {
                    bytes = 0;
                }
                let set = match self {
                    Self::Firebird(..) => {
                        let Some(set) = self
                            .run_firebird(statement, read_only, &mut bytes, Arc::clone(&stop))
                            .await?
                        else {
                            return Ok(true);
                        };
                        set
                    }
                    Self::Dameng(db) => tokio::select! {
                        biased;
                        result = dameng::execute(db, statement, read_only, &mut bytes) => result?,
                        () = wait_to_stop(Arc::clone(&stop)) => return Err(Error::CancelUnconfirmed),
                    },
                    Self::Worker(db) => {
                        let read_rows = driver.uses_iris() && iris_reads_rows(statement)?;
                        let reply = db
                            .run_query(
                                statement,
                                read_rows,
                                driver == Driver::Hive,
                                bytes,
                                Arc::clone(&stop),
                                &mut |_, set, range| {
                                    if display {
                                        batch(index, set, range);
                                    }
                                },
                            )
                            .await?;
                        match reply.status() {
                            Err(Error::QueryInterrupted)
                                if stop.load(std::sync::atomic::Ordering::Relaxed) =>
                            {
                                return Ok(true);
                            }
                            status => status?,
                        }
                        let mut sets = reply.results.unwrap_or_default();
                        // SQLI 事务回执仅包含状态，仍为命令保留一个结果位置。
                        let set = match sets.len() {
                            1 => sets.remove(0),
                            0 if driver == Driver::Gbase8s
                                && matches!(statement, "BEGIN" | "COMMIT" | "ROLLBACK") =>
                            {
                                empty_set()
                            }
                            _ => return Err(Error::ConnectionLost),
                        };
                        bytes = bytes.saturating_sub(
                            set.rows
                                .iter()
                                .flatten()
                                .map(|cell| cell.display().len() + 16)
                                .sum(),
                        );
                        set
                    }
                    Self::Tds(_) => unreachable!(),
                };
                if display {
                    if !matches!(self, Self::Worker(_)) {
                        set.preview_from(index, 0, batch);
                    }
                    output.results.push(set);
                } else {
                    output.results_truncated = true;
                }
                output.completed_statements = Some(position + 1);
                output.stopped_at_statement = None;
            }
            return Ok(false);
        }
        if let Self::Worker(db) = self {
            let reply = db
                .run_query(
                    sql,
                    false,
                    driver.uses_gauss(),
                    sqlite::RESULT_BYTES,
                    Arc::clone(&stop),
                    batch,
                )
                .await?;
            output.results_truncated = reply.truncated;
            let status = reply.status();
            if let Some(completed) = reply.completed {
                output.completed_statements = Some(completed);
                // 整批预解析失败时，首条语句之前的错误没有可靠序号。
                if matches!(status, Err(Error::QueryInterrupted))
                    || (completed > 0 && matches!(status, Err(Error::Invalid(_))))
                {
                    output.stopped_at_statement = Some(completed + 1);
                }
            }
            output.results.extend(reply.results.unwrap_or_default());
            return match status {
                Err(Error::QueryInterrupted) if stop.load(std::sync::atomic::Ordering::Relaxed) => {
                    Ok(true)
                }
                status => status.map(|_| false),
            };
        }
        let Self::Tds(client) = self else {
            unreachable!()
        };
        let execute = async {
            let mut stream = client
                .simple_query_with_completion(sql)
                .await
                .map_err(tds_error)?;
            let mut bytes = sqlite::RESULT_BYTES;
            let mut current = None;
            while let Some(item) = stream.try_next().await.map_err(tds_error)? {
                match item {
                    CommandItem::Metadata(meta) => {
                        if current.is_some() && !output.results_truncated {
                            send_tds_tail(&output.results, batch);
                        }
                        current = Some(output.results.len());
                        push_tds_result(
                            output,
                            ResultSet {
                                columns: meta
                                    .columns()
                                    .iter()
                                    .map(|column| column.name().to_owned())
                                    .collect(),
                                ..empty_set()
                            },
                        );
                    }
                    CommandItem::Row(row) if !output.results_truncated => {
                        let index = current.ok_or(Error::ConnectionLost)?;
                        let result = &mut output.results[index];
                        if !result.truncated
                            && push_row(
                                result,
                                row.into_iter().map(tds_value).collect::<Result<_>>()?,
                                sqlite::ROW_LIMIT,
                                &mut bytes,
                            )
                            && result.rows.len().is_multiple_of(sqlite::BATCH_ROWS)
                        {
                            let end = result.rows.len();
                            batch(index, result, end - sqlite::BATCH_ROWS..end);
                        }
                    }
                    CommandItem::StatementComplete(count) => {
                        if current.take().is_some() {
                            if !output.results_truncated {
                                send_tds_tail(&output.results, batch);
                            }
                        } else if let Some(count) = count {
                            push_tds_result(
                                output,
                                ResultSet {
                                    affected: Some(count),
                                    ..empty_set()
                                },
                            );
                        }
                    }
                    _ => {}
                }
            }
            if current.is_some() && !output.results_truncated {
                send_tds_tail(&output.results, batch);
            }
            Ok(false)
        };
        tokio::select! {
            biased;
            result = execute => return result,
            () = wait_to_stop(stop) => {}
        }
        // ATTENTION can arrive after a statement has already committed.
        let _ = tokio::time::timeout(Duration::from_secs(3), client.cancel_query()).await;
        Err(Error::CancelUnconfirmed)
    }

    async fn run_firebird(
        &mut self,
        sql: &str,
        read_only: bool,
        bytes: &mut usize,
        stop: Arc<AtomicBool>,
    ) -> Result<Option<ResultSet>> {
        let Self::Firebird(db, transaction) = self else {
            unreachable!()
        };
        let control = db
            .as_mut()
            .ok_or(Error::ConnectionLost)?
            .statement_cancel_handle()
            .map_err(firebird_error)?;
        let mut connection = db.take().ok_or(Error::ConnectionLost)?;
        let sql = sql.to_owned();
        let mut active = *transaction;
        let worker_control = control.clone();
        let worker_stop = Arc::clone(&stop);
        let mut remaining = *bytes;
        let mut operation = tokio::task::spawn_blocking(move || {
            let result = if worker_stop.load(std::sync::atomic::Ordering::Relaxed) {
                Err(Error::QueryInterrupted)
            } else {
                firebird_execute(
                    &mut connection,
                    &sql,
                    read_only,
                    &mut active,
                    &mut remaining,
                )
            };
            worker_control.revoke();
            (connection, active, remaining, result)
        });
        let deadline = Duration::from_secs(3);
        let (connection, active, remaining, result) = tokio::select! {
            biased;
            joined = &mut operation => joined,
            () = wait_to_stop(Arc::clone(&stop)) => {
                let request = control.clone();
                let cancel = async {
                    let _ = tokio::task::spawn_blocking(move || request.request()).await;
                    (&mut operation).await
                };
                match tokio::time::timeout(deadline, cancel).await {
                    Ok(joined) => joined,
                    Err(_) => {
                        tokio::task::spawn_blocking(move || control.abort());
                        return Err(Error::CancelUnconfirmed);
                    }
                }
            }
        }
        .map_err(|_| Error::ConnectionLost)?;
        if !matches!(result, Err(Error::ConnectionLost)) {
            *db = Some(connection);
        }
        *transaction = active;
        *bytes = remaining;
        match result {
            Ok(set) => Ok(Some(set)),
            Err(Error::QueryInterrupted) if stop.load(std::sync::atomic::Ordering::Relaxed) => {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn rollback(&mut self) -> Result<()> {
        if self.transaction_state().await? == 0 {
            return Ok(());
        }
        if let Self::Worker(db) = self {
            return db.execute("ROLLBACK", &[], 0).await?.status();
        }
        if let Self::Dameng(db) = self {
            return dameng::transaction(db, "ROLLBACK").await;
        }
        if let Self::Firebird(db, active) = self {
            let mut connection = db.take().ok_or(Error::ConnectionLost)?;
            tokio::task::spawn_blocking(move || connection.rollback().map_err(firebird_error))
                .await
                .map_err(|_| Error::ConnectionLost)??;
            *active = false;
            return Ok(());
        }
        self.query("ROLLBACK TRANSACTION", vec![], 0)
            .await
            .map(|_| ())
    }

    pub(crate) async fn transaction_state(&mut self) -> Result<i64> {
        if let Self::Worker(db) = self {
            return Ok(db.transaction);
        }
        if let Self::Dameng(db) = self {
            return Ok(i64::from(sqlx::Connection::is_in_transaction(&**db)));
        }
        if let Self::Firebird(_, active) = self {
            return Ok(i64::from(*active));
        }
        let result = self.query("SELECT XACT_STATE()", vec![], 1).await?;
        field(result.rows.first().ok_or(Error::ConnectionLost)?, 0)?
            .parse()
            .map_err(|_| Error::ConnectionLost)
    }
}

pub(crate) async fn schemas(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
) -> Result<Vec<String>> {
    if target.driver == Driver::Firebird {
        return Ok(vec![target.database.clone()]);
    }
    let sql = if target.driver == Driver::Gbase8s {
        "SELECT DISTINCT CAST(TRIM(owner) AS VARCHAR(128)) FROM systables WHERE tabid >= 100 AND tabtype IN ('T','V') ORDER BY 1"
    } else if target.driver == Driver::Dameng {
        "SELECT OWNER FROM ALL_OBJECTS WHERE OBJECT_TYPE IN ('TABLE', 'VIEW') UNION SELECT USER FROM DUAL ORDER BY 1"
    } else if target.driver.uses_gauss() {
        "SELECT nspname FROM pg_catalog.pg_namespace WHERE nspname !~ '^pg_' AND nspname <> 'information_schema' AND pg_catalog.has_schema_privilege(oid, 'USAGE') ORDER BY nspname"
    } else if target.driver == Driver::Hive {
        "SHOW DATABASES"
    } else if target.driver.uses_iris() {
        "SELECT DISTINCT %EXACT(TABLE_SCHEMA) AS TABLE_SCHEMA FROM INFORMATION_SCHEMA.TABLES WHERE SUBSTRING(TABLE_SCHEMA,1,1) <> '%' AND TABLE_SCHEMA <> 'INFORMATION_SCHEMA' ORDER BY TABLE_SCHEMA"
    } else {
        "SELECT DISTINCT TABLE_SCHEMA FROM INFORMATION_SCHEMA.TABLES ORDER BY TABLE_SCHEMA"
    };
    let set = catalog_query(target, credentials, sql, vec![]).await?;
    set.rows
        .iter()
        .map(|row| Ok(field(row, 0)?.into()))
        .collect()
}

pub(crate) async fn objects(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
    schema: Option<&str>,
) -> Result<Vec<SchemaObject>> {
    if target.driver == Driver::Hive {
        let schema = schema.unwrap_or(&target.database);
        let schema_sql = identifier(Driver::Hive, schema);
        let mut session = Session::open(target, credentials, true).await?;
        let lists = tokio::time::timeout(CONNECT_TIMEOUT, async {
            let tables = session
                .query(
                    &format!("SHOW TABLES IN {schema_sql}"),
                    vec![],
                    sqlite::ROW_LIMIT,
                )
                .await?;
            let views = session
                .query(
                    &format!("SHOW VIEWS IN {schema_sql}"),
                    vec![],
                    sqlite::ROW_LIMIT,
                )
                .await?;
            Ok::<_, Error>((tables, views))
        })
        .await
        .map_err(|_| invalid("读取 Hive 对象超时"))??;
        if lists.0.truncated || lists.1.truncated {
            return Err(invalid("Hive 对象数量超过显示上限"));
        }
        let views = lists
            .1
            .rows
            .iter()
            .map(|row| field(row, 0))
            .collect::<Result<HashSet<_>>>()?;
        return lists
            .0
            .rows
            .iter()
            .map(|row| {
                let name = field(row, 0)?;
                Ok(SchemaObject {
                    name: name.into(),
                    schema: Some(schema.into()),
                    kind: if views.contains(name) {
                        "view"
                    } else {
                        "table"
                    }
                    .into(),
                })
            })
            .collect();
    }
    let rows = if target.driver == Driver::Gbase8s {
        catalog_query(target, credentials, "SELECT CAST(TRIM(owner) AS VARCHAR(128)), CAST(TRIM(tabname) AS VARCHAR(128)), CASE WHEN tabtype='V' THEN 'VIEW' ELSE 'BASE TABLE' END FROM systables WHERE tabid >= 100 AND tabtype IN ('T','V') ORDER BY owner, tabname", vec![]).await?.rows
    } else if target.driver == Driver::Dameng {
        let mut sql = "SELECT OWNER, OBJECT_NAME, OBJECT_TYPE FROM ALL_OBJECTS WHERE OBJECT_TYPE IN ('TABLE', 'VIEW')".to_owned();
        let args = if let Some(schema) = schema {
            sql.push_str(" AND OWNER = ?");
            vec![schema.to_owned()]
        } else {
            vec![]
        };
        sql.push_str(" ORDER BY OWNER, OBJECT_NAME");
        catalog_query(target, credentials, &sql, args).await?.rows
    } else if target.driver == Driver::Sqlserver {
        catalog_query(target, credentials, "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES ORDER BY TABLE_SCHEMA, TABLE_NAME", vec![]).await?.rows
    } else if target.driver.uses_gauss() {
        let mut sql = "SELECT table_schema, table_name, table_type FROM information_schema.tables
                       WHERE table_schema !~ '^pg_' AND table_schema <> 'information_schema'"
            .to_owned();
        let mut params = Vec::new();
        if let Some(schema) = schema {
            sql.push_str(" AND table_schema = $1");
            params.push(schema.into());
        }
        sql.push_str(" ORDER BY table_schema, table_name");
        catalog_query(target, credentials, &sql, params).await?.rows
    } else if target.driver.uses_iris() {
        let mut sql = "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM INFORMATION_SCHEMA.TABLES WHERE SUBSTRING(TABLE_SCHEMA,1,1) <> '%' AND TABLE_SCHEMA <> 'INFORMATION_SCHEMA'".to_owned();
        let params = if let Some(schema) = schema {
            sql.push_str(" AND TABLE_SCHEMA = ?");
            vec![schema.to_owned()]
        } else {
            vec![]
        };
        sql.push_str(" ORDER BY TABLE_SCHEMA, TABLE_NAME");
        catalog_query(target, credentials, &sql, params).await?.rows
    } else {
        catalog_query(target, credentials, "SELECT '', TRIM(RDB$RELATION_NAME), CASE WHEN RDB$VIEW_BLR IS NULL THEN 'BASE TABLE' ELSE 'VIEW' END FROM RDB$RELATIONS WHERE COALESCE(RDB$SYSTEM_FLAG, 0) = 0 ORDER BY RDB$RELATION_NAME", vec![]).await?.rows
    };
    let mut objects = Vec::new();
    for row in &rows {
        let namespace = if target.driver == Driver::Firebird {
            &target.database
        } else {
            field(row, 0)?
        };
        if schema.is_some_and(|schema| schema != namespace) {
            continue;
        }
        objects.push(SchemaObject {
            schema: Some(namespace.into()),
            name: field(row, 1)?.into(),
            kind: if field(row, 2)? == "VIEW" {
                "view"
            } else {
                "table"
            }
            .into(),
        });
    }
    Ok(objects)
}

pub(crate) async fn columns(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
    schema: &str,
    table: &str,
) -> Result<Vec<ObjectColumn>> {
    if target.driver == Driver::Gbase8s {
        let mut session = Session::open(target, credentials, true).await?;
        return Ok(table_columns(&mut session, target, schema, table, true)
            .await?
            .0
            .into_iter()
            .map(|col| ObjectColumn {
                name: col.name,
                declared_type: col.declared_type,
            })
            .collect());
    }
    let rows = if target.driver == Driver::Dameng {
        catalog_query(target, credentials, "SELECT COLUMN_NAME, DATA_TYPE FROM SYS.ALL_TAB_COLS WHERE OWNER = ? AND TABLE_NAME = ? AND HIDDEN_COLUMN = 'NO' ORDER BY COLUMN_ID", vec![schema.into(), table.into()]).await?.rows
    } else if target.driver == Driver::Sqlserver {
        catalog_query(target, credentials, "SELECT COLUMN_NAME, DATA_TYPE FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = @P1 AND TABLE_NAME = @P2 ORDER BY ORDINAL_POSITION", vec![schema.into(), table.into()]).await?.rows
    } else if target.driver.uses_gauss() {
        catalog_query(target, credentials, "SELECT column_name, data_type FROM information_schema.columns WHERE table_schema = $1 AND table_name = $2 ORDER BY ordinal_position", vec![schema.into(), table.into()]).await?.rows
    } else if target.driver.uses_iris() {
        catalog_query(target, credentials, "SELECT COLUMN_NAME, DATA_TYPE FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? ORDER BY ORDINAL_POSITION", vec![schema.into(), table.into()]).await?.rows
    } else if target.driver == Driver::Hive {
        let sql = format!("DESCRIBE {}", relation(Driver::Hive, schema, table));
        catalog_query(target, credentials, &sql, vec![])
            .await?
            .rows
            .into_iter()
            .take_while(|row| {
                field(row, 0).is_ok_and(|name| !name.trim().is_empty() && !name.starts_with('#'))
            })
            .collect()
    } else {
        check_firebird_schema(target, schema)?;
        catalog_query(target, credentials, "SELECT TRIM(RF.RDB$FIELD_NAME), COALESCE(TRIM(T.RDB$TYPE_NAME), 'UNKNOWN') FROM RDB$RELATION_FIELDS RF JOIN RDB$FIELDS F ON F.RDB$FIELD_NAME = RF.RDB$FIELD_SOURCE LEFT JOIN RDB$TYPES T ON T.RDB$FIELD_NAME = 'RDB$FIELD_TYPE' AND T.RDB$TYPE = F.RDB$FIELD_TYPE WHERE RF.RDB$RELATION_NAME = ? ORDER BY RF.RDB$FIELD_POSITION", vec![table.into()]).await?.rows
    };
    rows.iter()
        .map(|row| {
            Ok(ObjectColumn {
                name: field(row, 0)?.into(),
                declared_type: field(row, 1)?.into(),
            })
        })
        .collect()
}

pub(crate) async fn indexes(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
    schema: &str,
    table: &str,
) -> Result<Vec<ObjectIndex>> {
    if target.driver == Driver::Hive {
        return Ok(Vec::new());
    }
    let rows = if target.driver == Driver::Gbase8s {
        catalog_query(target, credentials, "SELECT CAST(TRIM(i.idxname) AS VARCHAR(128)), CASE WHEN i.idxtype='U' THEN 1 ELSE 0 END, CASE WHEN EXISTS (SELECT 1 FROM sysconstraints c WHERE c.tabid=i.tabid AND c.idxname=i.idxname AND c.constrtype='P') THEN 1 ELSE 0 END FROM sysindexes i JOIN systables t ON t.tabid=i.tabid WHERE t.owner=? AND t.tabname=? ORDER BY i.idxname", vec![schema.into(), table.into()]).await?.rows
    } else if target.driver == Driver::Dameng {
        catalog_query(target, credentials, "SELECT i.INDEX_NAME, CASE WHEN i.UNIQUENESS = 'UNIQUE' THEN 1 ELSE 0 END, CASE WHEN EXISTS (SELECT 1 FROM ALL_CONSTRAINTS c WHERE c.CONSTRAINT_TYPE = 'P' AND c.OWNER = i.TABLE_OWNER AND c.TABLE_NAME = i.TABLE_NAME AND c.INDEX_NAME = i.INDEX_NAME) THEN 1 ELSE 0 END FROM ALL_INDEXES i WHERE i.TABLE_OWNER = ? AND i.TABLE_NAME = ? ORDER BY i.INDEX_NAME", vec![schema.into(), table.into()]).await?.rows
    } else if target.driver == Driver::Sqlserver {
        catalog_query(target, credentials, "SELECT i.name, CAST(i.is_unique AS int), CAST(i.is_primary_key AS int) FROM sys.indexes i JOIN sys.objects o ON o.object_id = i.object_id JOIN sys.schemas s ON s.schema_id = o.schema_id WHERE s.name = @P1 AND o.name = @P2 AND i.name IS NOT NULL ORDER BY i.name", vec![schema.into(), table.into()]).await?.rows
    } else if target.driver.uses_gauss() {
        catalog_query(target, credentials, "SELECT i.relname, ix.indisunique::int, ix.indisprimary::int
            FROM pg_catalog.pg_index ix JOIN pg_catalog.pg_class i ON i.oid=ix.indexrelid
            JOIN pg_catalog.pg_class t ON t.oid=ix.indrelid JOIN pg_catalog.pg_namespace n ON n.oid=t.relnamespace
            WHERE n.nspname=$1 AND t.relname=$2 AND ix.indisvalid
              AND pg_catalog.has_schema_privilege(n.oid, 'USAGE')
              AND pg_catalog.has_table_privilege(t.oid, 'SELECT, INSERT, UPDATE, DELETE, REFERENCES, TRIGGER, TRUNCATE')
            ORDER BY i.relname", vec![schema.into(), table.into()]).await?.rows
    } else if target.driver.uses_iris() {
        let set = catalog_query(
            target,
            credentials,
            "SELECT * FROM INFORMATION_SCHEMA.INDEXES WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ?",
            vec![schema.into(), table.into()],
        )
        .await?;
        let position = |names: &[&str]| {
            set.columns
                .iter()
                .position(|column| names.iter().any(|name| column.eq_ignore_ascii_case(name)))
        };
        let name_column =
            position(&["INDEX_NAME"]).ok_or_else(|| invalid("InterSystems 索引目录缺少索引名"))?;
        let primary_column = position(&["PRIMARY_KEY", "PRIMARYKEY"]);
        let unique_column = position(&["UNIQUE", "IS_UNIQUE", "NON_UNIQUE"]);
        let mut indexes = std::collections::BTreeMap::new();
        for row in &set.rows {
            let name = field(row, name_column)?.to_owned();
            let flag = |column: Option<usize>| {
                column
                    .and_then(|index| field(row, index).ok())
                    .is_some_and(|value| {
                        value == "1"
                            || value.eq_ignore_ascii_case("true")
                            || value.eq_ignore_ascii_case("yes")
                    })
            };
            let primary_key = flag(primary_column);
            let unique = primary_key
                || unique_column.is_some_and(|index| {
                    if set.columns[index].eq_ignore_ascii_case("NON_UNIQUE") {
                        field(row, index)
                            .is_ok_and(|value| value == "0" || value.eq_ignore_ascii_case("false"))
                    } else {
                        flag(Some(index))
                    }
                });
            indexes.insert(
                name.clone(),
                ObjectIndex {
                    name,
                    unique,
                    primary_key,
                },
            );
        }
        return Ok(indexes.into_values().collect());
    } else {
        check_firebird_schema(target, schema)?;
        catalog_query(target, credentials, "SELECT TRIM(I.RDB$INDEX_NAME), COALESCE(I.RDB$UNIQUE_FLAG, 0), CASE WHEN C.RDB$CONSTRAINT_TYPE = 'PRIMARY KEY' THEN 1 ELSE 0 END FROM RDB$INDICES I LEFT JOIN RDB$RELATION_CONSTRAINTS C ON C.RDB$INDEX_NAME = I.RDB$INDEX_NAME WHERE I.RDB$RELATION_NAME = ? ORDER BY I.RDB$INDEX_NAME", vec![table.into()]).await?.rows
    };
    rows.iter()
        .map(|row| {
            Ok(ObjectIndex {
                name: field(row, 0)?.into(),
                unique: field(row, 1)? == "1",
                primary_key: field(row, 2)? == "1",
            })
        })
        .collect()
}

pub(crate) async fn catalog(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
) -> Result<SqlCatalog> {
    if target.driver == Driver::Hive {
        return Ok(SqlCatalog {
            default_schema: Some(target.database.clone()),
            fields: Vec::new(),
        });
    }
    let (sql, default_schema) = if target.driver == Driver::Gbase8s {
        (
            "SELECT CAST(TRIM(t.owner) AS VARCHAR(128)), CAST(TRIM(t.tabname) AS VARCHAR(128)), CAST(TRIM(c.colname) AS VARCHAR(128)) FROM systables t JOIN syscolumns c ON c.tabid=t.tabid WHERE t.tabid >= 100 AND t.tabtype IN ('T','V') ORDER BY t.owner,t.tabname,c.colno",
            None,
        )
    } else if target.driver == Driver::Dameng {
        let rows = catalog_query(target, credentials, "SELECT OWNER, TABLE_NAME, COLUMN_NAME FROM ALL_TAB_COLUMNS WHERE OWNER = ? ORDER BY TABLE_NAME, COLUMN_ID", vec![target.database.clone()]).await?.rows;
        let fields = rows
            .iter()
            .map(|row| {
                Ok(SqlCatalogField {
                    schema: field(row, 0)?.into(),
                    table: field(row, 1)?.into(),
                    name: field(row, 2)?.into(),
                })
            })
            .collect::<Result<_>>()?;
        return Ok(SqlCatalog {
            default_schema: Some(target.database.clone()),
            fields,
        });
    } else if target.driver == Driver::Sqlserver {
        (
            "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME FROM INFORMATION_SCHEMA.COLUMNS ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION",
            None,
        )
    } else if target.driver.uses_gauss() {
        let current = catalog_query(target, credentials, "SELECT current_schema()", vec![]).await?;
        let schema = current
            .rows
            .first()
            .and_then(|row| row.first())
            .and_then(|cell| match cell {
                Cell::Text(name) => Some(name.clone()),
                _ => None,
            });
        (
            "SELECT table_schema, table_name, column_name FROM information_schema.columns WHERE table_schema !~ '^pg_' AND table_schema <> 'information_schema' ORDER BY table_schema, table_name, ordinal_position",
            schema,
        )
    } else if target.driver.uses_iris() {
        (
            "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME FROM INFORMATION_SCHEMA.COLUMNS WHERE SUBSTRING(TABLE_SCHEMA,1,1) <> '%' AND TABLE_SCHEMA <> 'INFORMATION_SCHEMA' ORDER BY TABLE_SCHEMA, TABLE_NAME, ORDINAL_POSITION",
            None,
        )
    } else {
        (
            "SELECT '', TRIM(RF.RDB$RELATION_NAME), TRIM(RF.RDB$FIELD_NAME) FROM RDB$RELATION_FIELDS RF JOIN RDB$RELATIONS R ON R.RDB$RELATION_NAME = RF.RDB$RELATION_NAME WHERE COALESCE(R.RDB$SYSTEM_FLAG, 0) = 0 ORDER BY RF.RDB$RELATION_NAME, RF.RDB$FIELD_POSITION",
            Some(target.database.clone()),
        )
    };
    let rows = catalog_query(target, credentials, sql, vec![]).await?.rows;
    let fields = rows
        .iter()
        .map(|row| {
            Ok(SqlCatalogField {
                schema: if target.driver == Driver::Firebird {
                    target.database.clone()
                } else {
                    field(row, 0)?.into()
                },
                table: field(row, 1)?.into(),
                name: field(row, 2)?.into(),
            })
        })
        .collect::<Result<_>>()?;
    Ok(SqlCatalog {
        default_schema,
        fields,
    })
}

pub(crate) async fn browse(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
    schema: &str,
    table: &str,
    offset: u32,
    read_only: bool,
) -> Result<TableData> {
    if target.driver == Driver::Hive || target.driver.uses_iris() {
        return browse_worker_table(target, credentials, schema, table, offset, read_only).await;
    }
    let mut session = Session::open(target, credentials, true).await?;
    let (mut columns, mut reason) =
        table_columns(&mut session, target, schema, table, read_only).await?;
    let driver = target.driver;
    let relation = relation(driver, schema, table);
    let grid_access = if driver == Driver::Firebird && reason.is_none() {
        let access = firebird_grid_access(&mut session, &relation, &mut columns).await?;
        if !access.insert && !access.update && !access.delete {
            reason = Some("当前账号没有此表的写入权限");
        }
        Some(access)
    } else {
        None
    };
    let fields = projection(driver, &columns);
    let keys = columns
        .iter()
        .filter(|column| column.primary_key)
        .map(|column| identifier(driver, &column.name))
        .collect::<Vec<_>>();
    let order = if !keys.is_empty() {
        format!(" ORDER BY {}", keys.join(", "))
    } else if driver == Driver::Sqlserver {
        " ORDER BY (SELECT NULL)".into()
    } else {
        String::new()
    };
    let fetch = grid::PAGE_SIZE + 1;
    let sql = if driver == Driver::Sqlserver {
        format!(
            "SELECT {fields} FROM {relation}{order} OFFSET {offset} ROWS FETCH NEXT {fetch} ROWS ONLY"
        )
    } else if driver == Driver::Gbase8s {
        format!("SELECT SKIP {offset} FIRST {fetch} {fields} FROM {relation}{order}")
    } else if driver.uses_gauss() || driver == Driver::Dameng {
        format!("SELECT {fields} FROM {relation}{order} LIMIT {fetch} OFFSET {offset}")
    } else {
        format!("SELECT FIRST {fetch} SKIP {offset} {fields} FROM {relation}{order}")
    };
    let result = tokio::time::timeout(
        CONNECT_TIMEOUT,
        session.query(&sql, vec![], grid::PAGE_SIZE),
    )
    .await
    .map_err(|_| invalid("表预览超时"))??;
    if result.truncated && result.rows.is_empty() {
        return Err(invalid("单行超过预览大小上限"));
    }
    Ok(TableData {
        columns,
        rows: result.rows,
        table_revision: None,
        grid_access,
        editable: reason.is_none(),
        read_only_reason: reason,
        has_more: result.truncated,
        write_mode: reason.is_none().then_some(GridWriteMode::Atomic),
        supports_time_range: false,
    })
}

pub(crate) async fn agent_read(
    profile: &Profile,
    scope: &crate::agent::ObjectGrant,
    request: &crate::agent::RecordsRequest,
    offset: u32,
    limit: u32,
) -> Result<crate::agent::RecordsPage> {
    use crate::agent::{FilterValue, RecordsPage, denied};
    let target = profile.network.as_ref().ok_or_else(denied)?;
    let driver = target.driver;
    let native = matches!(
        driver,
        Driver::Sqlserver | Driver::Firebird | Driver::Dameng | Driver::Gbase8s
    ) || driver.uses_gauss()
        || driver.uses_iris();
    if !native {
        return Err(denied());
    }
    let schema = scope.schema.clone().unwrap_or_default();
    let credentials = profile.network_credentials()?;
    let mut session = Session::open(target, &credentials, true).await?;
    let (columns, _) = table_columns(&mut session, target, &schema, &scope.name, true).await?;
    if columns.is_empty() {
        return Err(invalid("对象结构为空或已变更"));
    }
    if (matches!(
        driver,
        Driver::Sqlserver | Driver::Firebird | Driver::Dameng | Driver::Iris
    )) && !columns.iter().any(|column| column.primary_key)
    {
        return Err(invalid("结构化分页查询要求对象具有主键"));
    }
    if columns
        .iter()
        .any(|c| c.primary_key && !scope.fields.contains(&c.name))
    {
        return Err(denied());
    }
    let granted = |name: &str| -> Result<String> {
        if !scope.fields.iter().any(|field| field == name)
            || !columns.iter().any(|column| column.name == name)
        {
            return Err(denied());
        }
        Ok(identifier(driver, name))
    };
    let fields = request
        .fields
        .iter()
        .map(|name| granted(name))
        .collect::<Result<Vec<_>>>()?;
    let mut args = Vec::new();
    let mut predicates = Vec::new();
    for equality in &request.equals {
        let column = granted(&equality.field)?;
        let value = match &equality.value {
            FilterValue::Null => Cell::Null,
            FilterValue::Integer(text) => {
                text.parse::<i64>().map_err(|_| invalid("整数筛选值无效"))?;
                Cell::Integer(text.clone())
            }
            FilterValue::Real(value) => Cell::Real(value.to_string()),
            FilterValue::Text(text) if text.len() <= 4096 => Cell::Text(text.clone()),
            FilterValue::Text(_) => return Err(invalid("筛选字符串超过大小限制")),
        };
        if matches!(value, Cell::Null) {
            predicates.push(format!("{column} IS NULL"));
        } else {
            let placeholder = bind(driver, &mut args, &value);
            predicates.push(format!("{column} = {placeholder}"));
        }
    }
    let mut order = request
        .sort
        .iter()
        .map(|sort| {
            Ok(format!(
                "{} {}",
                granted(&sort.field)?,
                if sort.descending { "DESC" } else { "ASC" }
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    order.extend(
        columns
            .iter()
            .filter(|column| {
                column.primary_key && !request.sort.iter().any(|sort| sort.field == column.name)
            })
            .map(|column| identifier(driver, &column.name)),
    );
    let order = if order.is_empty() {
        if driver == Driver::Sqlserver {
            " ORDER BY (SELECT NULL)".into()
        } else {
            String::new()
        }
    } else {
        format!(" ORDER BY {}", order.join(", "))
    };
    let where_clause = if predicates.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", predicates.join(" AND "))
    };
    let relation = relation(driver, &schema, &scope.name);
    let projection = fields.join(", ");
    let fetch = u64::from(limit) + 1;
    let (sql, read_limit) = if driver.uses_iris() {
        let top = u64::from(offset) + fetch;
        (
            format!("SELECT TOP {top} {projection} FROM {relation}{where_clause}{order}"),
            top as usize,
        )
    } else if driver == Driver::Sqlserver {
        (
            format!(
                "SELECT {projection} FROM {relation}{where_clause}{order} OFFSET {offset} ROWS FETCH NEXT {fetch} ROWS ONLY"
            ),
            fetch as usize,
        )
    } else if driver == Driver::Gbase8s {
        (
            format!(
                "SELECT SKIP {offset} FIRST {fetch} {projection} FROM {relation}{where_clause}{order}"
            ),
            fetch as usize,
        )
    } else if driver.uses_gauss() || driver == Driver::Dameng {
        (
            format!(
                "SELECT {projection} FROM {relation}{where_clause}{order} LIMIT {fetch} OFFSET {offset}"
            ),
            fetch as usize,
        )
    } else {
        (
            format!(
                "SELECT FIRST {fetch} SKIP {offset} {projection} FROM {relation}{where_clause}{order}"
            ),
            fetch as usize,
        )
    };
    let set = tokio::time::timeout(CONNECT_TIMEOUT, session.query_cells(&sql, args, read_limit))
        .await
        .map_err(|_| invalid("Agent 读取超时"))??;
    let mut rows = set.rows;
    if driver.uses_iris() {
        rows = rows.into_iter().skip(offset as usize).collect();
    }
    let mut has_more = set.truncated;
    if rows.len() > limit as usize {
        rows.truncate(limit as usize);
        has_more = true;
    }
    Ok(RecordsPage {
        fields: request.fields.clone(),
        rows,
        has_more,
        source_revision: None,
    })
}

pub(crate) async fn validate_agent_table(
    profile: &Profile,
    scope: &crate::agent::ObjectGrant,
) -> Result<()> {
    let target = profile.network.as_ref().ok_or_else(crate::agent::denied)?;
    if !matches!(
        target.driver,
        Driver::Sqlserver | Driver::Firebird | Driver::Dameng
    ) && target.driver != Driver::Iris
    {
        return Err(crate::agent::denied());
    }
    let credentials = profile.network_credentials()?;
    let mut session = Session::open(target, &credentials, true).await?;
    let schema = scope.schema.as_deref().unwrap_or_default();
    let (columns, _) = table_columns(&mut session, target, schema, &scope.name, true).await?;
    if !columns.iter().any(|column| column.primary_key) {
        return Err(invalid("结构化分页查询要求对象具有主键"));
    }
    if scope
        .fields
        .iter()
        .any(|name| !columns.iter().any(|column| column.name == *name))
    {
        return Err(crate::agent::denied());
    }
    Ok(())
}
async fn table_columns(
    session: &mut Session,
    target: &NetworkTarget,
    schema: &str,
    table: &str,
    read_only: bool,
) -> Result<(Vec<TableColumn>, Option<&'static str>)> {
    let (sql, args) = if target.driver == Driver::Gbase8s {
        ("SELECT CAST(TRIM(c.colname) AS VARCHAR(128)), CAST(MOD(c.coltype,256) AS INTEGER),
            CASE WHEN t.tabtype='T' AND EXISTS (SELECT 1 FROM sysconstraints p JOIN sysindexes i ON i.tabid=p.tabid AND i.idxname=p.idxname
                WHERE p.tabid=t.tabid AND p.constrtype='P' AND c.colno IN (ABS(i.part1),ABS(i.part2),ABS(i.part3),ABS(i.part4),ABS(i.part5),ABS(i.part6),ABS(i.part7),ABS(i.part8),ABS(i.part9),ABS(i.part10),ABS(i.part11),ABS(i.part12),ABS(i.part13),ABS(i.part14),ABS(i.part15),ABS(i.part16))) THEN 1 ELSE 0 END,
            CASE WHEN t.tabtype='T' AND MOD(c.coltype,256) NOT IN (6,18,53) THEN 1 ELSE 0 END
          FROM systables t JOIN syscolumns c ON c.tabid=t.tabid WHERE t.owner=? AND t.tabname=? ORDER BY c.colno", vec![schema.into(), table.into()])
    } else if target.driver == Driver::Dameng {
        ("SELECT col.COLUMN_NAME, col.DATA_TYPE,
                 CASE WHEN o.OBJECT_ID IS NOT NULL AND EXISTS (SELECT 1 FROM SYS.ALL_CONSTRAINTS pk JOIN SYS.ALL_CONS_COLUMNS k
                    ON k.OWNER=pk.OWNER AND k.CONSTRAINT_NAME=pk.CONSTRAINT_NAME AND k.TABLE_NAME=pk.TABLE_NAME
                    WHERE pk.OWNER=col.OWNER AND pk.TABLE_NAME=col.TABLE_NAME AND k.COLUMN_NAME=col.COLUMN_NAME
                      AND pk.CONSTRAINT_TYPE='P' AND pk.STATUS='ENABLED' AND pk.VALIDATED='VALIDATED') THEN 1 ELSE 0 END,
                 CASE WHEN col.VIRTUAL_COLUMN='NO' AND BITAND(sc.INFO2,1)=0 THEN 1 ELSE 0 END
           FROM SYS.ALL_TAB_COLS col
           LEFT JOIN SYS.ALL_OBJECTS o ON o.OWNER=col.OWNER AND o.OBJECT_NAME=col.TABLE_NAME AND o.OBJECT_TYPE='TABLE'
           LEFT JOIN SYS.VSYSCOLUMNS sc ON sc.ID=o.OBJECT_ID AND sc.NAME=col.COLUMN_NAME
           WHERE col.OWNER=? AND col.TABLE_NAME=? AND col.HIDDEN_COLUMN='NO' ORDER BY col.COLUMN_ID", vec![schema.into(), table.into()])
    } else if target.driver == Driver::Sqlserver {
        ("SELECT c.name, COALESCE(TYPE_NAME(c.system_type_id), 'UNKNOWN'),
                CASE WHEN EXISTS (SELECT 1 FROM sys.indexes i JOIN sys.index_columns k
                    ON k.object_id=i.object_id AND k.index_id=i.index_id
                    WHERE i.object_id=o.object_id AND i.is_primary_key=1 AND i.is_disabled=0
                      AND k.column_id=c.column_id AND k.key_ordinal>0) AND o.type='U' THEN 1 ELSE 0 END,
                CASE WHEN c.is_identity=0 AND c.is_computed=0 AND c.generated_always_type=0
                    AND TYPE_NAME(c.system_type_id)<>'timestamp' THEN 1 ELSE 0 END
            FROM sys.columns c JOIN sys.objects o ON o.object_id=c.object_id
            JOIN sys.schemas s ON s.schema_id=o.schema_id
            WHERE s.name=@P1 AND o.name=@P2 AND o.type IN ('U','V') AND c.is_hidden=0
            ORDER BY c.column_id", vec![schema.into(), table.into()])
    } else if target.driver.uses_gauss() {
        ("SELECT a.attname, ty.typname,
                  CASE WHEN EXISTS (SELECT 1 FROM pg_catalog.pg_index ix JOIN pg_catalog.pg_constraint pk
                     ON pk.conindid = ix.indexrelid WHERE ix.indrelid = t.oid AND ix.indisvalid
                     AND pk.contype = 'p' AND a.attnum = ANY(pk.conkey))
                     AND t.relkind = 'r' AND NOT t.relhassubclass THEN 1 ELSE 0 END,
                  CASE WHEN t.relkind = 'r' AND ic.is_generated = 'NEVER' AND ic.is_identity = 'NO'
                       AND pg_catalog.has_column_privilege(t.oid, a.attnum, 'INSERT, UPDATE')
                       THEN 1 ELSE 0 END,
                  CASE WHEN pg_catalog.has_table_privilege(t.oid, 'DELETE') THEN 1 ELSE 0 END
           FROM pg_catalog.pg_attribute a JOIN pg_catalog.pg_class t ON t.oid=a.attrelid
           JOIN pg_catalog.pg_namespace n ON n.oid=t.relnamespace JOIN pg_catalog.pg_type ty ON ty.oid=a.atttypid
           LEFT JOIN information_schema.columns ic ON ic.table_schema=n.nspname
                AND ic.table_name=t.relname AND ic.column_name=a.attname
           WHERE n.nspname=$1 AND t.relname=$2 AND a.attnum>0 AND NOT a.attisdropped
           ORDER BY a.attnum", vec![schema.into(), table.into()])
    } else if target.driver.uses_iris() && read_only {
        (
            "SELECT c.COLUMN_NAME, c.DATA_TYPE,
                CASE WHEN EXISTS (SELECT 1 FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE k
                    WHERE k.TABLE_SCHEMA = c.TABLE_SCHEMA AND k.TABLE_NAME = c.TABLE_NAME
                      AND k.COLUMN_NAME = c.COLUMN_NAME AND k.CONSTRAINT_TYPE = 'PRIMARY KEY')
                     THEN 1 ELSE 0 END,
                0
           FROM INFORMATION_SCHEMA.COLUMNS c
           WHERE c.TABLE_SCHEMA = ? AND c.TABLE_NAME = ? AND c.IS_GENERATED = 'NO'
           ORDER BY c.ORDINAL_POSITION",
            vec![schema.into(), table.into()],
        )
    } else if target.driver.uses_iris() {
        (
            "SELECT c.COLUMN_NAME, c.DATA_TYPE,
                CASE WHEN t.TABLE_TYPE = 'BASE TABLE' AND EXISTS (
                    SELECT 1 FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE k
                    WHERE k.TABLE_SCHEMA = c.TABLE_SCHEMA AND k.TABLE_NAME = c.TABLE_NAME
                      AND k.COLUMN_NAME = c.COLUMN_NAME AND k.CONSTRAINT_TYPE = 'PRIMARY KEY'
                      AND c.IS_GENERATED = 'NO') THEN 1 ELSE 0 END,
                CASE WHEN t.TABLE_TYPE = 'BASE TABLE' AND c.IS_GENERATED = 'NO'
                      AND c.IS_IDENTITY = 'NO' THEN 1 ELSE 0 END
           FROM INFORMATION_SCHEMA.COLUMNS c JOIN INFORMATION_SCHEMA.TABLES t
             ON t.TABLE_SCHEMA = c.TABLE_SCHEMA AND t.TABLE_NAME = c.TABLE_NAME
           WHERE %EXACT(c.TABLE_SCHEMA) = ? AND %EXACT(c.TABLE_NAME) = ?
           ORDER BY c.ORDINAL_POSITION",
            vec![schema.into(), table.into()],
        )
    } else {
        check_firebird_schema(target, schema)?;
        ("SELECT TRIM(rf.RDB$FIELD_NAME), COALESCE(TRIM(t.RDB$TYPE_NAME), 'UNKNOWN'),
                CASE WHEN EXISTS (SELECT 1 FROM RDB$RELATION_CONSTRAINTS rc JOIN RDB$INDEX_SEGMENTS ix
                    ON ix.RDB$INDEX_NAME=rc.RDB$INDEX_NAME WHERE rc.RDB$RELATION_NAME=rf.RDB$RELATION_NAME
                    AND rc.RDB$CONSTRAINT_TYPE='PRIMARY KEY' AND ix.RDB$FIELD_NAME=rf.RDB$FIELD_NAME)
                    THEN 1 ELSE 0 END,
                CASE WHEN f.RDB$COMPUTED_BLR IS NULL AND rf.RDB$GENERATOR_NAME IS NULL THEN 1 ELSE 0 END
            FROM RDB$RELATION_FIELDS rf JOIN RDB$FIELDS f ON f.RDB$FIELD_NAME=rf.RDB$FIELD_SOURCE
            LEFT JOIN RDB$TYPES t ON t.RDB$FIELD_NAME='RDB$FIELD_TYPE' AND t.RDB$TYPE=f.RDB$FIELD_TYPE
            WHERE rf.RDB$RELATION_NAME=? ORDER BY rf.RDB$FIELD_POSITION", vec![table.into()])
    };
    let set = tokio::time::timeout(CONNECT_TIMEOUT, session.query(sql, args, sqlite::ROW_LIMIT))
        .await
        .map_err(|_| invalid("读取表结构超时"))??;
    if set.truncated || set.rows.is_empty() {
        return Err(invalid("对象结构为空或超过显示上限"));
    }
    let mut columns = set
        .rows
        .iter()
        .map(|row| {
            Ok(TableColumn {
                name: field(row, 0)?.into(),
                declared_type: if target.driver == Driver::Gbase8s {
                    gbase_type(field(row, 1)?).into()
                } else {
                    field(row, 1)?.into()
                },
                primary_key: field(row, 2)? == "1",
                writable: field(row, 3)? == "1",
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let reason = if read_only {
        Some("连接已设为只读")
    } else if !columns.iter().any(|column| column.primary_key) {
        Some("表没有可用于定位行的主键")
    } else if target.driver.uses_gauss()
        && !columns.iter().any(|column| column.writable)
        && field(&set.rows[0], 4)? != "1"
    {
        Some("当前账号没有此表的写入权限")
    } else if columns
        .iter()
        .any(|column| !grid_type(target.driver, &column.declared_type))
    {
        Some("表包含尚未支持网格写入的数据类型")
    } else {
        None
    };
    if reason.is_some() {
        for column in &mut columns {
            column.writable = false;
        }
    }
    Ok((columns, reason))
}

fn gbase_type(code: &str) -> &str {
    match code {
        "0" => "CHAR",
        "1" => "SMALLINT",
        "2" => "INTEGER",
        "3" => "FLOAT",
        "4" => "SMALLFLOAT",
        "5" => "DECIMAL",
        "6" => "SERIAL",
        "7" => "DATE",
        "8" => "MONEY",
        "10" => "DATETIME",
        "11" => "BYTE",
        "12" => "TEXT",
        "13" => "VARCHAR",
        "14" => "INTERVAL",
        "16" => "NVARCHAR",
        "52" => "BIGINT",
        "53" => "BIGSERIAL",
        _ => code,
    }
}

fn grid_type(driver: Driver, kind: &str) -> bool {
    if driver == Driver::Sqlserver {
        matches!(
            kind,
            "tinyint"
                | "smallint"
                | "int"
                | "bigint"
                | "float"
                | "real"
                | "bit"
                | "char"
                | "varchar"
                | "nchar"
                | "nvarchar"
                | "binary"
                | "varbinary"
                | "decimal"
                | "numeric"
                | "money"
                | "smallmoney"
                | "uniqueidentifier"
                | "date"
                | "time"
                | "datetime"
                | "smalldatetime"
                | "datetime2"
                | "datetimeoffset"
                | "timestamp"
        )
    } else if driver == Driver::Gbase8s {
        matches!(
            kind,
            "CHAR"
                | "SMALLINT"
                | "INTEGER"
                | "FLOAT"
                | "SMALLFLOAT"
                | "DECIMAL"
                | "SERIAL"
                | "VARCHAR"
                | "NVARCHAR"
                | "BIGINT"
                | "BIGSERIAL"
        )
    } else if driver == Driver::Dameng {
        matches!(
            kind,
            "TINYINT"
                | "SMALLINT"
                | "INT"
                | "INTEGER"
                | "BIGINT"
                | "BIT"
                | "FLOAT"
                | "REAL"
                | "DOUBLE"
                | "DOUBLE PRECISION"
                | "DECIMAL"
                | "NUMERIC"
                | "NUMBER"
                | "CHAR"
                | "VARCHAR"
                | "VARCHAR2"
                | "VARBINARY"
                | "BINARY"
                | "RAW"
        )
    } else if driver.uses_iris() {
        matches!(
            kind,
            "tinyint"
                | "smallint"
                | "integer"
                | "bigint"
                | "char"
                | "varchar"
                | "numeric"
                | "decimal"
        )
    } else if driver.uses_gauss() {
        matches!(
            kind,
            "int2"
                | "int4"
                | "int8"
                | "float4"
                | "float8"
                | "numeric"
                | "text"
                | "varchar"
                | "bpchar"
                | "bool"
                | "bytea"
                | "date"
                | "time"
                | "timestamp"
                | "timestamptz"
                | "uuid"
        )
    } else {
        matches!(
            kind,
            "SHORT"
                | "LONG"
                | "INT64"
                | "INT128"
                | "FLOAT"
                | "DOUBLE"
                | "TEXT"
                | "VARYING"
                | "BOOLEAN"
        )
    }
}

pub(crate) async fn apply(
    profile: &Profile,
    schema: &str,
    table: &str,
    expected: &[String],
    changes: Vec<Change>,
) -> Result<usize> {
    if profile.read_only {
        return Err(invalid("此连接为只读"));
    }
    if changes.len() > grid::PAGE_SIZE * 2 {
        return Err(invalid("单次提交的行数超过上限"));
    }
    let target = profile
        .network
        .as_ref()
        .ok_or_else(|| invalid("请选择网络数据库连接"))?;
    let mut session = Session::open(target, &profile.network_credentials()?, false).await?;
    if target.driver.uses_iris() {
        let Session::Worker(worker) = &mut session else {
            unreachable!("InterSystems uses the Go worker");
        };
        let relation = relation(target.driver, schema, table);
        tokio::time::timeout(CONNECT_TIMEOUT, async {
            worker
                .execute("SET TRANSACTION ISOLATION LEVEL READ COMMITTED", &[], 0)
                .await?
                .status()?;
            worker
                .execute(&format!("LOCK TABLE {relation} IN EXCLUSIVE MODE"), &[], 0)
                .await?
                .status()
        })
        .await
        .map_err(|_| invalid("等待 InterSystems 表锁超时"))??;
    }
    if target.driver == Driver::Gbase8s {
        // Under the default isolation, closing the SQLI cursor releases its row lock.
        session
            .query("SET ISOLATION TO REPEATABLE READ", vec![], 0)
            .await?;
    }
    session.grid_transaction(false).await?;
    let result = apply_changes(&mut session, target, schema, table, expected, &changes).await;
    if let Err(error) = result {
        let _ = tokio::time::timeout(CONNECT_TIMEOUT, session.rollback()).await;
        return Err(error);
    }
    tokio::time::timeout(CONNECT_TIMEOUT, session.grid_transaction(true))
        .await
        .map_err(|_| Error::GridCommitUnknown)?
        .map_err(|error| match error {
            Error::ConnectionLost => Error::GridCommitUnknown,
            error => error,
        })?;
    Ok(changes.len())
}

async fn apply_changes(
    session: &mut Session,
    target: &NetworkTarget,
    schema: &str,
    table: &str,
    expected: &[String],
    changes: &[Change],
) -> Result<()> {
    let driver = target.driver;
    let relation = relation(driver, schema, table);
    if driver.uses_gauss() {
        // 在同一事务内先取得目标表的锁，再复核主键和可写列。
        let lock = format!("LOCK TABLE {relation} IN ROW EXCLUSIVE MODE NOWAIT");
        session.query(&lock, vec![], 0).await?;
        session
            .query("SET LOCAL bytea_output = 'hex'", vec![], 0)
            .await?;
    }
    let (columns, reason) = table_columns(session, target, schema, table, false).await?;
    if let Some(reason) = reason {
        return Err(invalid(reason));
    }
    if columns.iter().map(|column| &column.name).ne(expected) {
        return Err(invalid("表结构已变更，请刷新后编辑"));
    }
    let mut columns = columns;
    let access = if driver == Driver::Firebird {
        Some(firebird_grid_access(session, &relation, &mut columns).await?)
    } else {
        None
    };
    let fields = projection(driver, &columns);
    for (index, change) in changes.iter().enumerate() {
        if let Some(access) = &access {
            access
                .check_permissions(&columns, change)
                .map_err(|error| error.at_grid_change(index))?;
        }
        apply_one(session, driver, &relation, &fields, &columns, change)
            .await
            .map_err(|error| error.at_grid_change(index))?;
    }
    Ok(())
}

async fn apply_one(
    session: &mut Session,
    driver: Driver,
    relation: &str,
    fields: &str,
    columns: &[TableColumn],
    change: &Change,
) -> Result<()> {
    let (values, original) = match change {
        Change::Insert { values } => (values.as_slice(), None),
        Change::Update { values, original } => (values.as_slice(), Some(original)),
        Change::Delete { original } => (&[][..], Some(original)),
    };
    let mut args = Vec::new();
    let mut seen = HashSet::new();
    let mut assignments = Vec::new();
    for value in values {
        let column = columns
            .get(value.column)
            .filter(|column| column.writable)
            .ok_or_else(|| invalid("字段不可编辑"))?;
        if !seen.insert(value.column) {
            return Err(invalid("字段重复"));
        }
        if driver.uses_gauss()
            && let Cell::Blob(bytes) = &value.value
        {
            grid::grid_blob_hex(bytes)?;
        }
        let slot = bind(driver, &mut args, &value.value);
        assignments.push((identifier(driver, &column.name), slot));
    }
    let sql = if let Some(original) = original {
        let mut key_args = Vec::new();
        let predicate = key_predicate(driver, columns, original, &mut key_args)?;
        let locking = if driver == Driver::Sqlserver {
            format!("SELECT {fields} FROM {relation} WITH (UPDLOCK, HOLDLOCK) WHERE {predicate}")
        } else if driver.uses_gauss() || matches!(driver, Driver::Dameng | Driver::Gbase8s) {
            format!("SELECT {fields} FROM {relation} WHERE {predicate} FOR UPDATE")
        } else if driver.uses_iris()
            || (driver == Driver::Firebird && matches!(change, Change::Delete { .. }))
        {
            format!("SELECT {fields} FROM {relation} WHERE {predicate}")
        } else {
            format!("SELECT {fields} FROM {relation} WHERE {predicate} WITH LOCK")
        };
        let actual = session.query_cells(&locking, key_args, 2).await?;
        if actual.truncated || actual.rows.as_slice() != std::slice::from_ref(original) {
            return Err(invalid("行已变化或已删除，整批变更已撤销"));
        }
        let predicate = key_predicate(driver, columns, original, &mut args)?;
        if driver == Driver::Firebird && matches!(change, Change::Delete { .. }) {
            // WITH LOCK 要求 UPDATE 权限。DELETE RETURNING 返回实际删除的原行，
            // 在同一事务提交前比较，发生并发变化时由上层整批回滚。
            let deleted = session
                .firebird_delete(
                    format!("DELETE FROM {relation} WHERE {predicate} RETURNING {fields}"),
                    args,
                )
                .await?;
            if deleted != *original {
                return Err(invalid("行已变化或已删除，整批变更已撤销"));
            }
            return Ok(());
        }
        match change {
            Change::Delete { .. } => format!("DELETE FROM {relation} WHERE {predicate}"),
            _ if assignments.is_empty() => return Err(invalid("修改至少需要一个字段")),
            _ => {
                let assignments = assignments
                    .iter()
                    .map(|(field, slot)| format!("{field} = {slot}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                format!("UPDATE {relation} SET {assignments} WHERE {predicate}")
            }
        }
    } else if assignments.is_empty() {
        format!("INSERT INTO {relation} DEFAULT VALUES")
    } else {
        let (fields, slots): (Vec<_>, Vec<_>) = assignments.into_iter().unzip();
        format!(
            "INSERT INTO {relation} ({}) VALUES ({})",
            fields.join(", "),
            slots.join(", ")
        )
    };
    if session.change(&sql, args).await? != 1 {
        return Err(invalid("受影响行数与变更预览不符"));
    }
    Ok(())
}

fn key_predicate(
    driver: Driver,
    columns: &[TableColumn],
    original: &[Cell],
    args: &mut Vec<Cell>,
) -> Result<String> {
    if columns.len() != original.len() {
        return Err(invalid("原始行结构已变更"));
    }
    columns
        .iter()
        .zip(original)
        .filter(|(column, _)| column.primary_key)
        .map(|(column, value)| {
            if matches!(value, Cell::Null) {
                return Err(invalid("主键缺少有效值"));
            }
            Ok(format!(
                "{} = {}",
                identifier(driver, &column.name),
                bind(driver, args, value)
            ))
        })
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join(" AND "))
}

fn bind(driver: Driver, args: &mut Vec<Cell>, value: &Cell) -> String {
    args.push(value.clone());
    if driver == Driver::Sqlserver {
        format!("@P{}", args.len())
    } else if driver.uses_gauss() {
        format!("${}", args.len())
    } else {
        "?".into()
    }
}

fn projection(driver: Driver, columns: &[TableColumn]) -> String {
    columns
        .iter()
        .map(|column| {
            let name = identifier(driver, &column.name);
            if driver.uses_iris() && matches!(column.declared_type.as_str(), "numeric" | "decimal")
            {
                // Keep the exact value for original-row comparisons and subsequent binds.
                format!("CAST({name} AS VARCHAR(128)) AS {name}")
            } else {
                name
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn relation(driver: Driver, schema: &str, table: &str) -> String {
    let name = identifier(driver, table);
    if driver != Driver::Firebird {
        format!("{}.{name}", identifier(driver, schema))
    } else {
        name
    }
}

fn identifier(driver: Driver, name: &str) -> String {
    if driver == Driver::Sqlserver {
        format!("[{}]", name.replace(']', "]]"))
    } else if driver == Driver::Hive {
        crate::mysql_grid::identifier(name)
    } else if driver.uses_iris()
        && name.bytes().enumerate().all(|(index, byte)| {
            byte.is_ascii_alphabetic()
                || matches!(byte, b'_' | b'%')
                || (index > 0 && byte.is_ascii_digit())
        })
        && !name.is_empty()
    {
        name.into()
    } else {
        grid::identifier(name)
    }
}

async fn browse_worker_table(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
    schema: &str,
    table: &str,
    offset: u32,
    read_only: bool,
) -> Result<TableData> {
    let driver = target.driver;
    let from = relation(driver, schema, table);
    let count = grid::PAGE_SIZE + 1;
    let mut session = Session::open(target, credentials, true).await?;
    let (mut columns, reason) = if driver.uses_iris() && !read_only {
        table_columns(&mut session, target, schema, table, false).await?
    } else {
        let columns = columns(target, credentials, schema, table).await?;
        if columns.is_empty() {
            return Err(invalid("对象结构为空或已变更"));
        }
        (
            columns
                .into_iter()
                .map(|column| TableColumn {
                    primary_key: false,
                    name: column.name,
                    declared_type: column.declared_type,
                    writable: false,
                })
                .collect(),
            Some(if read_only {
                "连接已设为只读"
            } else if driver == Driver::Hive {
                "Hive 表未确认唯一行标识，按可排序标量列预览，同值行顺序可能变化"
            } else {
                "此适配器的网格提交尚未启用"
            }),
        )
    };
    let sql = if driver == Driver::Hive {
        let order = grid::scalar_order(
            columns
                .iter()
                .map(|column| (column.name.as_str(), column.declared_type.as_str())),
            |name| identifier(driver, name),
        );
        format!("SELECT * FROM {from}{order} LIMIT {offset}, {count}")
    } else {
        let end = (offset as usize)
            .checked_add(count)
            .filter(|end| *end <= sqlite::ROW_LIMIT)
            .ok_or_else(|| invalid("此预览已达到浏览上限，可在 SQL 编辑器按键值继续查询"))?;
        let catalog = session
            .query(
                "SELECT COLUMN_NAME FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE
             WHERE TABLE_SCHEMA = ? AND TABLE_NAME = ? AND CONSTRAINT_TYPE = 'PRIMARY KEY'
             ORDER BY ORDINAL_POSITION",
                vec![schema.into(), table.into()],
                sqlite::ROW_LIMIT,
            )
            .await?;
        let keys = catalog
            .rows
            .iter()
            .map(|row| field(row, 0))
            .collect::<Result<Vec<_>>>()?;
        if read_only {
            for column in &mut columns {
                column.primary_key = keys.contains(&column.name.as_str());
            }
        }
        let order = if keys.is_empty() {
            String::new()
        } else {
            let names = keys
                .iter()
                .map(|key| format!("{from}.{}", identifier(driver, key)))
                .collect::<Vec<_>>();
            format!(" ORDER BY {}", names.join(", "))
        };
        // 视图及部分表没有 %ID，继续使用可见列投影。
        let selected = projection(driver, &columns);
        format!("SELECT TOP {end} {selected} FROM {from}{order}")
    };
    let limit = if driver == Driver::Hive {
        count
    } else {
        offset as usize + count
    };
    let set = tokio::time::timeout(CONNECT_TIMEOUT, session.query(&sql, vec![], limit))
        .await
        .map_err(|_| invalid("表预览超时"))??;
    let mut rows = set.rows.into_iter().skip(if driver.uses_iris() {
        offset as usize
    } else {
        0
    });
    let page: Vec<_> = rows.by_ref().take(grid::PAGE_SIZE).collect();
    if set.truncated && page.is_empty() {
        return Err(invalid("达到预览字节上限，可在 SQL 编辑器选择需要的字段"));
    }
    Ok(TableData {
        columns,
        rows: page,
        table_revision: None,
        grid_access: None,
        editable: reason.is_none(),
        read_only_reason: reason,
        has_more: rows.next().is_some() || set.truncated,
        write_mode: reason.is_none().then_some(GridWriteMode::Atomic),
        supports_time_range: false,
    })
}

fn tds_query(sql: &str, params: Vec<Cell>) -> Result<Query<'_>> {
    let mut query = Query::new(sql);
    for cell in params {
        match cell {
            Cell::Null => query.bind(None::<&str>),
            Cell::Blob(value) => query.bind(grid::decode_grid_blob(&value)?),
            Cell::Text(value) | Cell::Integer(value) | Cell::Real(value) | Cell::Decimal(value) => {
                query.bind(value)
            }
        }
    }
    Ok(query)
}

fn firebird_param(cell: Cell) -> Result<SqlType> {
    let malformed = || invalid("字段值与 Firebird 类型不匹配");
    Ok(match cell {
        Cell::Null => SqlType::Null,
        Cell::Blob(value) => SqlType::Octets(grid::decode_grid_blob(&value)?),
        Cell::Integer(value) => match value.parse::<i64>() {
            Ok(value) => SqlType::Integer(value),
            Err(_) => SqlType::Int128(value.parse().map_err(|_| malformed())?),
        },
        Cell::Real(value) => SqlType::Floating(
            value
                .parse::<f64>()
                .ok()
                .filter(|value| value.is_finite())
                .ok_or_else(malformed)?,
        ),
        Cell::Text(value) | Cell::Decimal(value) => SqlType::Text(value),
    })
}

async fn firebird_grid_access(
    session: &mut Session,
    relation: &str,
    columns: &mut [TableColumn],
) -> Result<GridAccess> {
    let Session::Firebird(db, active) = session else {
        unreachable!("Firebird permissions require a Firebird session");
    };
    let mut connection = db.take().ok_or(Error::ConnectionLost)?;
    let names: Vec<_> = columns
        .iter()
        .filter(|column| column.writable)
        .map(|column| column.name.clone())
        .collect();
    let relation = relation.to_owned();
    let own_transaction = !*active;
    let operation = tokio::task::spawn_blocking(move || {
        // 仅准备语句，由服务端核对当前身份和列权限，不执行 DML 或触发器。
        let result = (|| -> Result<GridAccess> {
            if own_transaction {
                connection.begin_transaction().map_err(firebird_error)?;
            }
            let insert = if names.is_empty() {
                format!("INSERT INTO {relation} DEFAULT VALUES")
            } else {
                let fields = names
                    .iter()
                    .map(|name| grid::identifier(name))
                    .collect::<Vec<_>>()
                    .join(", ");
                let parameters = vec!["?"; names.len()].join(", ");
                format!("INSERT INTO {relation} ({fields}) VALUES ({parameters})")
            };
            let insert = firebird_can_prepare(&mut connection, &insert)?;
            let delete = firebird_can_prepare(
                &mut connection,
                &format!("DELETE FROM {relation} WHERE 1=0"),
            )?;
            let mut update_fields = Vec::new();
            for name in names {
                let field = grid::identifier(&name);
                if firebird_can_prepare(
                    &mut connection,
                    &format!("UPDATE {relation} SET {field}=? WHERE 1=0"),
                )? {
                    update_fields.push(name);
                }
            }
            Ok(GridAccess {
                fixed_key: Vec::new(),
                insert,
                update: !update_fields.is_empty(),
                delete,
                update_fields: Some(update_fields),
            })
        })();
        let rollback = if own_transaction {
            connection.rollback().map_err(firebird_error)
        } else {
            Ok(())
        };
        (
            connection,
            result.and_then(|access| rollback.map(|()| access)),
        )
    });
    let (connection, result) = tokio::time::timeout(CONNECT_TIMEOUT, operation)
        .await
        .map_err(|_| invalid("核对 Firebird 写入权限超时"))?
        .map_err(|_| Error::ConnectionLost)?;
    *db = Some(connection);
    let access = result?;
    for column in columns {
        column.writable &= access.insert
            || access
                .update_fields
                .as_ref()
                .is_some_and(|fields| fields.contains(&column.name));
    }
    Ok(access)
}

fn firebird_can_prepare(db: &mut SimpleConnection, sql: &str) -> Result<bool> {
    match db.describe_statement(sql, false) {
        Ok(_) => Ok(true),
        Err(rsfbclient::FbError::Sql { code: -551, .. }) => Ok(false),
        Err(error) => Err(firebird_error(error)),
    }
}

async fn catalog_query(
    target: &NetworkTarget,
    credentials: &NetworkCredentials,
    sql: &str,
    params: Vec<String>,
) -> Result<ResultSet> {
    let mut session = Session::open(target, credentials, true).await?;
    let set = tokio::time::timeout(
        CONNECT_TIMEOUT,
        session.query(sql, params, sqlite::ROW_LIMIT),
    )
    .await
    .map_err(|_| invalid("读取数据库目录超时"))??;
    if set.truncated {
        return Err(invalid("数据库目录超过显示上限"));
    }
    Ok(set)
}

fn firebird_execute(
    db: &mut SimpleConnection,
    sql: &str,
    read_only: bool,
    active: &mut bool,
    bytes: &mut usize,
) -> Result<ResultSet> {
    let command = sql.trim();
    match command.to_ascii_uppercase().as_str() {
        "BEGIN" | "SET TRANSACTION" if !read_only && !*active => {
            db.begin_transaction().map_err(firebird_error)?;
            *active = true;
        }
        "COMMIT" | "ROLLBACK" if !read_only && *active => {
            if command.eq_ignore_ascii_case("COMMIT") {
                db.commit()
            } else {
                db.rollback()
            }
            .map_err(firebird_error)?;
            *active = false;
        }
        _ => {
            let description = db
                .describe_statement(command, false)
                .map_err(firebird_error)?;
            let kind = description.statement_type;
            if read_only && kind != StmtType::Select {
                return Err(invalid("此只读连接仅接受 Firebird 查询"));
            }
            if matches!(
                kind,
                StmtType::StartTrans | StmtType::Commit | StmtType::Rollback
            ) {
                return Err(invalid(
                    "请使用 BEGIN、COMMIT 或 ROLLBACK 控制 Firebird 标签事务",
                ));
            }
            if matches!(kind, StmtType::Select | StmtType::SelectForUpd) {
                return firebird_query(db, command, vec![], sqlite::ROW_LIMIT, bytes);
            }
            if !description.columns.is_empty() {
                let row: rsfbclient::Row =
                    db.execute_returnable(command, ()).map_err(firebird_error)?;
                let columns = description
                    .columns
                    .into_iter()
                    .map(|col| col.name)
                    .collect();
                let mut result = ResultSet {
                    columns,
                    ..empty_set()
                };
                push_row(
                    &mut result,
                    row.cols
                        .into_iter()
                        .map(|col| firebird_value(col.value))
                        .collect(),
                    1,
                    bytes,
                );
                return Ok(result);
            }
            let affected = db.execute(command, ()).map_err(firebird_error)?;
            return Ok(ResultSet {
                affected: Some(affected as u64),
                ..empty_set()
            });
        }
    }
    Ok(empty_set())
}

fn firebird_query(
    db: &mut SimpleConnection,
    sql: &str,
    params: Vec<SqlType>,
    limit: usize,
    bytes: &mut usize,
) -> Result<ResultSet> {
    let mut result = empty_set();
    let rows = db
        .query_iter_with_columns::<_, rsfbclient::Row>(sql, params, &mut result.columns)
        .map_err(firebird_error)?;
    for row in rows {
        let row = row
            .map_err(firebird_error)?
            .cols
            .into_iter()
            .map(|column| firebird_value(column.value))
            .collect();
        if !push_row(&mut result, row, limit, bytes) {
            break;
        }
    }
    Ok(result)
}

fn firebird_value(value: SqlType) -> Cell {
    match value {
        SqlType::Text(value) | SqlType::TextBlob(value) => Cell::Text(value),
        SqlType::Integer(value) => Cell::Integer(value.to_string()),
        SqlType::Int128(value) => Cell::Integer(value.to_string()),
        SqlType::Floating(value) => Cell::Real(value.to_string()),
        SqlType::Decimal(value) => Cell::Decimal(value.to_string()),
        SqlType::Timestamp(value) => Cell::Text(value.to_string()),
        SqlType::Binary(value) | SqlType::Octets(value) => sqlite::blob(&value),
        SqlType::Boolean(value) => Cell::Text(value.to_string()),
        SqlType::Array(_) => Cell::Text("ARRAY".into()),
        SqlType::Null => Cell::Null,
    }
}

fn tds_value(data: ColumnData<'static>) -> Result<Cell> {
    fn render<T: ToString>(value: Option<T>, kind: fn(String) -> Cell) -> Cell {
        value.map_or(Cell::Null, |value| kind(value.to_string()))
    }
    Ok(match data {
        ColumnData::U8(value) => render(value, Cell::Integer),
        ColumnData::I16(value) => render(value, Cell::Integer),
        ColumnData::I32(value) => render(value, Cell::Integer),
        ColumnData::I64(value) => render(value, Cell::Integer),
        ColumnData::F32(value) => render(value, Cell::Real),
        ColumnData::F64(value) => render(value, Cell::Real),
        ColumnData::Bit(value) => render(value, Cell::Text),
        ColumnData::String(value) => render(value, Cell::Text),
        ColumnData::Guid(value) => render(value, Cell::Text),
        ColumnData::Numeric(value) => render(value, Cell::Decimal),
        ColumnData::Binary(value) => value.map_or(Cell::Null, |value| sqlite::blob(&value)),
        ColumnData::Xml(value) => render(value, Cell::Text),
        ColumnData::Date(_) => render(NaiveDate::from_sql(&data).map_err(tds_error)?, Cell::Text),
        ColumnData::Time(_) => render(NaiveTime::from_sql(&data).map_err(tds_error)?, Cell::Text),
        ColumnData::DateTimeOffset(_) => render(
            DateTime::<FixedOffset>::from_sql(&data).map_err(tds_error)?,
            Cell::Text,
        ),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => {
            render(
                NaiveDateTime::from_sql(&data).map_err(tds_error)?,
                Cell::Text,
            )
        }
    })
}

fn send_tds_tail(results: &[ResultSet], batch: &mut RowBatch<'_>) {
    let index = results.len() - 1;
    let result = &results[index];
    let end = result.rows.len();
    let sent = end / sqlite::BATCH_ROWS * sqlite::BATCH_ROWS;
    if sent < end {
        batch(index, result, sent..end);
    }
}

fn push_tds_result(output: &mut QueryOutput, result: ResultSet) {
    if output.results.len() < sqlite::RESULT_SETS {
        output.results.push(result);
    } else {
        output.results_truncated = true;
    }
}

pub(crate) fn push_row(
    result: &mut ResultSet,
    row: Vec<Cell>,
    limit: usize,
    bytes: &mut usize,
) -> bool {
    let size: usize = row
        .iter()
        .map(|cell| cell.display().len().saturating_add(16))
        .sum();
    if result.truncated || result.rows.len() >= limit || size > *bytes {
        result.truncated = true;
        return false;
    }
    *bytes -= size;
    result.rows.push(row);
    true
}

pub(crate) fn empty_set() -> ResultSet {
    ResultSet {
        columns: vec![],
        rows: vec![],
        affected: None,
        truncated: false,
    }
}

fn field(row: &[Cell], index: usize) -> Result<&str> {
    row.get(index)
        .filter(|value| !matches!(value, Cell::Null))
        .map(Cell::display)
        .ok_or_else(|| invalid("数据库返回了意外的目录结构"))
}

fn check_firebird_schema(target: &NetworkTarget, schema: &str) -> Result<()> {
    if target.database == schema {
        Ok(())
    } else {
        Err(invalid("Firebird 对象不属于当前连接的数据库"))
    }
}

fn tds_connect_error(error: tiberius::error::Error) -> Error {
    use tiberius::error::{Error as TdsError, IoErrorKind};

    match error {
        TdsError::Server(server) => {
            let reason = match server.code() {
                18456 => "登录被拒绝，请核对账号和认证配置",
                4060 => "无法打开目标数据库，请核对库名和访问权限",
                _ => "服务器拒绝连接",
            };
            invalid(&format!("SQL Server {reason}（错误码 {}）", server.code()))
        }
        TdsError::Tls(_) => invalid("SQL Server TLS 握手失败，请核对主机名和证书"),
        TdsError::Io {
            kind: IoErrorKind::TimedOut,
            ..
        } => invalid("SQL Server 连接超时"),
        _ => invalid("SQL Server 登录失败，请核对地址、认证和 TLS"),
    }
}

fn tds_error(error: tiberius::error::Error) -> Error {
    if let Some(code) = error.code() {
        return invalid(&format!("SQL Server 返回错误 {code}"));
    }
    Error::ConnectionLost
}

fn firebird_connect_error(error: rsfbclient::FbError) -> Error {
    use std::io::ErrorKind;

    // 原始消息和状态向量参数可能包含服务器路径和连接信息。
    match error {
        rsfbclient::FbError::Io(io) => invalid(match io.kind() {
            ErrorKind::TimedOut => "Firebird 连接超时，请核对服务状态和网络",
            ErrorKind::ConnectionRefused => "Firebird 连接被拒绝，请核对主机、端口和服务状态",
            ErrorKind::ConnectionReset
            | ErrorKind::UnexpectedEof
            | ErrorKind::ConnectionAborted => "Firebird 握手期间连接中断，请核对服务状态和协议设置",
            _ => "Firebird 通信失败，请核对主机、端口和网络",
        }),
        rsfbclient::FbError::Sql {
            diagnostics, code, ..
        } => {
            let Some(gds) = diagnostics.primary_gds_code() else {
                return invalid(&format!("Firebird 连接失败（SQLCODE {code}）"));
            };
            let reason = match gds {
                335544472 | 335544750 | 335545106 => "认证失败，请核对账号和密码",
                335544344 | 335544734 => "无法访问数据库文件，请核对服务器路径、别名和文件权限",
                335544352 => "数据库访问被拒绝，请核对账号权限",
                335544375 | 335544528 => "数据库不可用，请核对数据库名称和服务状态",
                335544721 | 335544722 => "网络连接失败，请核对主机和端口",
                335545064 | 335545066 | 335545067 => "加密协商失败，请核对 WireCrypt 设置",
                _ => "连接失败",
            };
            invalid(&format!("Firebird {reason}（GDS {gds}）"))
        }
        rsfbclient::FbError::Other(_) => invalid("Firebird 连接失败，请核对协议版本和认证设置"),
    }
}

fn firebird_error(error: rsfbclient::FbError) -> Error {
    match error {
        // ISC status code for an operation cancelled by the server.
        rsfbclient::FbError::Sql { diagnostics, .. }
            if diagnostics.primary_gds_code() == Some(335544794) =>
        {
            Error::QueryInterrupted
        }
        rsfbclient::FbError::Sql { code: -551, .. } => {
            invalid("Firebird 权限不足，请核对当前账号对目标表、字段或操作的授权（SQLCODE -551）")
        }
        rsfbclient::FbError::Sql { code, .. } => invalid(&format!("Firebird 返回错误 {code}")),
        _ => Error::ConnectionLost,
    }
}

fn firebird_delete_error(error: rsfbclient::FbError) -> Error {
    if let rsfbclient::FbError::Sql {
        code: -596,
        ref diagnostics,
        ..
    } = error
        && diagnostics.primary_gds_code() == Some(335544374)
    {
        return invalid("行已变化或已删除，整批变更已撤销");
    }
    firebird_error(error)
}

fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}

fn iris_reads_rows(sql: &str) -> Result<bool> {
    use sqlparser::{
        ast::Statement,
        dialect::MsSqlDialect,
        parser::Parser,
        tokenizer::{Token, Tokenizer},
    };

    if let Ok(mut statements) = Parser::parse_sql(&MsSqlDialect {}, sql) {
        if statements.len() != 1 {
            return Err(invalid("IRIS 与 Caché 的当前语句需要恰好一条 SQL 命令"));
        }
        return Ok(matches!(statements.remove(0), Statement::Query(_)));
    }
    // COMPUTECODE 等原生建表选项交由服务端解析。只读连接此前仍经过 AST 检查。
    let mut tokens = Tokenizer::new(&MsSqlDialect {}, sql)
        .tokenize()
        .map_err(|_| invalid("IRIS 与 Caché 需要可识别的单条 SQL 语句"))?;
    tokens.retain(|token| !matches!(token, Token::Whitespace(_) | Token::EOF));
    if tokens.last() == Some(&Token::SemiColon) {
        tokens.pop();
    }
    let native_table_ddl = matches!(tokens.as_slice(),
        [Token::Word(action), Token::Word(object), ..]
            if action.quote_style.is_none() && object.quote_style.is_none()
                && (action.value.eq_ignore_ascii_case("CREATE") || action.value.eq_ignore_ascii_case("ALTER"))
                && object.value.eq_ignore_ascii_case("TABLE"));
    if native_table_ddl && !tokens.contains(&Token::SemiColon) {
        return Ok(false);
    }
    Err(invalid("IRIS 与 Caché 需要可识别的单条 SQL 语句"))
}

#[cfg(test)]
mod tests {
    use super::{firebird_connect_error, firebird_delete_error, firebird_error, iris_reads_rows};

    #[test]
    fn firebird_delete_no_row_is_a_concurrent_change() {
        use rsfbclient::{FbError, SqlDiagnostics};
        for (gds, hint) in [
            (335544374, "行已变化或已删除"),
            (999999999, "返回错误 -596"),
        ] {
            let message = firebird_delete_error(FbError::Sql {
                msg: "private-user@private-host/private.fdb".into(),
                code: -596,
                diagnostics: Box::new(SqlDiagnostics {
                    gds_codes: vec![gds],
                    ..Default::default()
                }),
            })
            .to_string();
            assert!(message.contains(hint));
            assert!(!message.contains("private"));
        }
    }

    #[test]
    fn firebird_permission_errors_exclude_private_details_and_preserve_cancellation() {
        use rsfbclient::{FbError, SqlDiagnostics};

        for (code, gds, hint) in [
            (-551, 335544352, "权限不足"),
            (-551, 335544794, "取消"),
            (-104, 335544569, "返回错误 -104"),
        ] {
            let error = firebird_error(FbError::Sql {
                msg: "private-user@private-host/private.fdb".into(),
                code,
                diagnostics: Box::new(SqlDiagnostics {
                    gds_codes: vec![gds],
                    ..Default::default()
                }),
            });
            if gds == 335544794 {
                assert!(matches!(error, crate::Error::QueryInterrupted));
            } else {
                assert!(error.to_string().contains(hint));
            }
            assert!(!error.to_string().contains("private"));
        }
    }

    #[test]
    fn firebird_connect_diagnostics_exclude_driver_messages() {
        use rsfbclient::{FbError, SqlDiagnostics};
        use std::io::{Error, ErrorKind};

        const PRIVATE: &str = "private-user@private-host/private.fdb";
        for (codes, hint) in [
            (vec![335544472], "认证失败"),
            (vec![335544344, 335544734], "文件权限"),
            (vec![335544352], "账号权限"),
            (vec![335545064], "WireCrypt"),
            (vec![335544721], "网络连接失败"),
            (vec![335544375], "数据库不可用"),
            (vec![999999999], "GDS 999999999"),
            (vec![], "SQLCODE -902"),
        ] {
            let message = firebird_connect_error(FbError::Sql {
                msg: PRIVATE.into(),
                code: -902,
                diagnostics: Box::new(SqlDiagnostics {
                    gds_codes: codes,
                    ..Default::default()
                }),
            })
            .to_string();
            assert!(message.contains(hint), "{message}");
            assert!(!message.contains("private"));
        }
        for (kind, hint) in [
            (ErrorKind::TimedOut, "超时"),
            (ErrorKind::ConnectionRefused, "连接被拒绝"),
            (ErrorKind::UnexpectedEof, "连接中断"),
            (ErrorKind::Other, "通信失败"),
        ] {
            let message = firebird_connect_error(Error::new(kind, PRIVATE).into()).to_string();
            assert!(message.contains(hint), "{message}");
            assert!(!message.contains("private"));
        }
        assert!(
            !firebird_connect_error(PRIVATE.into())
                .to_string()
                .contains("private")
        );
    }

    #[test]
    fn iris_native_table_ddl_and_query_dispatch() {
        assert!(!iris_reads_rows("CREATE TABLE SQLUser.items (id INT, derived INT COMPUTECODE { set {*} = {id} * 2 } CALCULATED);").unwrap());
        assert!(iris_reads_rows("WITH items AS (SELECT 1 AS id) SELECT * FROM items").unwrap());
        assert!(!iris_reads_rows("INSERT INTO items VALUES (1)").unwrap());
        assert!(iris_reads_rows("CREATE TABLE items (id INT COMPUTECODE { set {*} = 1 } CALCULATED); DROP TABLE other").is_err());
        assert!(iris_reads_rows("SELECT FROM").is_err());
    }
}
