use serde::Deserialize;
use serde_json::Value;

use crate::{Error, Result};

pub(crate) fn path(value: &str) -> Result<String> {
    let mut parts = value.split('.');
    if parts.next() != Some("root") {
        return Err(Error::Invalid("IoTDB 路径必须以 root 开头".into()));
    }
    let mut escaped = String::from("root");
    for part in parts {
        if part.is_empty() || !part.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return Err(Error::Invalid(
                "IoTDB 路径含有无效或暂未支持的节点名".into(),
            ));
        }
        escaped.push('.');
        escaped.push(char::from(96));
        escaped.push_str(part);
        escaped.push(char::from(96));
    }
    Ok(escaped)
}

#[derive(Deserialize)]
pub(crate) struct Page {
    pub code: Option<u32>,
    pub expressions: Option<Vec<String>>,
    pub column_names: Option<Vec<String>>,
    pub timestamps: Option<Vec<Value>>,
    pub values: Option<Vec<Vec<Value>>>,
}

impl Page {
    pub(crate) fn into_rows(self) -> Result<(Vec<String>, Vec<Vec<Value>>)> {
        let metadata = self.column_names.is_some();
        let mut columns = self.column_names.or(self.expressions).unwrap_or_default();
        let mut values = self.values.unwrap_or_default();
        if values.is_empty() {
            // REST v2 returns an empty outer array when the result has columns but no rows.
            values.resize_with(columns.len(), Vec::new);
        }
        if let Some(times) = self
            .timestamps
            .filter(|times| !times.is_empty() || !metadata)
        {
            columns.insert(0, "Time".into());
            values.insert(0, times);
        }
        let size = values.first().map_or(0, Vec::len);
        if values.len() != columns.len() || values.iter().any(|column| column.len() != size) {
            return Err(Error::ConnectionLost);
        }
        let mut rows: Vec<_> = (0..size)
            .map(|_| Vec::with_capacity(columns.len()))
            .collect();
        for column in values {
            for (row, value) in rows.iter_mut().zip(column) {
                row.push(value);
            }
        }
        Ok((columns, rows))
    }
}
