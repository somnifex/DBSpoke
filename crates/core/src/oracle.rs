use std::{
    path::PathBuf,
    process::Stdio,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};
use zeroize::Zeroizing;

use crate::{
    Cell, Driver, Error, NetworkCredentials, NetworkTarget, ObjectColumn, ObjectIndex, QueryOutput,
    Result, ResultSet, RowBatch, SchemaObject, SqlCatalog, SqlCatalogField, TlsMode,
    network::{readonly_sql, wait_to_stop},
    sqlite,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const CANCEL_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Serialize)]
struct Connect<'a> {
    host: &'a str,
    port: u16,
    service: &'a str,
    user: &'a str,
    password: &'a str,
    tls: bool,
    ca_file: Option<&'a std::path::Path>,
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request<'a> {
    Execute {
        sql: &'a str,
        params: &'a [Cell],
        limit: usize,
        bytes: usize,
    },
    Cancel,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Response {
    Ready,
    Columns {
        names: Vec<String>,
    },
    Rows {
        values: Vec<Vec<Cell>>,
    },
    Done {
        affected: Option<u64>,
        truncated: bool,
        transaction: bool,
    },
    Error {
        code: String,
        transaction: bool,
        lost: bool,
    },
}

pub(crate) struct Connection {
    _process: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    pub(crate) transaction: bool,
}

impl Connection {
    pub(crate) async fn open(
        target: &NetworkTarget,
        credentials: &NetworkCredentials,
    ) -> Result<Self> {
        target.validate()?;
        let executable = worker_path()?;
        let mut command = Command::new(executable);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove("DBSPOKE_AGENT_TOKEN")
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut process = command
            .spawn()
            .map_err(|_| Error::Invalid("无法启动 Oracle Thin 驱动".into()))?;
        let input = process.stdin.take().ok_or(Error::ConnectionLost)?;
        let output = process.stdout.take().ok_or(Error::ConnectionLost)?;
        let mut db = Self {
            _process: process,
            input,
            output: BufReader::new(output),
            transaction: false,
        };
        let request = Connect {
            host: &target.host,
            port: target.port,
            service: &target.database,
            user: &target.user,
            password: &credentials.database,
            tls: target.tls == TlsMode::Verified,
            ca_file: target.ca_file.as_deref(),
        };
        tokio::time::timeout(CONNECT_TIMEOUT, async {
            send(&mut db.input, &request).await?;
            match receive(&mut db.output).await? {
                Response::Ready => Ok(()),
                Response::Error { code, .. } => Err(oracle_error(&code)),
                _ => Err(Error::ConnectionLost),
            }
        })
        .await
        .map_err(|_| Error::Invalid("Oracle 连接超时".into()))??;
        Ok(db)
    }

    pub(crate) async fn query(
        &mut self,
        sql: &str,
        params: &[Cell],
        limit: usize,
        bytes: usize,
    ) -> Result<ResultSet> {
        let mut result = empty_result();
        self.run(
            sql,
            params,
            (limit, bytes),
            &mut result,
            &mut |_, _, _| {},
            Arc::default(),
        )
        .await?;
        Ok(result)
    }

    pub(crate) async fn run(
        &mut self,
        sql: &str,
        params: &[Cell],
        (limit, bytes): (usize, usize),
        result: &mut ResultSet,
        batch: &mut RowBatch<'_>,
        stop: Arc<AtomicBool>,
    ) -> Result<bool> {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            return Ok(true);
        }
        send(
            &mut self.input,
            &Request::Execute {
                sql,
                params,
                limit,
                bytes,
            },
        )
        .await?;
        let read = collect(&mut self.output, &mut self.transaction, result, batch);
        tokio::pin!(read);
        tokio::select! {
            biased;
            result = &mut read => return result.map(|()| false),
            () = wait_to_stop(stop) => {}
        }
        match tokio::time::timeout(CANCEL_TIMEOUT, async {
            send(&mut self.input, &Request::Cancel).await?;
            read.await
        })
        .await
        {
            Ok(Ok(())) => Ok(false),
            Ok(Err(Error::QueryInterrupted)) => Ok(true),
            Ok(Err(error)) => Err(error),
            Err(_) => Err(Error::CancelUnconfirmed),
        }
    }
}

fn worker_path() -> Result<PathBuf> {
    let file = if cfg!(windows) {
        "dbspoke-oracle.exe"
    } else {
        "dbspoke-oracle"
    };
    let current = std::env::current_exe()?;
    let directory = current.parent().ok_or(Error::ConnectionLost)?;
    let installed = [
        directory.join("oracle"),
        directory.join("../Resources/oracle"),
        directory.join("../lib/DBSpoke/oracle"),
    ];
    if let Some(path) = installed
        .iter()
        .map(|root| root.join(file))
        .find(|path| path.is_file())
    {
        return Ok(path);
    }
    if cfg!(debug_assertions)
        && let Some(path) = std::env::var_os("DBSPOKE_ORACLE_WORKER").map(PathBuf::from)
        && path.is_absolute()
        && path.is_file()
    {
        return Ok(path);
    }
    Err(Error::Invalid(
        "缺少 DBSpoke 的 Oracle Thin 驱动组件".into(),
    ))
}

