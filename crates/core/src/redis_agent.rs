use redis::cmd;

use crate::{
    Cell, Profile, Result,
    agent::{ObjectGrant, PAGE_BYTES, RecordsPage, RecordsRequest, denied, invalid},
    redis_store::Client,
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Kind {
    String,
    Hash,
    List,
    Set,
    ZSet,
    Stream,
}

impl Kind {
    pub(crate) fn columns(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::String => &[("value", "string")],
            Self::Hash => &[("field", "bytes"), ("field_value", "bytes")],
            Self::List => &[("position", "integer"), ("item", "bytes")],
            Self::Set => &[("member", "bytes")],
            Self::ZSet => &[("sorted_member", "bytes"), ("score", "real")],
            Self::Stream => &[("id", "stream_id"), ("entries", "json_pairs")],
        }
    }
}

pub(crate) async fn key_kind(client: &mut Client, key: &str) -> Result<Kind> {
    if key.is_empty() || key.len() > 1024 {
        return Err(invalid("Redis 授权键名须为 1 至 1024 字节的 UTF-8 文本"));
    }
    let kind: String = client
        .query(cmd("TYPE").arg(key))
        .await
        .map_err(|_| denied())?;
    match kind.as_str() {
        "string" => Ok(Kind::String),
        "hash" => Ok(Kind::Hash),
        "list" => Ok(Kind::List),
        "set" => Ok(Kind::Set),
        "zset" => Ok(Kind::ZSet),
        "stream" => Ok(Kind::Stream),
        _ => Err(denied()),
    }
}

pub(crate) async fn read(
    profile: &Profile,
    scope: &ObjectGrant,
    request: &RecordsRequest,
    offset: u32,
    limit: u32,
    continuation: Option<&str>,
    page_bytes: usize,
) -> Result<RecordsPage> {
    if !request
        .fields
        .iter()
        .all(|field| scope.fields.contains(field))
    {
        return Err(denied());
    }
    if !request.equals.is_empty() || !request.sort.is_empty() {
        return Err(invalid("Redis 使用原生顺序读取，当前不支持筛选或指定排序"));
    }
    let key = &scope.name;
    let mut client = Client::from_profile(profile).await?;
    let kind = key_kind(&mut client, key).await?;
    let projection = request
        .fields
        .iter()
        .map(|field| {
            kind.columns()
                .iter()
                .position(|(name, _)| name == field)
                .ok_or_else(denied)
        })
        .collect::<Result<Vec<_>>>()?;
    let restart = || invalid("Redis 键类型或分页位置发生变化，请从第一页重新读取");
    let (cursor, consumed) = match continuation {
        Some(text) => {
            let (cursor_kind, position) = text.split_once(':').ok_or_else(restart)?;
            if cursor_kind != kind.cursor_tag() {
                return Err(restart());
            }
            position.split_once('/').ok_or_else(restart)?
        }
        None if offset == 0 => ("0", "0"),
        None => return Err(restart()),
    };
    let skipped = consumed.parse::<usize>().map_err(|_| restart())?;
    let limit = limit as usize;

    let mut next_scan = 0;
    let mut stream_ids = Vec::new();
    let batch = match kind {
        Kind::String => {
            if offset != 0 {
                return Err(restart());
            }
            let data: Vec<u8> = client
                .query(cmd("GETRANGE").arg(key).arg(0).arg(page_bytes))
                .await
                .map_err(|_| denied())?;
            if data.len() > page_bytes {
                return Err(invalid("Redis 字符串超过返回大小限制"));
            }
            vec![vec![data]]
        }
        Kind::Hash | Kind::Set => {
            let scan = if kind == Kind::Hash { "HSCAN" } else { "SSCAN" };
            let (next, values): (u64, Vec<Vec<u8>>) = client
                .query(cmd(scan).arg(key).arg(cursor).arg("COUNT").arg(limit))
                .await
                .map_err(|_| denied())?;
            next_scan = next;
            rows(values, kind.columns().len())?
        }
        Kind::List | Kind::ZSet => {
            let command = if kind == Kind::List {
                "LRANGE"
            } else {
                "ZRANGE"
            };
            let mut range = cmd(command);
            range.arg(key).arg(offset).arg(offset as usize + limit);
            if kind == Kind::ZSet {
                range.arg("WITHSCORES");
            }
            let entries: Vec<Vec<u8>> = client.query(&range).await.map_err(|_| denied())?;
            rows(entries, if kind == Kind::List { 1 } else { 2 })?
        }
        Kind::Stream => {
            let start = if continuation.is_none() {
                "-".into()
            } else {
                format!("({cursor}")
            };
            let entries: Vec<(String, Vec<Vec<u8>>)> = client
                .query(
                    cmd("XRANGE")
                        .arg(key)
                        .arg(start)
                        .arg("+")
                        .arg("COUNT")
                        .arg(limit + 1),
                )
                .await
                .map_err(|_| denied())?;
            entries
                .into_iter()
                .map(|(id, values)| {
                    stream_ids.push(id);
                    values
                })
                .collect()
        }
    };
    if skipped > batch.len() || key_kind(&mut client, key).await? != kind {
        return Err(restart());
    }
    let batch_size = batch.len();
    let mut page = RecordsPage {
        fields: request.fields.clone(),
        rows: Vec::new(),
        has_more: false,
        source_revision: None,
    };
    let mut remaining = page_bytes - 2;
    for (index, row) in batch.into_iter().enumerate().skip(skipped).take(limit) {
        let cells = projection
            .iter()
            .map(|&field| match (kind, field) {
                (Kind::List, 0) => Ok(Cell::Integer((offset as usize + index).to_string())),
                (Kind::List, 1) => bytes_cell(&row[0]),
                (Kind::ZSet, 1) => Ok(Cell::Real(
                    std::str::from_utf8(&row[1]).map_err(|_| denied())?.into(),
                )),
                (Kind::Stream, 0) => Ok(Cell::Text(stream_ids[index].clone())),
                (Kind::Stream, 1) => stream_pairs(&row),
                _ => bytes_cell(&row[field]),
            })
            .collect::<Result<Vec<_>>>();
        let encoded = cells.and_then(|cells| {
            let bytes = serde_json::to_vec(&cells)?.len() + usize::from(!page.rows.is_empty());
            if bytes > remaining {
                return Err(row_too_large());
            }
            Ok((cells, bytes))
        });
        let (cells, bytes) = match encoded {
            Err(crate::Error::Invalid(_)) if !page.rows.is_empty() => break,
            result => result?,
        };
        remaining -= bytes;
        page.rows.push(cells);
    }

    let consumed = skipped + page.rows.len();
    let remaining_batch = consumed < batch_size;
    let next_position = match kind {
        Kind::Hash | Kind::Set if remaining_batch => Some(format!("{cursor}/{consumed}")),
        Kind::Hash | Kind::Set if next_scan != 0 => Some(format!("{next_scan}/0")),
        Kind::Stream if remaining_batch => Some(format!("{}/0", stream_ids[consumed - 1])),
        Kind::List | Kind::ZSet if remaining_batch => Some("0/0".into()),
        _ => None,
    };
    page.has_more = next_position.is_some();
    page.source_revision =
        next_position.map(|position| format!("{}:{position}", kind.cursor_tag()));
    Ok(page)
}

