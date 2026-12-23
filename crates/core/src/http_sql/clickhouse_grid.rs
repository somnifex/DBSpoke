use super::{Session, clickhouse_string, field, invalid};
use crate::{
    Cell, Change, GridCommit, GridRowOutcome, GridWriteMode, NetworkCredentials, ObjectIndex,
    Result, ResultSet, TableData,
    grid::{self, GridAccess, RowValues, TableColumn},
    network, sqlite,
};

const REVISION: &str = "hex(SHA256(concat(toString(uuid), create_table_query)))";

struct Table {
    engine: String,
    primary: String,
    sorting: String,
    revision: Option<String>,
}

struct Grid<'a> {
    session: &'a Session,
    credentials: &'a NetworkCredentials,
    relation: String,
    filter: String,
}

impl Session {
    pub(crate) async fn clickhouse_indexes(
        &self,
        credentials: &NetworkCredentials,
        schema: &str,
        name: &str,
    ) -> Result<Vec<ObjectIndex>> {
        let grid = Grid::new(self, credentials, schema, name);
        let table = grid.table().await?;
        let mut indexes = Vec::new();
        if !table.primary.is_empty() {
            let unique = table.engine == "EmbeddedRocksDB";
            let label = if unique {
                "PRIMARY KEY"
            } else {
                "PRIMARY KEY（非唯一）"
            };
            indexes.push(ObjectIndex {
                name: format!("{label} {}", table.primary),
                unique,
                primary_key: unique,
            });
        }
        if !table.sorting.is_empty() {
            indexes.push(ObjectIndex {
                name: format!("ORDER BY {}", table.sorting),
                unique: false,
                primary_key: false,
            });
        }
        if table.engine.ends_with("MergeTree") {
            let sql = format!(
                "SELECT name, type FROM system.data_skipping_indices WHERE database={} AND table={} ORDER BY name",
                clickhouse_string(schema),
                clickhouse_string(name)
            );
            for row in self.catalog_query(credentials, &sql).await?.rows {
                indexes.push(ObjectIndex {
                    name: format!("{} · {}", field(&row, 0)?, field(&row, 1)?),
                    unique: false,
                    primary_key: false,
                });
            }
        }
        Ok(indexes)
    }

    pub(crate) async fn clickhouse_browse(
        &self,
        credentials: &NetworkCredentials,
        schema: &str,
        name: &str,
        offset: u32,
    ) -> Result<TableData> {
        let grid = Grid::new(self, credentials, schema, name);
        let table = grid.table().await.ok();
        let (fields, rows, has_more) = self.browse(credentials, schema, name, offset, None).await?;
        let mut page = TableData {
            columns: network::preview_columns(fields),
            rows,
            has_more,
            editable: false,
            read_only_reason: Some("未确认唯一行标识，按全部结果列排序预览"),
            write_mode: None,
            table_revision: None,
            grid_access: None,
            supports_time_range: false,
        };
        let Some(table) = table else { return Ok(page) };
        if table.engine != "EmbeddedRocksDB" {
            if table.engine.ends_with("MergeTree") {
                page.read_only_reason = Some("MergeTree 允许相同主键和排序键，无法唯一定位一行");
            }
            return Ok(page);
        }
        let Some(revision) = table.revision.as_deref() else {
            return Ok(page);
        };
        let Ok(columns) = grid.columns(&table.primary).await else {
            page.read_only_reason = Some("无法核对单列主键、字段类型或计算列，仅供预览");
            return Ok(page);
        };
        if !columns
            .iter()
            .zip(&page.columns)
            .all(|(a, b)| a.name == b.name && a.declared_type == b.declared_type)
            || columns.len() != page.columns.len()
            || grid.table().await?.revision.as_deref() != Some(revision)
        {
            return Err(invalid("表结构已变化，请重新读取"));
        }
        page.columns = columns;
        if self.read_only {
            page.read_only_reason = Some("连接已设为只读");
            return Ok(page);
        }
        let Ok(access) = grid
            .access(&table.primary, schema, name, page.columns.len())
            .await
        else {
            page.read_only_reason = Some("无法核对当前账号的网格写入权限");
            return Ok(page);
        };
        if access.insert || access.update || access.delete {
            for column in &mut page.columns {
                column.writable = access.insert || (access.update && !column.primary_key);
            }
            page.editable = true;
            page.read_only_reason = None;
            page.write_mode = Some(GridWriteMode::PerRow);
            page.table_revision = table.revision;
        } else {
            page.read_only_reason = Some("当前账号缺少写入权限或无法排除行策略隐藏同键数据");
        }
        page.grid_access = Some(access);
        Ok(page)
    }

