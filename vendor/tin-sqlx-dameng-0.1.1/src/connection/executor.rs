//! `Executor` 实现：无参走 OPE(91)，有参走 EXEC(5)+BIND_EXEC2(90)。
//!
//! 观测：span `dameng.query` 记录 SQL 与 param_count，**不**记录绑定值。

use std::sync::Arc;

use bytes::Buf;

use dameng_protocol::frame::Frame;
use dameng_protocol::message::response::{Column, ExecResponse};
use dameng_protocol::message::{
    ACK, BindExec2Message, BindParam, EXEC, EXEC_RESPONSE, ExecMessage, FetchMessage,
    OPTIMIZED_PREPARE_EXEC, READY,
};
use either::Either;
use futures_core::future::BoxFuture;
use futures_core::stream::BoxStream;
use futures_util::{FutureExt, StreamExt, TryStreamExt, stream};
use sqlx_core::HashMap;
use sqlx_core::ext::ustr::UStr;
use sqlx_core::sql_str::SqlStr;
use tracing::{Instrument, debug, info_span};

use crate::arguments::Arguments;
use crate::error::{Error, Result, map_err};
use crate::executor::{Execute, Executor};
use crate::statement::{DmStatement, DmStatementMetadata};
use crate::{Dameng, DmArguments, DmColumn, DmConnection, DmQueryResult, DmRow, DmTypeInfo};

use super::result;

impl DmConnection {
    /// 执行一条 SQL，返回影响行数与结果行。
    async fn run_query(
        &mut self,
        sql: &str,
        arguments: Option<DmArguments>,
    ) -> Result<(DmQueryResult, Vec<DmRow>)> {
        let param_count = arguments.as_ref().map(|a| a.len()).unwrap_or(0);
        let span = info_span!(
            "dameng.query",
            db.system = "dameng",
            db.statement = sql,
            param_count,
        );

        async move {
            self.ensure_clean().await?;

            let (sql, params) = match arguments {
                Some(arguments) => arguments
                    .into_bound_sql(sql, self.server_encoding)
                    .map_err(Error::Encode)?,
                None => (sql.to_string(), Vec::new()),
            };
            let op = if params.is_empty() { "simple" } else { "bind" };
            debug!(target: "sqlx_dameng::query", operation = op, "dispatch");

            let (affected, columns, rows) = if params.is_empty() {
                self.exec_simple(&sql).await?
            } else {
                self.exec_with_params(&sql, params).await?
            };

            let column_names = build_column_names(&columns);
            // 成功查询结果可回填 statement cache，供后续 prepare/describe 使用。
            if !columns.is_empty() && self.cache_statement.is_enabled() {
                let meta = Arc::new(DmStatementMetadata {
                    columns: columns.clone(),
                    column_names: column_names.clone(),
                    parameters: param_count,
                });
                let _ = self.cache_statement.insert(&sql, meta);
            }

            let columns = Arc::new(columns);
            let dm_rows: Vec<_> = rows
                .into_iter()
                .map(|values| DmRow {
                    columns: columns.clone(),
                    column_names: column_names.clone(),
                    values,
                })
                .collect();

            debug!(
                target: "sqlx_dameng::query",
                rows_affected = affected,
                row_count = dm_rows.len(),
                "query done"
            );

            Ok((
                DmQueryResult {
                    rows_affected: affected,
                    columns,
                },
                dm_rows,
            ))
        }
        .instrument(span)
        .await
    }