async fn send(input: &mut ChildStdin, value: &impl Serialize) -> Result<()> {
    let mut payload = Zeroizing::new(serde_json::to_vec(value)?);
    payload.push(b'\n');
    input
        .write_all(&payload)
        .await
        .map_err(|_| Error::ConnectionLost)
}

async fn receive(output: &mut BufReader<ChildStdout>) -> Result<Response> {
    let mut line = Vec::new();
    if output
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| Error::ConnectionLost)?
        == 0
    {
        return Err(Error::ConnectionLost);
    }
    serde_json::from_slice(&line).map_err(|_| Error::ConnectionLost)
}

async fn collect(
    output: &mut BufReader<ChildStdout>,
    active: &mut bool,
    result: &mut ResultSet,
    batch: &mut RowBatch<'_>,
) -> Result<()> {
    loop {
        match receive(output).await? {
            Response::Ready => return Err(Error::ConnectionLost),
            Response::Columns { names } => result.columns = names,
            Response::Rows { values } => {
                let start = result.rows.len();
                result.rows.extend(values);
                batch(0, result, start..result.rows.len());
            }
            Response::Done {
                affected,
                truncated,
                transaction,
            } => {
                *active = transaction;
                result.affected = affected;
                result.truncated = truncated;
                return Ok(());
            }
            Response::Error {
                code,
                transaction,
                lost,
            } => {
                *active = transaction;
                return Err(if lost {
                    Error::ConnectionLost
                } else {
                    oracle_error(&code)
                });
            }
        }
    }
}

fn oracle_error(code: &str) -> Error {
    match code {
        "ORA-01013" => Error::QueryInterrupted,
        "ORA-01466" => Error::OracleSnapshotChanged,
        "VALUE" => Error::Invalid("Oracle 值无法转换，请检查类型和输入".into()),
        "CONNECT" => Error::Invalid("Oracle 连接参数或 TLS 信任配置无效".into()),
        _ => Error::Invalid(format!("Oracle 返回 {code}")),
    }
}

pub(crate) fn empty_result() -> ResultSet {
    ResultSet {
        columns: Vec::new(),
        rows: Vec::new(),
        affected: None,
        truncated: false,
    }
}

pub(crate) async fn run_script(
    db: &mut Connection,
    sql: &str,
    read_only: bool,
    output: &mut QueryOutput,
    batch: &mut RowBatch<'_>,
    stop: Arc<AtomicBool>,
) -> Result<bool> {
    let statements = crate::native_script::statements(Driver::Oracle, sql)?;
    if read_only {
        for statement in &statements {
            readonly_sql(Driver::Oracle, statement)?;
        }
    }
    let mut bytes = sqlite::RESULT_BYTES;
    output.completed_statements = Some(0);
    for (position, statement) in statements.into_iter().enumerate() {
        output.stopped_at_statement = Some(position + 1);
        let index = output.results.len();
        let display = index < sqlite::RESULT_SETS;
        let mut result = empty_result();
        let execution = db
            .run(
                statement,
                &[],
                if display {
                    (sqlite::ROW_LIMIT, bytes)
                } else {
                    (0, 0)
                },
                &mut result,
                &mut |_, result, range| {
                    if display {
                        batch(index, result, range);
                    }
                },
                Arc::clone(&stop),
            )
            .await;
        bytes = bytes.saturating_sub(
            result
                .rows
                .iter()
                .flatten()
                .map(|cell| cell.display().len() + 16)
                .sum(),
        );
        if !result.columns.is_empty() || result.affected.is_some() {
            if display {
                output.results.push(result);
            } else {
                output.results_truncated = true;
            }
        }
        if execution? {
            return Ok(true);
        }
        output.completed_statements = Some(position + 1);
        output.stopped_at_statement = None;
    }
    Ok(false)
}

/// 根据编辑器的 UTF-16 光标位置选择完整 Oracle 语句或 PL/SQL 块。
pub fn oracle_current_statement(sql: &str, cursor: usize) -> Result<String> {
    crate::native_script::native_current_statement(Driver::Oracle, sql, cursor)
}

pub(crate) async fn schemas(db: &mut Connection) -> Result<Vec<String>> {
    Ok(metadata(
        db,
        "SELECT OWNER FROM ALL_TABLES UNION SELECT OWNER FROM ALL_VIEWS ORDER BY 1",
        &[],
    )
    .await?
    .into_iter()
    .map(|[owner]| owner)
    .collect())
}

