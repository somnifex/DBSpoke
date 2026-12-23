use std::ops::Range;

use crate::{Error, Result};

pub fn firebird_current_statement(sql: &str, cursor: usize) -> Result<String> {
    let mut units = 0;
    let position = sql
        .char_indices()
        .find_map(|(position, ch)| {
            let offset = units;
            units += ch.len_utf16();
            (offset >= cursor).then_some(position)
        })
        .unwrap_or(sql.len());
    let statements = statements(sql)?;
    Ok(statements
        .iter()
        .find(|(_, end)| position < *end)
        .or_else(|| statements.last())
        .map_or_else(String::new, |(range, _)| sql[range.clone()].to_owned()))
}

pub(crate) fn statements(sql: &str) -> Result<Vec<(Range<usize>, usize)>> {
    let mut statements = Vec::new();
    let mut offset = 0;
    let mut start = None;
    let mut terminator = ";";
    let mut header = Vec::new();
    let mut procedural = false;
    let mut declaring = false;
    let mut depth = 0usize;
    while offset < sql.len() {
        let rest = &sql[offset..];
        if rest.starts_with(terminator) && (terminator != ";" || (!declaring && depth == 0)) {
            let end = offset + terminator.len();
            if let Some(start) = start.take() {
                statements.push((start..offset, end));
            }
            offset = end;
            header.clear();
            procedural = false;
            continue;
        }
        if rest.starts_with("--") {
            offset += rest.find('\n').unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with("/*") {
            offset += comment_end(rest)?;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        if ch.is_whitespace() {
            offset += ch.len_utf8();
            continue;
        }
        if start.is_none()
            && let Some(argument) = set_term(rest)
        {
            let (next, tail) = argument.split_once(terminator).ok_or_else(invalid_script)?;
            let next = next.trim_ascii();
            if next.is_empty() || !next.bytes().all(|byte| byte.is_ascii_graphic()) {
                return Err(invalid_script());
            }
            terminator = next;
            offset = sql.len() - tail.len();
            continue;
        }
        start.get_or_insert(offset);
        if matches!(ch, 'q' | 'Q') && rest.as_bytes().get(1) == Some(&b'\'') {
            let literal = &rest[2..];
            let opening = literal.chars().next().ok_or_else(invalid_script)?;
            let closing = match opening {
                '(' => ')',
                '[' => ']',
                '{' => '}',
                '<' => '>',
                ch => ch,
            };
            let close = format!("{closing}'");
            let content = &literal[opening.len_utf8()..];
            let end = content.find(&close).ok_or_else(invalid_script)?;
            offset += 2 + opening.len_utf8() + end + close.len();
        } else if matches!(ch, '\'' | '"') {
            offset += quoted_end(rest, ch)?;
        } else if ch.is_alphabetic() || ch == '_' {
            let end = rest
                .char_indices()
                .skip(1)
                .find(|(index, ch)| {
                    rest[*index..].starts_with(terminator)
                        || !(ch.is_alphanumeric() || matches!(ch, '_' | '$'))
                })
                .map_or(rest.len(), |(index, _)| index);
            let word = &rest[..end];
            if terminator == ";" {
                if header.len() < 4 {
                    header.push(word.to_ascii_uppercase());
                    let words: Vec<_> = header.iter().map(String::as_str).collect();
                    procedural |= match words.as_slice() {
                        ["EXECUTE", "BLOCK"] => true,
                        ["CREATE" | "ALTER" | "RECREATE", rest @ ..] => matches!(
                            rest.strip_prefix(&["OR", "ALTER"]).unwrap_or(rest),
                            ["PROCEDURE" | "TRIGGER" | "FUNCTION" | "PACKAGE"]
                        ),
                        _ => false,
                    };
                }
                if procedural {
                    if word.eq_ignore_ascii_case("BEGIN") {
                        declaring = false;
                        depth += 1;
                    } else if word.eq_ignore_ascii_case("CASE") && depth != 0 {
                        depth += 1;
                    } else if word.eq_ignore_ascii_case("END") {
                        depth = depth.saturating_sub(1);
                    } else if word.eq_ignore_ascii_case("DECLARE") && depth == 0 {
                        declaring = true;
                    }
                }
            }
            offset += end;
        } else {
            offset += ch.len_utf8();
        }
    }
    if let Some(start) = start {
        statements.push((start..offset, offset));
    }
    Ok(statements)
}

fn set_term(sql: &str) -> Option<&str> {
    let (set, rest) = sql.split_at_checked(3)?;
    if !set.eq_ignore_ascii_case("SET") || !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let (term, rest) = rest.trim_start().split_at_checked(4)?;
    (term.eq_ignore_ascii_case("TERM") && rest.starts_with(char::is_whitespace)).then_some(rest)
}

fn comment_end(sql: &str) -> Result<usize> {
    let mut depth = 1;
    let mut end = 2;
    while let Some(index) = sql[end..].find(['/', '*']) {
        end += index;
        if sql[end..].starts_with("/*") {
            depth += 1;
            end += 2;
        } else if sql[end..].starts_with("*/") {
            depth -= 1;
            end += 2;
            if depth == 0 {
                return Ok(end);
            }
        } else {
            end += 1;
        }
    }
    Err(invalid_script())
}

fn quoted_end(sql: &str, quote: char) -> Result<usize> {
    let mut matches = sql.match_indices(quote).skip(1).peekable();
    while let Some((position, _)) = matches.next() {
        if matches
            .peek()
            .is_some_and(|(next, _)| *next == position + 1)
        {
            matches.next();
        } else {
            return Ok(position + 1);
        }
    }
    Err(invalid_script())
}

fn invalid_script() -> Error {
    Error::Invalid("Firebird 脚本包含未结束的引号、注释或无效的 SET TERM".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_firebird_block_with_utf16_cursor() {
        let block = "EXECUTE BLOCK AS DECLARE X VARCHAR(20); BEGIN\n X = q'{😀' ^ ;}'; /* ^ /* ; */ */\nEND";
        let sql = format!("-- 注释\nSET TERM ^ ;\n{block}^\nSET TERM ; ^\nSELECT 2;");
        let cursor = |part| sql[..sql.find(part).unwrap()].encode_utf16().count();
        assert_eq!(
            firebird_current_statement(&sql, cursor("END")).unwrap(),
            block
        );
        assert_eq!(
            firebird_current_statement(&sql, cursor("SELECT 2")).unwrap(),
            "SELECT 2"
        );
        assert_eq!(statements(&sql).unwrap().len(), 2);
        assert_eq!(statements(&format!("{block}; SELECT 2;")).unwrap().len(), 2);
        assert!(statements("SET TERM ^").is_err());
    }
}