    pub(crate) async fn clickhouse_commit(
        &self,
        credentials: &NetworkCredentials,
        schema: &str,
        name: &str,
        expected: &[String],
        changes: &[Change],
        revision: &str,
    ) -> Result<GridCommit> {
        if self.read_only || changes.len() > grid::PAGE_SIZE * 2 {
            return Err(invalid("请使用可写连接，每次最多提交 200 行"));
        }
        let grid = Grid::new(self, credentials, schema, name);
        let table = grid.table().await?;
        if table.engine != "EmbeddedRocksDB" || table.revision.as_deref() != Some(revision) {
            return Err(invalid("表或引擎已变化，请刷新后编辑"));
        }
        let columns = grid.columns(&table.primary).await?;
        if !columns.iter().map(|column| &column.name).eq(expected) {
            return Err(invalid("表字段已变化，请刷新后编辑"));
        }
        let access = grid
            .access(&table.primary, schema, name, columns.len())
            .await?;
        let guard = format!(
            "EXISTS (SELECT 1 FROM system.tables WHERE {} AND {REVISION}={})",
            grid.filter,
            clickhouse_string(revision)
        );
        let mut rows = Vec::with_capacity(changes.len());
        for change in changes {
            let result = async {
                let values = access.validate(&columns, change)?;
                let write = grid.write(
                    &columns,
                    values,
                    &guard,
                    matches!(change, Change::Delete { .. }),
                )?;
                grid.apply(write, revision).await
            }
            .await;
            if !grid::record_row(&mut rows, result, changes.len()) {
                break;
            }
        }
        Ok(GridCommit::PerRow { rows })
    }
}

impl<'a> Grid<'a> {
    fn new(
        session: &'a Session,
        credentials: &'a NetworkCredentials,
        schema: &str,
        name: &str,
    ) -> Self {
        Self {
            session,
            credentials,
            relation: session.relation(schema, name),
            filter: format!(
                "database={} AND name={}",
                clickhouse_string(schema),
                clickhouse_string(name)
            ),
        }
    }

    async fn read(&self, sql: String) -> Result<ResultSet> {
        self.session
            .catalog_query(
                self.credentials,
                &format!("{sql} SETTINGS use_query_cache=0"),
            )
            .await
    }

    async fn table(&self) -> Result<Table> {
        let result = self.read(format!("SELECT engine, primary_key, sorting_key, toString(uuid), {REVISION} FROM system.tables WHERE {}",self.filter)).await?;
        let [row] = result.rows.as_slice() else {
            return Err(invalid("未找到唯一的 ClickHouse 表"));
        };
        let uuid = field(row, 3)?;
        Ok(Table {
            engine: field(row, 0)?.into(),
            primary: field(row, 1)?.into(),
            sorting: field(row, 2)?.into(),
            revision: (uuid != "00000000-0000-0000-0000-000000000000")
                .then_some(field(row, 4)?.to_owned()),
        })
    }

