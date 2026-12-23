use std::{
    collections::HashMap,
    process::Stdio,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};
use zeroize::Zeroizing;

use crate::{
    Cell, Error, NetworkCredentials, NetworkTarget, Result, ResultSet, RowBatch, TlsMode, sqlite,
    ssh::Forward,
};

#[derive(Deserialize)]
pub(crate) struct Reply {
    pub results: Option<Vec<ResultSet>>,
    batch: Option<usize>,
    pub truncated: bool,
    pub transaction: i64,
    pub completed: Option<usize>,
    code: String,
    lost: bool,
}

impl Reply {
    pub(crate) fn status(&self) -> Result<()> {
        if self.lost {
            return Err(Error::ConnectionLost);
        }
        if let Some(code) = self
            .code
            .strip_prefix("IRIS_SQL:")
            .and_then(|code| code.parse::<i16>().ok())
        {
            let reason = match code.unsigned_abs() {
                29 => "找不到指定字段",
                30 => "找不到指定表或视图",
                99 => "当前账号权限不足，请核对操作权限",
                119 | 120 => "主键或唯一键重复",
                121..=124 => "操作违反外键约束",
                201 => "表或视图名称已存在",
                _ => return Err(Error::Invalid(format!("InterSystems 返回 SQLCODE {code}"))),
            };
            return Err(Error::Invalid(format!(
                "InterSystems {reason}（SQLCODE {code}）"
            )));
        }
        match self.code.as_str() {
            "" => Ok(()),
            "57014" => Err(Error::QueryInterrupted),
            "28P01" | "28000" => Err(Error::Invalid(
                "数据库登录被拒绝，请检查账号和认证配置".into(),
            )),
            "3D000" => Err(Error::Invalid("目标数据库不存在".into())),
            "TLS_HOSTNAME" => Err(Error::Invalid(
                "TLS 证书与数据库主机名不匹配，请核对连接地址".into(),
            )),
            "TLS_AUTHORITY" => Err(Error::Invalid(
                "TLS 证书颁发机构不受信任，请核对 CA 证书和服务端证书链".into(),
            )),
            "TLS_VALIDITY" => Err(Error::Invalid(
                "TLS 证书已过期或尚未生效，请核对证书有效期和系统时间".into(),
            )),
            "TLS_INVALID" => Err(Error::Invalid("TLS 证书无效，请核对服务端证书链".into())),
            "CONNECT_TIMEOUT" => Err(Error::Invalid("数据库连接超时".into())),
            "CONNECT" => Err(Error::Invalid(
                "连接失败，请检查服务器地址、认证和 TLS".into(),
            )),
            "HIVE_ERROR" => Err(Error::Invalid("HiveServer2 执行失败".into())),
            "HIVE_FORMAT" => Err(Error::Invalid("HiveServer2 返回了不支持的结果格式".into())),
            "GBSQL" => Err(Error::Invalid("GBase 8s 拒绝执行 SQL".into())),
            "SQLSIZE" => Err(Error::Invalid("GBase 8s 单条语句超过 65,535 字节".into())),
            "FORMAT" => Err(Error::Invalid("GBase 8s 返回了尚未支持的数据类型".into())),
            "PARAM" => Err(Error::Invalid("GBase 8s 参数类型、长度或数量无效".into())),
            code if code.len() == 5 && code.bytes().all(|byte| byte.is_ascii_alphanumeric()) => {
                Err(Error::Invalid(format!("数据库返回 SQLSTATE {code}")))
            }
            _ => Err(Error::ConnectionLost),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ConnectionInput<'a> {
    driver: crate::Driver,
    host: &'a str,
    port: u16,
    database: &'a str,
    user: &'a str,
    password: &'a str,
    tls: bool,
    tls_server_name: &'a str,
    ca_file: Option<&'a std::path::Path>,
    server_name: Option<&'a str>,
    hive_transport: Option<crate::HiveTransport>,
    hive_http_path: Option<&'a str>,
}

#[derive(Serialize)]
struct Execute<'a> {
    sql: &'a str,
    params: &'a [Cell],
    limit: usize,
    bytes: usize,
    read_rows: bool,
    batch_rows: usize,
}

pub(crate) struct Connection {
    _child: Child,
    forward: Option<Forward>,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    pub transaction: i64,
}

impl Connection {
    pub(crate) async fn open(
        target: &NetworkTarget,
        credentials: &NetworkCredentials,
        read_only: bool,
    ) -> Result<Self> {
        let forward = target.forward(credentials).await?;
        let (host, port) = match &forward {
            Some(forward) => ("127.0.0.1", forward.port),
            None => (target.host.as_str(), target.port),
        };
        let mut connection = if target.driver == crate::Driver::Gbase8s {
            Self::spawn_worker("gbase8s", "dbspoke-gbase8s")?
        } else {
            Self::spawn()?
        };
        tokio::time::timeout(Duration::from_secs(12), async {
            connection
                .send(&ConnectionInput {
                    driver: target.driver,
                    host,
                    port,
                    database: &target.database,
                    user: &target.user,
                    password: &credentials.database,
                    tls: target.tls == TlsMode::Verified,
                    tls_server_name: &target.host,
                    ca_file: target.ca_file.as_deref(),
                    server_name: target.server_name.as_deref(),
                    hive_transport: target.hive_transport,
                    hive_http_path: target.hive_http_path.as_deref(),
                })
                .await?;
            connection.receive::<Reply>().await?.status()?;
            if read_only && target.driver.uses_gauss() {
                connection
                    .execute("BEGIN READ ONLY; SET LOCAL bytea_output = 'hex'", &[], 0)
                    .await?
                    .status()?;
            }
            Ok::<_, Error>(())
        })
        .await
        .map_err(|_| Error::Invalid("数据库连接超时".into()))??;
        connection.forward = forward;
        Ok(connection)
    }