    /// 解析 / 缓存语句元数据（列 + 占位符个数）。
    ///
    /// 策略（查询类 SQL）：
    /// 1. `SELECT * FROM (sql) t WHERE 1 = 0`
    /// 2. `… WHERE ROWNUM < 1`（Oracle 兼容）
    /// 3. 仍失败 → **降级**：只保留参数个数，列为空（不让 `prepare` 整体失败）
    async fn describe_statement(&mut self, sql: &str) -> Result<Arc<DmStatementMetadata>> {
        if let Some(meta) = self.cache_statement.get_mut(sql) {
            return Ok(meta.clone());
        }

        let parameters = count_placeholders(sql);
        let columns = if looks_like_query(sql) {
            match self.describe_columns(sql).await {
                Ok(cols) => cols,
                Err(e) => {
                    tracing::warn!(
                        target: "sqlx_dameng::query",
                        error = %e,
                        sql,
                        "describe failed; falling back to parameter-only metadata"
                    );
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };

        let column_names = build_column_names(&columns);
        let meta = Arc::new(DmStatementMetadata {
            columns,
            column_names,
            parameters,
        });
        if self.cache_statement.is_enabled() {
            let _ = self.cache_statement.insert(sql, meta.clone());
        }
        Ok(meta)
    }

    async fn describe_columns(&mut self, sql: &str) -> Result<Vec<DmColumn>> {
        let rewritten = rewrite_placeholders_as_null(sql);
        let candidates = [
            format!("SELECT * FROM ({rewritten}) _sqlx_describe WHERE 1 = 0"),
            format!("SELECT * FROM ({rewritten}) _sqlx_describe WHERE ROWNUM < 1"),
        ];
        let mut last_err = None;
        for describe_sql in candidates {
            debug!(
                target: "sqlx_dameng::query",
                describe_sql = %describe_sql,
                "describe attempt"
            );
            match self.exec_simple(&describe_sql).await {
                Ok((_affected, columns, _rows)) => return Ok(columns),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap_or_else(|| Error::Protocol("describe produced no candidates".into())))
    }

    async fn exec_simple(&mut self, sql: &str) -> Result<(u64, Vec<DmColumn>, Vec<RowValues>)> {
        self.stream
            .write_all(&Frame::new(READY, 0, 0).encode())
            .await
            .map_err(map_err)?;
        let _ = self.stream.recv_message().await.map_err(map_err)?;

        let exec = ExecMessage::new(sql, 0);
        self.stream
            .send_message(OPTIMIZED_PREPARE_EXEC, 0, &exec.encode_payload())
            .await
            .map_err(map_err)?;

        let resp = self.read_exec_response(looks_like_query(sql), &[]).await?;
        if self.auto_commit && self.transaction_depth == 0 && resp.num_rows() == 0 {
            // DML path — protocol commit handled inside execute() of reference driver.
            // Keep auto-commit semantics via COMMIT message when no rows returned.
            let _ = self.protocol_commit().await;
        }
        Ok(response_to_parts(resp))
    }

    async fn exec_with_params(
        &mut self,
        sql: &str,
        params: Vec<BindParam>,
    ) -> Result<(u64, Vec<DmColumn>, Vec<RowValues>)> {
        let stmt_id = self.handle;

        self.stream
            .write_all(&Frame::new(READY, 0, 0).encode())
            .await
            .map_err(map_err)?;
        let _ = self.stream.recv_message().await.map_err(map_err)?;

        let exec = ExecMessage::new(sql, params.len() as u16);
        self.stream
            .send_message(EXEC, stmt_id, &exec.encode_payload())
            .await
            .map_err(map_err)?;
        let (exec_frame, header, exec_payload) =
            self.stream.recv_with_header().await.map_err(map_err)?;
        if exec_frame.response_code < 0 {
            return Err(Error::Database(Box::new(DmDatabaseError {
                code: exec_frame.response_code,
                message: String::from_utf8_lossy(&exec_payload).into_owned(),
            })));
        }

        // PREPARE lists the input descriptors before the result columns.
        let parameter_count = (&header[22..24]).get_u16_le();
        let mut descriptors = exec_payload.as_slice();
        let _ = result::columns(&mut descriptors, parameter_count, self.server_encoding)?;
        let prepared_columns = result::columns(
            &mut descriptors,
            exec_frame.result_column_count,
            self.server_encoding,
        )?;
        debug!(
            target: "sqlx_dameng::protocol",
            prepared_column_count = prepared_columns.len(),
            prepared_columns = ?prepared_columns
                .iter()
                .map(|column| (&column.name, column.type_code, &column.type_name))
                .collect::<Vec<_>>(),
            "prepared statement metadata"
        );

        // 粗判是否为结果集查询；M2 再改为协议/prepare 元数据驱动。
        let is_query = looks_like_query(sql);
        let bind = BindExec2Message::new(
            self.auto_commit && self.transaction_depth == 0,
            is_query,
            params,
        );
        self.stream
            .write_all(&bind.encode_frame(stmt_id))
            .await
            .map_err(map_err)?;

        let resp = self.read_exec_response(is_query, &prepared_columns).await?;
        Ok(response_to_parts(resp))
    }

    async fn read_exec_response(
        &mut self,
        expect_rows: bool,
        known_columns: &[Column],
    ) -> Result<ExecResponse> {
        let (frame, header, payload) = self.stream.recv_with_header().await.map_err(map_err)?;
        tracing::debug!(
            target: "sqlx_dameng::protocol",
            msg_type = frame.msg_type,
            response_code = frame.response_code,
            payload_len = payload.len(),
            "received execution response"
        );
        if frame.response_code < 0 {
            let message = extract_error_message(&payload, frame.response_code);
            return Err(Error::Database(Box::new(DmDatabaseError {
                code: frame.response_code,
                message,
            })));
        }

        if matches!(frame.result_sql_type, 160 | 162) {
            // EXECUTE swaps the PREPARE count fields: offset 22 is the column
            // count, and offset 24 starts the total row count.
            let column_count = (&header[22..24]).get_u16_le();
            let prefetched = u32::from((&header[35..37]).get_u16_le());
            if column_count > 0 || !known_columns.is_empty() {
                let print_len = (&header[39..43]).get_u32_le() as usize;
                let mut data = payload.as_slice();
                result::take(&mut data, print_len)?;
                let columns = if column_count > 0 {
                    result::columns(&mut data, column_count, self.server_encoding)?
                } else {
                    known_columns.to_vec()
                };
                let count = (prefetched as usize).min(self.result_row_limit) as u32;
                let mut rows = result::rows(data, count, &columns, self.server_encoding)?;
                let mut total = frame.update_count;
                while (rows.len() as u64) < total && rows.len() < self.result_row_limit {
                    let mut fetch = FetchMessage::new(rows.len() as i64, 0, 65_536);
                    fetch.end_row = self
                        .result_row_limit
                        .saturating_sub(1)
                        .min(i64::MAX as usize) as i64;
                    self.stream
                        .write_all(&fetch.encode_frame(frame.handle))
                        .await
                        .map_err(map_err)?;
                    let (reply, fetch_header, data) =
                        self.stream.recv_with_header().await.map_err(map_err)?;
                    if reply.response_code < 0 {
                        return Err(Error::Protocol(format!(
                            "DM fetch failed: {}",
                            reply.response_code
                        )));
                    }
                    total = (&fetch_header[20..28]).get_u64_le();
                    let count = (&fetch_header[28..32]).get_u32_le() as usize;
                    if count == 0 {
                        if (rows.len() as u64) < total {
                            return Err(Error::Protocol(
                                "empty DM fetch before end of result".into(),
                            ));
                        }
                        break;
                    }
                    let count = count.min(self.result_row_limit - rows.len()) as u32;
                    rows.extend(result::rows(&data, count, &columns, self.server_encoding)?);
                }
                return Ok(ExecResponse {
                    col_count: columns.len() as u16,
                    row_count: rows.len() as u32,
                    columns,
                    rows,
                });
            }
        }

        let inline_row_payload = expect_rows
            && !known_columns.is_empty()
            && looks_like_inline_row_payload(&payload, known_columns.len());

        let mut response = if payload.is_empty() {
            let affected = if frame.update_count > 0 {
                frame.update_count.min(u32::MAX as u64) as u32
            } else {
                frame.affected_rows.max(0) as u32
            };
            ExecResponse {
                col_count: 0,
                row_count: affected,
                columns: vec![],
                rows: vec![],
            }
        } else if inline_row_payload {
            let rows = ExecResponse::parse_inline_rows(
                &payload,
                known_columns,
                self.server_encoding,
                usize::MAX,
            )
            .map_err(|error| Error::Protocol(error.to_string()))?;
            ExecResponse {
                col_count: known_columns.len() as u16,
                row_count: rows.len() as u32,
                columns: known_columns.to_vec(),
                rows,
            }
        } else if frame.msg_type == ACK || frame.msg_type == EXEC_RESPONSE || frame.msg_type == 160
        {
            let mut response = ExecResponse::from_bytes(&payload, self.server_encoding)
                .map_err(|e| Error::Protocol(e.to_string()))?;
            if frame.update_count > 0 && response.rows.is_empty() {
                response.row_count = frame.update_count.min(u32::MAX as u64) as u32;
            }
            response
        } else {
            return Err(Error::Protocol(format!(
                "unexpected response msg_type={}",
                frame.msg_type
            )));
        };

        if expect_rows
            && response.rows.is_empty()
            && !known_columns.is_empty()
            && !payload.is_empty()
        {
            let rows = ExecResponse::parse_inline_rows(
                &payload,
                known_columns,
                self.server_encoding,
                response.row_count as usize,
            )
            .map_err(|error| Error::Protocol(error.to_string()))?;
            if !rows.is_empty() {
                response.col_count = known_columns.len() as u16;
                response.row_count = rows.len() as u32;
                response.columns = known_columns.to_vec();
                response.rows = rows;
            }
        }

        Ok(response)
    }

    async fn protocol_commit(&mut self) -> Result<()> {
        use dameng_protocol::message::{COMMIT, CommitMessage};
        let payload = CommitMessage.encode_payload();
        self.stream
            .send_message(COMMIT, self.handle, &payload)
            .await
            .map_err(map_err)?;
        let (frame, _) = self.stream.recv_message().await.map_err(map_err)?;
        if frame.response_code < 0 {
            return Err(Error::Protocol(format!(
                "auto-commit failed: {}",
                frame.response_code
            )));
        }
        Ok(())
    }
}

type RowValues = Vec<Option<Vec<u8>>>;

fn response_to_parts(resp: ExecResponse) -> (u64, Vec<DmColumn>, Vec<RowValues>) {
    tracing::debug!(
        target: "sqlx_dameng::protocol",
        col_count = resp.col_count,
        row_count = resp.row_count,
        parsed_rows = resp.rows.len(),
        columns = ?resp
            .columns
            .iter()
            .map(|c| (&c.name, c.type_code, &c.type_name))
            .collect::<Vec<_>>(),
        "exec response decoded"
    );
    let columns: Vec<DmColumn> = resp
        .columns
        .iter()
        .enumerate()
        .map(|(ordinal, c)| DmColumn {
            ordinal,
            name: c.name.clone(),
            type_info: DmTypeInfo::new(c.type_code, c.type_name.clone()),
        })
        .collect();

    let rows: Vec<RowValues> = resp.rows.into_iter().map(|r| r.values).collect();

    let affected = if rows.is_empty() {
        resp.row_count as u64
    } else {
        rows.len() as u64
    };

    (affected, columns, rows)
}

fn build_column_names(columns: &[DmColumn]) -> Arc<HashMap<UStr, usize>> {
    let mut map = HashMap::new();
    for (i, col) in columns.iter().enumerate() {
        map.insert(UStr::new(&col.name), i);
    }
    Arc::new(map)
}

/// 是否像会返回行的查询（用于 BIND_EXEC2 的 is_query 标志）。
fn looks_like_query(sql: &str) -> bool {
    let s = sql.trim_start();
    let head = s.get(..12).unwrap_or(s);
    let upper = head.to_ascii_uppercase();
    upper.starts_with("SELECT")
        || upper.starts_with("WITH")
        || upper.starts_with("SHOW")
        || upper.starts_with("EXPLAIN")
        || upper.starts_with("(") // (SELECT ...) 派生表 / 子查询包装
}

/// 统计 `?` 占位符（忽略字符串字面量中的 `?`）。
fn count_placeholders(sql: &str) -> usize {
    let mut count = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => {
                if in_single && chars.peek() == Some(&'\'') {
                    chars.next();
                } else {
                    in_single = !in_single;
                }
            }
            '"' if !in_single => {
                in_double = !in_double;
            }
            '?' if !in_single && !in_double => count += 1,
            _ => {}
        }
    }
    count
}

fn rewrite_placeholders_as_null(sql: &str) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' if !in_double => {
                out.push(c);
                if in_single && chars.peek() == Some(&'\'') {
                    if let Some(q) = chars.next() {
                        out.push(q);
                    }
                } else {
                    in_single = !in_single;
                }
            }
            '"' if !in_single => {
                in_double = !in_double;
                out.push(c);
            }
            '?' if !in_single && !in_double => out.push_str("NULL"),
            _ => out.push(c),
        }
    }
    out
}

