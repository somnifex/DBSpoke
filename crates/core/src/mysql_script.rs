use std::ops::Range;

use crate::{Error, Result};

#[derive(Default, PartialEq, Eq)]
struct Script {
    statements: Vec<(Range<usize>, usize)>,
    has_directive: bool,
}

/// 从带 DELIMITER 的编辑器文本中取出光标所在的服务端语句。
pub fn mysql_current_statement(sql: &str, cursor: usize) -> Result<String> {
    let script = parse(sql)?;
    let position = sql
        .char_indices()
        .scan(0, |units, (position, character)| {
            let offset = *units;
            *units += character.len_utf16();
            Some((offset, position))
        })
        .find(|(offset, _)| *offset >= cursor)
        .map_or(sql.len(), |(_, position)| position);
    Ok(script
        .statements
        .iter()
        .find(|(_, end)| position < *end)
        .or_else(|| script.statements.last())
        .map_or_else(String::new, |(statement, _)| {
            sql[statement.clone()].trim_ascii().to_owned()
        }))
}

pub(crate) fn server_sql(sql: &str) -> Result<Option<String>> {
    if !sql.lines().any(|line| delimiter_argument(line).is_some()) {
        return Ok(None);
    }
    let script = parse(sql)?;
    Ok(script.has_directive.then(|| {
        let mut out = String::new();
        for (statement, _) in script.statements {
            out.push_str(sql[statement].trim_ascii());
            // 先用换行结束尾部的单行注释。
            out.push_str("\n;\n");
        }
        out
    }))
}

/// 同一 COM_QUERY 可以包含多条语句。只有常规单回执语句能按结果顺序定位。
pub(crate) fn single_result_count(sql: &str) -> Option<usize> {
    let script = parse(sql).ok()?;
    if script.has_directive || sql.contains("/*!") || sql.contains("/*M!") {
        return None;
    }
    for (range, _) in &script.statements {
        let statement = sql[range.clone()].trim_ascii_start();
        let keyword = statement.split(|c: char| !c.is_ascii_alphabetic()).next()?;
        match keyword.to_ascii_uppercase().as_str() {
            "SELECT" | "INSERT" | "UPDATE" | "DELETE" | "REPLACE" | "WITH" | "SHOW" | "EXPLAIN"
            | "SET" | "START" | "COMMIT" | "ROLLBACK" | "DROP" | "TRUNCATE" => {}
            _ => return None,
        }
    }
    Some(script.statements.len())
}

fn parse(sql: &str) -> Result<Script> {
    let script = scan(sql, true, true)?;
    if scan(sql, false, false)? != script || scan(sql, true, false)? != script {
        return Err(Error::Invalid(
            "SQL 字符串的边界随当前 SQL 模式变化，请选中完整语句执行".into(),
        ));
    }
    Ok(script)
}

fn delimiter_argument(line: &str) -> Option<&str> {
    let line = line.trim_ascii_start();
    let (command, argument) = line.split_at_checked("DELIMITER".len())?;
    (command.eq_ignore_ascii_case("DELIMITER")
        && (argument.is_empty() || argument.as_bytes()[0].is_ascii_whitespace()))
    .then(|| argument.trim_ascii())
}

fn scan(sql: &str, single_escape: bool, double_escape: bool) -> Result<Script> {
    let mut script = Script::default();
    let mut start = 0;
    let mut position = 0;
    let mut delimiter = ";";
    let mut has_sql = false;
    while position < sql.len() {
        let remaining = &sql[position..];
        if !has_sql && (position == 0 || sql.as_bytes()[position - 1] == b'\n') {
            let line = remaining.split('\n').next().unwrap_or_default();
            if let Some(argument) = delimiter_argument(line) {
                if argument.is_empty()
                    || !argument.bytes().all(|byte| {
                        byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'\'' | b'"' | b'\x60')
                    })
                {
                    return Err(Error::Invalid("DELIMITER 需要一个有效的分隔符".into()));
                }
                delimiter = argument;
                script.has_directive = true;
                position += line.len();
                start = position;
                continue;
            }
        }
        if remaining.starts_with(delimiter) {
            let end = position + delimiter.len();
            if has_sql {
                script.statements.push((start..position, end));
            }
            position = end;
            start = end;
            has_sql = false;
            continue;
        }
        let bytes = remaining.as_bytes();
        let line_comment = bytes[0] == b'#'
            || (bytes.starts_with(b"--")
                && bytes
                    .get(2)
                    .is_none_or(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control()));
        if line_comment {
            position += remaining.find('\n').unwrap_or(remaining.len());
        } else if let Some(comment) = remaining.strip_prefix("/*") {
            has_sql |= comment.starts_with('!') || comment.starts_with("M!");
            position += comment.find("*/").map_or(remaining.len(), |end| end + 4);
        } else if matches!(bytes[0], b'\'' | b'"' | b'\x60') {
            has_sql = true;
            let escapes = match bytes[0] {
                b'\'' => single_escape,
                b'"' => double_escape,
                _ => false,
            };
            position += quoted_end(bytes, escapes);
        } else {
            let character = remaining.chars().next().expect("nonempty SQL");
            has_sql |= !character.is_ascii_whitespace();
            position += character.len_utf8();
        }
    }
    if has_sql {
        script.statements.push((start..position, position));
    }
    Ok(script)
}

fn quoted_end(bytes: &[u8], escapes: bool) -> usize {
    let quote = bytes[0];
    let mut position = 1;
    while let Some(byte) = bytes.get(position).copied() {
        position += 1;
        if byte == b'\\' && escapes {
            position += usize::from(position < bytes.len());
        } else if byte == quote {
            if bytes.get(position) != Some(&quote) {
                break;
            }
            position += 1;
        }
    }
    position
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_routine_with_utf16_cursor_and_preserves_quoted_delimiters() {
        let routine = "CREATE PROCEDURE p()
BEGIN
  SELECT '😀//;''文本'; -- 正文 //
  SELECT 2 AS `name//`;
END";
        let sql = format!("  DeLiMiTeR //\r\n{routine}//\r\nDELIMITER ;\r\nCALL p();");
        let cursor = |part| sql[..sql.find(part).unwrap()].encode_utf16().count();
        assert_eq!(
            mysql_current_statement(&sql, cursor("SELECT 2")).unwrap(),
            routine
        );
        assert_eq!(
            mysql_current_statement(&sql, cursor("CALL")).unwrap(),
            "CALL p()"
        );
        assert_eq!(
            server_sql(&sql).unwrap().unwrap(),
            format!("{routine}\n;\nCALL p()\n;\n")
        );
    }

    #[test]
    fn counts_only_unambiguous_single_response_commands() {
        assert_eq!(
            single_result_count("SELECT ';'; UPDATE t SET x = 'a;b';"),
            Some(2)
        );
        assert_eq!(single_result_count("SELECT 1; CALL p(); SELECT 2"), None);
        assert_eq!(single_result_count("EXECUTE stmt"), None);
        assert_eq!(single_result_count("/*! CALL p() */"), None);
    }

    #[test]
    fn ignores_directives_in_comments_and_literals() {
        let sql = "/*\nDELIMITER //\n*/\nSELECT '\nDELIMITER $$\n';";
        assert_eq!(server_sql(sql).unwrap(), None);
    }

    #[test]
    fn rejects_mode_dependent_boundaries_and_empty_delimiter() {
        assert!(server_sql("DELIMITER \nSELECT 1;").is_err());
        assert!(server_sql("DELIMITER //\nSELECT 'a\\'// SELECT 2//").is_err());
    }
}