pub(crate) async fn objects(db: &mut Connection, owner: Option<&str>) -> Result<Vec<SchemaObject>> {
    let owner = owner.map_or(Cell::Null, |value| Cell::Text(value.into()));
    let sql = "SELECT OWNER, TABLE_NAME, 'table' FROM ALL_TABLES WHERE (:1 IS NULL OR OWNER = :2)
               UNION ALL SELECT OWNER, VIEW_NAME, 'view' FROM ALL_VIEWS WHERE (:3 IS NULL OR OWNER = :4)
               ORDER BY 1, 2";
    Ok(metadata(
        db,
        sql,
        &[owner.clone(), owner.clone(), owner.clone(), owner],
    )
    .await?
    .into_iter()
    .map(|[owner, name, kind]| SchemaObject {
        schema: Some(owner),
        name,
        kind,
    })
    .collect())
}

pub(crate) async fn columns(
    db: &mut Connection,
    owner: &str,
    table: &str,
) -> Result<Vec<ObjectColumn>> {
    let sql = "SELECT COLUMN_NAME, DATA_TYPE FROM ALL_TAB_COLUMNS WHERE OWNER = :1 AND TABLE_NAME = :2 ORDER BY COLUMN_ID";
    Ok(metadata(db, sql, &object_params(owner, table))
        .await?
        .into_iter()
        .map(|[name, declared_type]| ObjectColumn {
            name,
            declared_type,
        })
        .collect())
}

pub(crate) async fn indexes(
    db: &mut Connection,
    owner: &str,
    table: &str,
) -> Result<Vec<ObjectIndex>> {
    let sql = "SELECT i.INDEX_NAME, i.UNIQUENESS, CASE WHEN EXISTS (
                 SELECT 1 FROM ALL_CONSTRAINTS c WHERE c.OWNER = i.TABLE_OWNER AND c.TABLE_NAME = i.TABLE_NAME
                   AND c.CONSTRAINT_TYPE = 'P' AND c.INDEX_OWNER = i.OWNER AND c.INDEX_NAME = i.INDEX_NAME
               ) THEN '1' ELSE '0' END FROM ALL_INDEXES i
               WHERE i.TABLE_OWNER = :1 AND i.TABLE_NAME = :2 ORDER BY i.INDEX_NAME";
    Ok(metadata(db, sql, &object_params(owner, table))
        .await?
        .into_iter()
        .map(|[name, unique, primary_key]| ObjectIndex {
            name,
            unique: unique == "UNIQUE",
            primary_key: primary_key == "1",
        })
        .collect())
}

pub(crate) async fn catalog(db: &mut Connection) -> Result<SqlCatalog> {
    let default_schema = metadata(
        db,
        "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM DUAL",
        &[],
    )
    .await?
    .into_iter()
    .next()
    .map(|[schema]| schema);
    let sql = "SELECT OWNER, TABLE_NAME, COLUMN_NAME FROM ALL_TAB_COLUMNS
               WHERE OWNER = SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') ORDER BY TABLE_NAME, COLUMN_ID";
    let fields = metadata(db, sql, &[])
        .await?
        .into_iter()
        .map(|[schema, table, name]| SqlCatalogField {
            schema,
            table,
            name,
        })
        .collect();
    Ok(SqlCatalog {
        default_schema,
        fields,
    })
}

pub(crate) fn object_params(owner: &str, table: &str) -> [Cell; 2] {
    [Cell::Text(owner.into()), Cell::Text(table.into())]
}

pub(crate) async fn metadata<const N: usize>(
    db: &mut Connection,
    sql: &str,
    params: &[Cell],
) -> Result<Vec<[String; N]>> {
    let result = db.query(sql, params, 100_000, sqlite::RESULT_BYTES).await?;
    if result.truncated {
        return Err(Error::Invalid(
            "Oracle 目录超过响应上限，请缩小浏览范围".into(),
        ));
    }
    result
        .rows
        .into_iter()
        .map(|row| {
            let row = <[Cell; N]>::try_from(row).map_err(|_| Error::ConnectionLost)?;
            Ok(row.map(|cell| cell.display().to_owned()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::oracle_current_statement;

    #[test]
    fn selects_complete_plsql_with_utf16_cursor() {
        let block = "BEGIN\n  NULL;\n  NULL;\nEND;";
        let script = format!("SELECT q'[中文😀;]' FROM DUAL;\n{block}\n/\nSELECT 2 FROM DUAL;");
        let offset = |needle: &str| {
            script[..script.find(needle).unwrap()]
                .encode_utf16()
                .count()
        };
        assert_eq!(
            oracle_current_statement(&script, offset("NULL")).unwrap(),
            block
        );
        assert_eq!(
            oracle_current_statement(&script, offset("SELECT 2")).unwrap(),
            "SELECT 2 FROM DUAL"
        );
        assert_eq!(
            oracle_current_statement(&script, 0).unwrap(),
            "SELECT q'[中文😀;]' FROM DUAL"
        );
    }
}