    async fn columns(&self, primary: &str) -> Result<Vec<TableColumn>> {
        let result = self.read(format!("SELECT name,type,default_kind,is_in_primary_key FROM system.columns WHERE (database,table) IN (SELECT database,name FROM system.tables WHERE {}) ORDER BY position",self.filter)).await?;
        let mut columns = Vec::new();
        for row in result.rows {
            let name = field(&row, 0)?;
            let declared_type = field(&row, 1)?;
            let primary_key = matches!(row.get(3), Some(Cell::Integer(v)) if v == "1");
            if !matches!(field(&row, 2)?, "" | "DEFAULT")
                || !supported(inner_type(declared_type))
                || (primary_key
                    && (name != primary
                        || name.is_empty()
                        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        || declared_type.starts_with("Nullable(")))
            {
                return Err(invalid("无法逐列核对字段类型或主键表达式"));
            }
            columns.push(TableColumn {
                name: name.into(),
                declared_type: declared_type.into(),
                primary_key,
                writable: false,
            });
        }
        if columns.iter().filter(|c| c.primary_key).count() != 1 {
            return Err(invalid("需要一个可验证的主键列"));
        }
        Ok(columns)
    }

    // readonly=1 会让 CHECK GRANT 对写操作返回 0，使用当前可写连接的实际权限。
    async fn command(&self, sql: &str) -> Result<ResultSet> {
        let mut budget = sqlite::RESULT_BYTES;
        self.session
            .query(
                self.credentials,
                sql,
                false,
                Default::default(),
                &mut budget,
                &mut |_, _, _| {},
            )
            .await
    }

    async fn access(
        &self,
        primary: &str,
        schema: &str,
        name: &str,
        count: usize,
    ) -> Result<GridAccess> {
        let check = async |action: &str| -> Result<bool> {
            let result = self
                .command(&format!("CHECK GRANT {action} ON {}", self.relation))
                .await?;
            Ok(
                matches!(result.rows.first().and_then(|row| row.first()),Some(Cell::Integer(value)) if value == "1"),
            )
        };
        // INSERT 在此引擎会覆盖同键行，必须能排除行策略将已有键隐藏的情况。
        let insert = check("INSERT").await? && self.read(format!(
            "SELECT 1 FROM system.row_policies WHERE database IN ('', {}) AND table IN ('', {}) LIMIT 1",
            clickhouse_string(schema),clickhouse_string(name)
        )).await.is_ok_and(|result| result.rows.is_empty());
        Ok(GridAccess {
            fixed_key: vec![primary.into()],
            insert,
            update: count > 1 && check("ALTER UPDATE").await?,
            delete: check("ALTER DELETE").await?,
            update_fields: None,
        })
    }

    fn write(
        &self,
        columns: &[TableColumn],
        values: RowValues<'_>,
        guard: &str,
        deleting: bool,
    ) -> Result<Write> {
        let mut names = Vec::new();
        let mut inputs = Vec::new();
        let mut before = Vec::new();
        let mut after = Vec::new();
        let mut key = None;
        for (index, column) in columns.iter().enumerate() {
            let name = self.session.quote(&column.name);
            let old = values
                .original
                .map(|row| literal(column, &row[index]))
                .transpose()?;
            let new = values.changes[index]
                .map(|value| literal(column, value))
                .transpose()?;
            if column.primary_key {
                let value = old
                    .as_ref()
                    .or(new.as_ref())
                    .ok_or_else(|| invalid("请填写主键"))?;
                key = Some(format!("{name}={value}"));
            }
            let predicate = |value: &String| {
                if value == "NULL" {
                    format!("{name} IS NULL")
                } else {
                    format!("{name}={value}")
                }
            };
            if let Some(value) = &old {
                before.push(predicate(value));
            }
            if let Some(value) = new.as_ref().or(old.as_ref()) {
                after.push(predicate(value));
            }
            if let Some(value) = new {
                names.push(name);
                inputs.push(value);
            }
        }
        let key = key.ok_or_else(|| invalid("缺少主键"))?;
        let relation = &self.relation;
        let before = values.original.map(|_| before.join(" AND "));
        let sql = if let Some(filter) = &before {
            let action = if deleting {
                "DELETE".into()
            } else {
                let assignments = names
                    .iter()
                    .zip(&inputs)
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect::<Vec<_>>();
                format!("UPDATE {}", assignments.join(", "))
            };
            format!(
                "ALTER TABLE {relation} {action} WHERE {filter} AND {guard} SETTINGS mutations_sync=2, use_query_cache=0"
            )
        } else {
            format!(
                "INSERT INTO {relation} ({}) SELECT {} WHERE NOT EXISTS (SELECT 1 FROM {relation} WHERE {key}) AND {guard} SETTINGS async_insert=0, use_query_cache=0",
                names.join(", "),
                inputs.join(", ")
            )
        };
        Ok(Write {
            sql,
            key,
            before,
            after: (!deleting).then(|| after.join(" AND ")),
        })
    }