    pub(crate) fn spawn() -> Result<Self> {
        Self::spawn_worker("gaussdb", "dbspoke-gaussdb")
    }

    fn spawn_worker(resource: &str, name: &str) -> Result<Self> {
        let file = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_owned()
        };
        let exe = std::env::current_exe()?;
        let directory = exe.parent().ok_or(Error::ConnectionLost)?;
        let path = ["", "../Resources", "../lib/DBSpoke"]
            .iter()
            .flat_map(|root| [directory.join(root), directory.join("..").join(root)])
            .map(|root| root.join(resource).join(&file))
            .find(|path| path.is_file())
            .ok_or_else(|| Error::Invalid("缺少 SQL 驱动组件".into()))?;
        let mut command = Command::new(path);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .env_remove("DBSPOKE_AGENT_TOKEN")
            .kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = command
            .spawn()
            .map_err(|_| Error::Invalid("无法启动 SQL 驱动组件".into()))?;
        Ok(Self {
            input: child.stdin.take().ok_or(Error::ConnectionLost)?,
            output: BufReader::new(child.stdout.take().ok_or(Error::ConnectionLost)?),
            _child: child,
            forward: None,
            transaction: 0,
        })
    }

    pub(crate) async fn execute(
        &mut self,
        sql: &str,
        params: &[Cell],
        limit: usize,
    ) -> Result<Reply> {
        self.statement(sql, params, limit, false).await
    }

    pub(crate) async fn statement(
        &mut self,
        sql: &str,
        params: &[Cell],
        limit: usize,
        read_rows: bool,
    ) -> Result<Reply> {
        self.send(&Execute {
            sql,
            params,
            limit,
            bytes: sqlite::RESULT_BYTES,
            read_rows,
            batch_rows: 0,
        })
        .await?;
        let reply: Reply = self.receive().await?;
        self.transaction = reply.transaction;
        Ok(reply)
    }