fn extract_error_message(payload: &[u8], code: i32) -> String {
    if payload.len() >= 16 {
        let msg_len = u32::from_le_bytes([
            payload[12],
            payload.get(13).copied().unwrap_or(0),
            payload.get(14).copied().unwrap_or(0),
            payload.get(15).copied().unwrap_or(0),
        ]) as usize;
        if msg_len > 0 && payload.len() >= 16 + msg_len {
            return format!(
                "{code}: {}",
                String::from_utf8_lossy(&payload[16..16 + msg_len])
            );
        }
    }
    format!("response_code={code}")
}

fn looks_like_inline_row_payload(payload: &[u8], column_count: usize) -> bool {
    let offsets_end = 10 + column_count * 2;
    let first_column_offset = payload
        .get(10..12)
        .map(|bytes| u16::from_le_bytes([bytes[0], bytes[1]]) as usize)
        .unwrap_or(0);
    payload.len() >= offsets_end
        && payload[0] as usize >= offsets_end
        && payload[1] & !1 == 0
        && payload.get(6..10) == Some(&[0, 0, 0, 0])
        && (offsets_end..=payload.len()).contains(&first_column_offset)
}

#[derive(Debug)]
struct DmDatabaseError {
    code: i32,
    message: String,
}

impl std::fmt::Display for DmDatabaseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Dameng error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for DmDatabaseError {}