    async fn matches(&self, key: &str, predicate: Option<&str>) -> Result<bool> {
        let filter = predicate.unwrap_or(key);
        let result = self
            .read(format!(
                "SELECT 1 FROM {} WHERE {filter} LIMIT 2",
                self.relation
            ))
            .await?;
        Ok(result.rows.len() == usize::from(predicate.is_some()))
    }

    async fn apply(&self, write: Write, revision: &str) -> Result<GridRowOutcome> {
        if self.table().await?.revision.as_deref() != Some(revision) {
            return Err(invalid("表已变化，请刷新后编辑"));
        }
        if !self.matches(&write.key, write.before.as_deref()).await? {
            return Err(invalid(if write.before.is_some() {
                "原行已被修改或删除"
            } else {
                "主键已存在"
            }));
        }
        // 并发新增相同的行也会通过终值核对，条件 INSERT 必须有本次写入的证据。
        let request = self.session.clickhouse_request(
            self.credentials,
            self.session.endpoint.clone(),
            &write.sql,
            false,
        );
        let receipt = self
            .session
            .receive_body(request, &Default::default(), false)
            .await;
        let headers = match receipt {
            Ok((body, headers)) if body.iter().all(u8::is_ascii_whitespace) => headers,
            _ => return Ok(unknown_write()),
        };
        if write.before.is_none()
            && let Some(outcome) = insert_failure(&headers)
        {
            return Ok(outcome);
        }
        let confirmed = async {
            let matches = self.matches(&write.key, write.after.as_deref()).await?;
            Ok::<_, crate::Error>(
                matches && self.table().await?.revision.as_deref() == Some(revision),
            )
        }
        .await;
        Ok(if matches!(confirmed, Ok(true)) {
            GridRowOutcome::Applied
        } else {
            unknown_write()
        })
    }
}

fn unknown_write() -> GridRowOutcome {
    GridRowOutcome::Unknown {
        message: "无法确认 ClickHouse 回执、行值或表版本，请核对原表".into(),
    }
}

// 只校验网格的同步 INSERT。ALTER UPDATE 和 DELETE 即使生效也可能返回 0。
fn insert_failure(headers: &reqwest::header::HeaderMap) -> Option<GridRowOutcome> {
    #[derive(serde::Deserialize)]
    struct Summary {
        written_rows: String,
    }
    let mut summaries = headers.get_all("X-ClickHouse-Summary").iter();
    let summary = summaries
        .next()
        .and_then(|header| serde_json::from_slice::<Summary>(header.as_bytes()).ok());
    if summaries.next().is_some() {
        return Some(unknown_write());
    }
    match summary.as_ref().map(|value| value.written_rows.as_str()) {
        Some("1") => None,
        Some("0") => Some(GridRowOutcome::Failed {
            message: "主键已存在或表已变化，本次未新增行".into(),
        }),
        _ => Some(unknown_write()),
    }
}

struct Write {
    sql: String,
    key: String,
    before: Option<String>,
    after: Option<String>,
}