    pub(crate) async fn run_query(
        &mut self,
        sql: &str,
        read_rows: bool,
        interrupt: bool,
        bytes: usize,
        stop: Arc<AtomicBool>,
        batch: &mut RowBatch<'_>,
    ) -> Result<Reply> {
        self.send(&Execute {
            sql,
            params: &[],
            limit: sqlite::ROW_LIMIT,
            bytes,
            read_rows,
            batch_rows: sqlite::BATCH_ROWS,
        })
        .await?;
        let reply: Reply = {
            let pending = receive_query(&mut self.output, batch);
            tokio::pin!(pending);
            tokio::select! {
                biased;
                result = &mut pending => result?,
                () = crate::network::wait_to_stop(stop) => {
                    if !interrupt {
                        return Err(Error::CancelUnconfirmed);
                    }
                    if let Some(forward) = &self.forward {
                        forward.expect_cancel();
                    }
                    let reply: Reply = tokio::time::timeout(Duration::from_secs(5), async {
                        self.input.write_all(b"{\"cancel\":true}\n").await
                            .map_err(|_| Error::CancelUnconfirmed)?;
                        pending.await
                    })
                    .await
                    .map_err(|_| Error::CancelUnconfirmed)?
                    .map_err(|_| Error::CancelUnconfirmed)?;
                    if reply.lost {
                        return Err(Error::CancelUnconfirmed);
                    }
                    reply
                }
            }
        };
        self.transaction = reply.transaction;
        Ok(reply)
    }

    pub(crate) async fn send(&mut self, value: &impl Serialize) -> Result<()> {
        let mut payload = Zeroizing::new(serde_json::to_vec(value)?);
        payload.push(b'\n');
        self.input
            .write_all(&payload)
            .await
            .map_err(|_| Error::ConnectionLost)
    }

    pub(crate) async fn receive<T: serde::de::DeserializeOwned>(&mut self) -> Result<T> {
        receive_line(&mut self.output).await
    }
}

async fn receive_query(
    output: &mut BufReader<ChildStdout>,
    batch: &mut RowBatch<'_>,
) -> Result<Reply> {
    let mut previews = HashMap::new();
    loop {
        let mut reply: Reply = receive_line(output).await?;
        if let Some(index) = reply.batch {
            let [part]: [ResultSet; 1] = reply
                .results
                .unwrap_or_default()
                .try_into()
                .map_err(|_| Error::ConnectionLost)?;
            if index >= sqlite::RESULT_SETS
                || part.rows.is_empty()
                || part.rows.len() > sqlite::BATCH_ROWS
            {
                return Err(Error::ConnectionLost);
            }
            let set = previews
                .entry(index)
                .or_insert_with(crate::native_sql::empty_set);
            let start = set.rows.len();
            if start + part.rows.len() > sqlite::ROW_LIMIT
                || (start > 0 && set.columns != part.columns)
            {
                return Err(Error::ConnectionLost);
            }
            set.columns = part.columns;
            set.rows.extend(part.rows);
            set.preview_from(index, start, batch);
            continue;
        }
        // 只有终态确认的结果集可保留。取消或出错时丢弃未完成语句的预览。
        for (index, set) in reply.results.iter_mut().flatten().enumerate() {
            let mut start = 0;
            if let Some(mut preview) = previews.remove(&index) {
                start = preview.rows.len();
                if preview.columns != set.columns || start + set.rows.len() > sqlite::ROW_LIMIT {
                    return Err(Error::ConnectionLost);
                }
                preview.rows.append(&mut set.rows);
                set.rows = preview.rows;
            }
            set.preview_from(index, start, batch);
        }
        return Ok(reply);
    }
}

async fn receive_line<T: serde::de::DeserializeOwned>(
    output: &mut BufReader<ChildStdout>,
) -> Result<T> {
    const MAX_RESPONSE: u64 = 64 * 1024 * 1024;
    let mut line = Vec::new();
    output
        .take(MAX_RESPONSE)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| Error::ConnectionLost)?;
    if line.last() != Some(&b'\n') {
        return Err(Error::ConnectionLost);
    }
    serde_json::from_slice(&line).map_err(|_| Error::ConnectionLost)
}