impl sqlx_core::error::DatabaseError for DmDatabaseError {
    fn message(&self) -> &str {
        &self.message
    }

    fn code(&self) -> Option<std::borrow::Cow<'_, str>> {
        Some(std::borrow::Cow::Owned(self.code.to_string()))
    }

    fn kind(&self) -> sqlx_core::error::ErrorKind {
        sqlx_core::error::ErrorKind::Other
    }

    fn as_error(&self) -> &(dyn std::error::Error + Send + Sync + 'static) {
        self
    }

    fn as_error_mut(&mut self) -> &mut (dyn std::error::Error + Send + Sync + 'static) {
        self
    }

    fn into_error(self: Box<Self>) -> Box<dyn std::error::Error + Send + Sync + 'static> {
        self
    }
}

impl<'c> Executor<'c> for &'c mut DmConnection {
    type Database = Dameng;

    fn fetch_many<'e, 'q: 'e, E>(
        self,
        mut query: E,
    ) -> BoxStream<'e, Result<Either<DmQueryResult, DmRow>, Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Self::Database>,
    {
        let args = match query.take_arguments() {
            Ok(a) => a,
            Err(e) => {
                return stream::once(async move { Err(Error::Encode(e)) }).boxed();
            }
        };
        let sql = query.sql();

        let fut = async move {
            let (result, rows) = self.run_query(sql.as_str(), args).await?;
            Ok::<_, Error>((result, rows))
        };

        stream::once(fut)
            .map_ok(|(result, rows)| {
                let result_stream =
                    stream::once(async move { Ok::<_, Error>(Either::Left(result)) });
                let row_stream =
                    stream::iter(rows.into_iter().map(|r| Ok::<_, Error>(Either::Right(r))));
                result_stream.chain(row_stream)
            })
            .try_flatten()
            .boxed()
    }

    fn fetch_optional<'e, 'q: 'e, E>(self, query: E) -> BoxFuture<'e, Result<Option<DmRow>, Error>>
    where
        'c: 'e,
        E: 'q + Execute<'q, Self::Database>,
    {
        let mut s = self.fetch_many(query);
        async move {
            while let Some(item) = s.try_next().await? {
                if let Either::Right(row) = item {
                    return Ok(Some(row));
                }
            }
            Ok(None)
        }
        .boxed()
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        _parameters: &'e [DmTypeInfo],
    ) -> BoxFuture<'e, Result<DmStatement, Error>>
    where
        'c: 'e,
    {
        async move {
            self.ensure_clean().await?;
            let metadata = self.describe_statement(sql.as_str()).await?;
            Ok(DmStatement { sql, metadata })
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dameng_protocol::message::response::{Column, ExecResponse, Row};

    #[test]
    fn extract_error_message_with_payload() {
        let mut payload = vec![0u8; 16];
        let msg = b"permission denied";
        payload[12..16].copy_from_slice(&(msg.len() as u32).to_le_bytes());
        payload.extend_from_slice(msg);
        let s = extract_error_message(&payload, -6001);
        assert!(s.contains("permission denied"));
        assert!(s.contains("-6001"));
    }

    #[test]
    fn extract_error_message_fallback() {
        assert_eq!(extract_error_message(&[], -1), "response_code=-1");
    }

    #[test]
    fn response_to_parts_maps_columns_and_rows() {
        let resp = ExecResponse {
            col_count: 1,
            row_count: 1,
            columns: vec![Column {
                name: "ID".into(),
                type_name: "INT".into(),
                type_code: 4,
                precision: 0,
                scale: 0,
                nullable: true,
                display_size: 0,
                table_name: String::new(),
                schema_name: String::new(),
                lob_tab_id: 0,
                lob_col_id: 0,
            }],
            rows: vec![Row {
                row_id: 0,
                values: vec![Some(1_i32.to_le_bytes().to_vec())],
            }],
        };
        let (affected, columns, rows) = response_to_parts(resp);
        assert_eq!(affected, 1);
        assert_eq!(columns[0].name, "ID");
        assert_eq!(columns[0].type_info.type_code, 4);
        assert_eq!(rows[0][0].as_ref().unwrap(), &1_i32.to_le_bytes());
    }

    #[test]
    fn response_to_parts_dml_uses_row_count() {
        let resp = ExecResponse {
            col_count: 0,
            row_count: 3,
            columns: vec![],
            rows: vec![],
        };
        let (affected, columns, rows) = response_to_parts(resp);
        assert_eq!(affected, 3);
        assert!(columns.is_empty());
        assert!(rows.is_empty());
    }

    #[test]
    fn looks_like_query_recognizes_common_forms() {
        assert!(looks_like_query("SELECT 1"));
        assert!(looks_like_query("  with t as (select 1) select * from t"));
        assert!(looks_like_query("EXPLAIN SELECT 1"));
        assert!(looks_like_query("(SELECT 1)"));
        assert!(!looks_like_query("INSERT INTO t VALUES (1)"));
        assert!(!looks_like_query("UPDATE t SET a=1"));
    }

    #[test]
    fn count_placeholders_skips_literals() {
        assert_eq!(count_placeholders("SELECT ? FROM t WHERE a = ?"), 2);
        assert_eq!(count_placeholders("SELECT '?' AS q, ?"), 1);
        assert_eq!(count_placeholders("SELECT ''?, ?"), 2);
    }

    #[test]
    fn rewrite_placeholders_as_null_basic() {
        let s = rewrite_placeholders_as_null("SELECT id FROM t WHERE id = ?");
        assert!(s.contains("NULL"));
        assert!(!s.contains('?'));
    }

    #[test]
    fn build_column_names_indexes() {
        let cols = vec![
            DmColumn {
                ordinal: 0,
                name: "a".into(),
                type_info: DmTypeInfo::int(),
            },
            DmColumn {
                ordinal: 1,
                name: "b".into(),
                type_info: DmTypeInfo::varchar(),
            },
        ];
        let map = build_column_names(&cols);
        assert_eq!(map.get("a").copied(), Some(0));
        assert_eq!(map.get("b").copied(), Some(1));
    }
}