fn inner_type(declared: &str) -> &str {
    declared
        .strip_prefix("Nullable(")
        .and_then(|ty| ty.strip_suffix(')'))
        .unwrap_or(declared)
}

fn decimal_size(ty: &str) -> Option<(usize, usize)> {
    let (precision, scale) = ty
        .strip_prefix("Decimal(")?
        .strip_suffix(')')?
        .split_once(',')?;
    Some((precision.parse().ok()?, scale.trim().parse().ok()?))
}

fn supported(ty: &str) -> bool {
    matches!(
        ty,
        "UInt8"
            | "UInt16"
            | "UInt32"
            | "UInt64"
            | "Int8"
            | "Int16"
            | "Int32"
            | "Int64"
            | "String"
            | "Bool"
            | "Date"
    ) || decimal_size(ty).is_some()
}

fn literal(column: &TableColumn, cell: &Cell) -> Result<String> {
    let ty = inner_type(&column.declared_type);
    let invalid_value = || {
        invalid(format!(
            "{} 的值不符合 {}",
            column.name, column.declared_type
        ))
    };
    if matches!(cell, Cell::Null) {
        return if ty != column.declared_type {
            Ok("NULL".into())
        } else {
            Err(invalid_value())
        };
    }
    let raw = cell.display();
    let valid = match ty {
        "String" => {
            let hex = sqlite::blob(raw.as_bytes());
            return Ok(format!("unhex('{}')", &hex.display()[2..]));
        }
        "Bool" => {
            return match raw.to_ascii_lowercase().as_str() {
                "true" | "1" => Ok("true".into()),
                "false" | "0" => Ok("false".into()),
                _ => Err(invalid_value()),
            };
        }
        "Date" => chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").is_ok_and(|date| {
            date.to_string() == raw && ("1970-01-01"..="2149-06-06").contains(&raw)
        }),
        "UInt8" => raw.parse::<u8>().is_ok(),
        "UInt16" => raw.parse::<u16>().is_ok(),
        "UInt32" => raw.parse::<u32>().is_ok(),
        "UInt64" => raw.parse::<u64>().is_ok(),
        "Int8" => raw.parse::<i8>().is_ok(),
        "Int16" => raw.parse::<i16>().is_ok(),
        "Int32" => raw.parse::<i32>().is_ok(),
        "Int64" => raw.parse::<i64>().is_ok(),
        _ => decimal_size(ty)
            .is_some_and(|(precision, scale)| grid::fits_decimal(raw, precision, scale)),
    };
    if !valid {
        return Err(invalid_value());
    }
    Ok(format!(
        "accurateCast({}, {})",
        clickhouse_string(raw),
        clickhouse_string(ty)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderMap;

    #[test]
    fn grid_insert_requires_one_unambiguous_written_row() {
        let name = "x-clickhouse-summary";
        let mut headers = HeaderMap::new();
        assert!(matches!(
            insert_failure(&headers),
            Some(GridRowOutcome::Unknown { .. })
        ));
        for summary in [
            "{",
            "{}",
            r#"{"written_rows":"2"}"#,
            r#"{"written_rows":"0","written_rows":"1"}"#,
        ] {
            headers.insert(name, summary.parse().unwrap());
            assert!(matches!(
                insert_failure(&headers),
                Some(GridRowOutcome::Unknown { .. })
            ));
        }
        headers.insert(name, r#"{"written_rows":"0"}"#.parse().unwrap());
        assert!(matches!(
            insert_failure(&headers),
            Some(GridRowOutcome::Failed { .. })
        ));
        headers.insert(
            name,
            r#"{"written_rows":"1","read_rows":"2"}"#.parse().unwrap(),
        );
        assert!(insert_failure(&headers).is_none());
        headers.append(name, r#"{"written_rows":"0"}"#.parse().unwrap());
        assert!(matches!(
            insert_failure(&headers),
            Some(GridRowOutcome::Unknown { .. })
        ));
    }
}
