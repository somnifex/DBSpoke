use std::time::Duration;

use serde_json::Value;

use crate::{
    Cell, Result,
    agent::{FilterValue, ObjectGrant, PAGE_BYTES, RecordsPage, RecordsRequest, denied, invalid},
    meilisearch::SearchClient,
};

pub(crate) fn validate_projection(fields: &[String]) -> Result<()> {
    if fields.iter().any(|field| {
        field.is_empty() || field.contains(['.', '*']) || field.chars().any(char::is_control)
    }) {
        return Err(invalid("Meilisearch 查询授权须选择明确的顶层 JSON 字段"));
    }
    Ok(())
}

pub(crate) async fn read(
    client: &SearchClient,
    scope: &ObjectGrant,
    request: &RecordsRequest,
    offset: u32,
    limit: u32,
    source_revision: Option<&str>,
) -> Result<RecordsPage> {
    tokio::time::timeout(Duration::from_secs(3), async {
        let (index, columns) = client
            .meili_agent_structure(&scope.name)
            .await
            .map_err(|_| denied())?
            .ok_or_else(denied)?;
        // 配对跟随索引名，游标只适用于发出首页时的版本。
        let revision = serde_json::to_string(&index)?;
        if source_revision.is_some_and(|previous| previous != revision) {
            return Err(invalid("索引在分页期间已变化，请从首页重新读取"));
        }
        let allowed = |field: &str| {
            scope.fields.iter().any(|item| item == field)
                && columns.iter().any(|item| item.name == field)
        };
        if request
            .fields
            .iter()
            .map(String::as_str)
            .chain(request.equals.iter().map(|item| item.field.as_str()))
            .chain(request.sort.iter().map(|item| item.field.as_str()))
            .any(|field| !allowed(field))
        {
            return Err(denied());
        }
        validate_projection(&scope.fields)?;

        let filters = request
            .equals
            .iter()
            .map(|filter| {
                if !can_use_in_expression(&filter.field) {
                    return Err(invalid("Meilisearch 筛选字段名称不受支持"));
                }
                let field = serde_json::to_string(&filter.field)?;
                predicate(&field, &filter.value)
            })
            .collect::<Result<Vec<_>>>()?;
        let sort = request
            .sort
            .iter()
            .map(|sort| {
                if !can_use_in_expression(&sort.field) {
                    return Err(invalid("Meilisearch 排序字段名称不受支持"));
                }
                Ok(format!(
                    "{}:{}",
                    sort.field,
                    if sort.descending { "desc" } else { "asc" }
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let page = client
            .fetch_documents(&scope.name, &request.fields, &filters, &sort, offset, limit)
            .await?;
        let current = client.index(&scope.name).await.map_err(|_| denied())?;
        if index != current {
            return Err(invalid("查询期间索引已变化，请重新读取"));
        }

        let expected = page
            .total
            .saturating_sub(u64::from(offset))
            .min(u64::from(limit));
        if page.offset != offset || page.limit != limit || page.results.len() as u64 != expected {
            return Err(invalid(
                "Meilisearch 返回的页长与总数不一致，请检查排序字段或重试",
            ));
        }
        let mut rows = Vec::new();
        let mut remaining = PAGE_BYTES;
        for document in page.results {
            let document = document
                .as_object()
                .ok_or_else(|| invalid("Meilisearch 返回的记录格式无效"))?;
            let row = request
                .fields
                .iter()
                .map(|field| json_cell(document.get(field)))
                .collect::<Vec<_>>();
            let size = serde_json::to_vec(&row)?.len() + 1;
            if size > remaining {
                if rows.is_empty() {
                    return Err(invalid("单行超过返回大小限制，请减少投影字段"));
                }
                break;
            }
            remaining -= size;
            rows.push(row);
        }
        Ok(RecordsPage {
            fields: request.fields.clone(),
            has_more: u64::from(offset) + (rows.len() as u64) < page.total,
            rows,
            source_revision: Some(revision),
        })
    })
    .await
    .map_err(|_| invalid("Meilisearch 结构化查询超时"))?
}

fn can_use_in_expression(field: &str) -> bool {
    !matches!(field, "_geo" | "_vectors")
        && field
            .chars()
            .all(|ch| ch.is_alphanumeric() || matches!(ch, '_' | '-'))
}

fn predicate(field: &str, value: &FilterValue) -> Result<String> {
    let literal = match value {
        FilterValue::Null => return Ok(format!("{field} IS NULL")),
        FilterValue::Integer(text) => {
            let value = text.parse::<i64>().map_err(|_| invalid("整数筛选值无效"))?;
            if value.unsigned_abs() > 9_007_199_254_740_991 {
                return Err(invalid("整数超出 Meilisearch 的精确筛选范围"));
            }
            value.to_string()
        }
        FilterValue::Real(value) if value.is_finite() => serde_json::to_string(value)?,
        FilterValue::Real(_) => return Err(invalid("数值筛选条件无效")),
        FilterValue::Text(text) if text.len() <= 4096 => serde_json::to_string(text)?,
        FilterValue::Text(_) => return Err(invalid("筛选字符串超过大小限制")),
    };
    Ok(format!("{field} = {literal}"))
}

pub(crate) fn json_cell(value: Option<&Value>) -> Cell {
    match value {
        None | Some(Value::Null) => Cell::Null,
        Some(Value::String(text)) => Cell::Text(text.clone()),
        Some(Value::Number(number)) => {
            let text = number.to_string();
            if text.contains(['.', 'E', 'e']) {
                Cell::Real(text)
            } else {
                Cell::Integer(text)
            }
        }
        Some(value) => Cell::Text(value.to_string()),
    }
}