impl Kind {
    fn cursor_tag(self) -> &'static str {
        match self {
            Self::String => "string",
            Self::Hash => "hash",
            Self::List => "list",
            Self::Set => "set",
            Self::ZSet => "zset",
            Self::Stream => "stream",
        }
    }
}

fn rows(values: Vec<Vec<u8>>, width: usize) -> Result<Vec<Vec<Vec<u8>>>> {
    if !values.len().is_multiple_of(width) {
        return Err(denied());
    }
    let mut values = values.into_iter();
    let mut rows = Vec::with_capacity(values.len() / width);
    while values.len() != 0 {
        rows.push(values.by_ref().take(width).collect());
    }
    Ok(rows)
}

fn row_too_large() -> crate::Error {
    invalid("单行超过返回大小限制，请减少投影字段")
}

fn bytes_cell(bytes: &[u8]) -> Result<Cell> {
    if bytes.len() > PAGE_BYTES {
        return Err(row_too_large());
    }
    Ok(match std::str::from_utf8(bytes) {
        Ok(text) => Cell::Text(text.into()),
        Err(_) => crate::sqlite::blob(bytes),
    })
}

fn stream_pairs(values: &[Vec<u8>]) -> Result<Cell> {
    let (pairs, tail) = values.as_chunks::<2>();
    if !tail.is_empty() {
        return Err(denied());
    }
    if values.iter().map(|bytes| bytes.len() + 1).sum::<usize>() > PAGE_BYTES {
        return Err(row_too_large());
    }
    let pairs = pairs
        .iter()
        .map(|[field, value]| Ok([bytes_cell(field)?, bytes_cell(value)?]))
        .collect::<Result<Vec<_>>>()?;
    Ok(Cell::Text(serde_json::to_string(&pairs)?))
}
