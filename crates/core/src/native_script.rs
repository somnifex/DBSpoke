use sqlparser::{
    dialect::{AnsiDialect, ClickHouseDialect, Dialect, MsSqlDialect, MySqlDialect, OracleDialect},
    tokenizer::{Location, Token, Tokenizer},
};

use crate::{Driver, Error, Result};

// Oracle 过程块和达梦过程块以单独一行的 / 分隔。
fn is_block(prefix: &[String], driver: Driver, tokens: usize) -> bool {
    let mut words = prefix.iter().map(String::as_str);
    match words.next() {
        Some("BEGIN") => driver != Driver::Dameng || tokens > 1,
        Some("DECLARE") => true,
        Some("CREATE") => matches!(
            words
                .find(|word| !matches!(*word, "OR" | "REPLACE" | "EDITIONABLE" | "NONEDITIONABLE")),
            Some("FUNCTION" | "PROCEDURE" | "PACKAGE" | "TRIGGER" | "TYPE")
        ),
        _ => false,
    }
}

fn transaction(driver: Driver, words: &[String], count: usize) -> Option<&'static str> {
    if words.len() != count {
        return None;
    }
    if driver.uses_iris() && words == ["START", "TRANSACTION"] {
        return Some("START TRANSACTION");
    }
    let single =
        count == 1 && (driver.uses_iris() || matches!(driver, Driver::Dameng | Driver::Gbase8s));
    let work = driver == Driver::Gbase8s && count == 2 && words[1] == "WORK";
    if single || work {
        return ["BEGIN", "COMMIT", "ROLLBACK"]
            .into_iter()
            .find(|&command| command == words[0]);
    }
    None
}

pub(crate) fn statements(driver: Driver, sql: &str) -> Result<Vec<&str>> {
    Ok(split(driver, sql)?
        .into_iter()
        .map(|(text, _)| text)
        .collect())
}

// 记录分隔符位置。规范化事务命令时，尾部注释仍属于当前语句。
fn split(driver: Driver, sql: &str) -> Result<Vec<(&str, usize)>> {
    let dialect: &dyn Dialect = match driver {
        Driver::Iris | Driver::Cache => &MsSqlDialect {},
        Driver::Presto | Driver::Trino | Driver::Gbase8s => &AnsiDialect {},
        Driver::Clickhouse => &ClickHouseDialect {},
        // Hive 和 TDengine 字符串接受反斜杠转义，并使用反引号引用标识符。
        Driver::Hive | Driver::Tdengine => &MySqlDialect {},
        Driver::Dameng | Driver::Oracle | Driver::OceanbaseOracle => &OracleDialect {},
        _ => return Err(Error::Invalid("此数据源使用独立的语句解析器".into())),
    };
    let mut tokens = Vec::new();
    let tokenized = Tokenizer::new(dialect, sql).tokenize_with_location_into_buf(&mut tokens);
    let mut lines = vec![0];
    lines.extend(sql.match_indices('\n').map(|(position, _)| position + 1));
    // sqlparser 按字符计列，同一行下一个分隔符从上次的位置继续查找。
    let mut previous = Location::new(1, 1);
    let mut position = 0;
    let mut offset = |location: Location| {
        if previous.line != location.line {
            position = lines[location.line as usize - 1];
            previous.column = 1;
        }
        let distance = (location.column - previous.column) as usize;
        position += sql[position..]
            .char_indices()
            .nth(distance)
            .map_or(sql.len() - position, |(index, _)| index);
        previous = location;
        position
    };
    let procedural = driver.uses_oracle() || driver == Driver::Dameng;
    let mut result = Vec::new();
    let mut start = 0;
    let mut prefix = Vec::new();
    let mut count = 0;
    let mut clickhouse_insert = false;
    let mut depth = 0usize;
    let mut after_dot = false;
    let mut brace_comment = false;
    let finish = |start: usize, end: usize, words: &[String], count| {
        let command: Option<&str> = transaction(driver, words, count);
        command.unwrap_or_else(|| sql[start..end].trim())
    };
    for item in &tokens {
        if matches!(item.token, Token::Whitespace(_) | Token::EOF) {
            continue;
        }
        if driver == Driver::Gbase8s && (brace_comment || item.token == Token::LBrace) {
            brace_comment = item.token != Token::RBrace;
            continue;
        }
        let slash = procedural && matches!(item.token, Token::Div) && {
            let line_start = lines[item.span.start.line as usize - 1];
            sql[line_start..]
                .lines()
                .next()
                .is_some_and(|line| line.trim() == "/")
        };
        let delimiter = matches!(item.token, Token::SemiColon)
            && !(procedural && is_block(&prefix, driver, count));
        if slash || delimiter {
            let end = offset(item.span.start);
            if count > 0 {
                result.push((finish(start, end, &prefix, count), end));
            }
            start = end + 1;
            count = 0;
            prefix.clear();
            clickhouse_insert = false;
            depth = 0;
            after_dot = false;
            continue;
        }
        if let Token::Word(word) = &item.token
            && word.quote_style.is_none()
        {
            if prefix.len() < 6 && (procedural || driver.uses_iris() || driver == Driver::Gbase8s) {
                prefix.push(word.value.to_ascii_uppercase());
            }
            if driver == Driver::Clickhouse && depth == 0 {
                if count == 0 {
                    clickhouse_insert = word.value.eq_ignore_ascii_case("INSERT");
                } else if clickhouse_insert && count >= 3 && !after_dot {
                    if word.value.eq_ignore_ascii_case("FORMAT") {
                        // INSERT INTO 目标及可选列清单之后的 FORMAT 引入原始数据。
                        result.push((&sql[start..], sql.len()));
                        return Ok(result);
                    }
                    if word.value.eq_ignore_ascii_case("VALUES")
                        || word.value.eq_ignore_ascii_case("SELECT")
                    {
                        clickhouse_insert = false;
                    }
                }
            }
        }
        if clickhouse_insert {
            match item.token {
                Token::LParen => depth += 1,
                Token::RParen => depth = depth.saturating_sub(1),
                _ => {}
            }
            after_dot = item.token == Token::Period;
        }
        count += 1;
    }
    tokenized.map_err(|_| Error::Invalid("无法识别 SQL 脚本中的引号或注释".into()))?;
    if brace_comment {
        return Err(Error::Invalid("GBase 8s 大括号注释未结束".into()));
    }
    if count > 0 {
        result.push((finish(start, sql.len(), &prefix, count), sql.len()));
    }
    Ok(result)
}

pub fn native_current_statement(driver: Driver, sql: &str, cursor: usize) -> Result<String> {
    let statements = split(driver, sql)?;
    let cursor = sql
        .char_indices()
        .scan(0, |offset, (position, character)| {
            let start = *offset;
            *offset += character.len_utf16();
            Some((start, position))
        })
        .find(|(offset, _)| *offset >= cursor)
        .map_or(sql.len(), |(_, position)| position);
    Ok(statements
        .iter()
        .find(|(_, end)| cursor <= *end)
        .or_else(|| statements.last())
        .map_or_else(String::new, |(statement, _)| (*statement).to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dameng_transaction_and_block_have_distinct_boundaries() {
        let block = "BEGIN\n  NULL;\n  NULL;\nEND;";
        let script = format!(
            "-- 😀;\r\nBEGIN /* transaction */; SELECT '甲;' FROM DUAL; -- end\nROLLBACK;\n{block}\n/\nSELECT 2 FROM DUAL;"
        );
        assert_eq!(
            statements(Driver::Dameng, &script).unwrap(),
            [
                "BEGIN",
                "SELECT '甲;' FROM DUAL",
                "ROLLBACK",
                block,
                "SELECT 2 FROM DUAL"
            ]
        );
        let cursor = script[..script.find("NULL").unwrap()]
            .encode_utf16()
            .count();
        assert_eq!(
            native_current_statement(Driver::Dameng, &script, cursor).unwrap(),
            block
        );
    }

    #[test]
    fn worker_scripts_keep_quoted_semicolons_and_ignore_empty_statements() {
        for driver in [Driver::Iris, Driver::Cache] {
            let script = "/* ; */ BEGIN; SELECT 'a;''b' AS [semi;colon]; COMMIT -- tail\n; ;";
            assert_eq!(
                statements(driver, script).unwrap(),
                ["BEGIN", "SELECT 'a;''b' AS [semi;colon]", "COMMIT"]
            );
        }
        let hive = "SELECT 'a\\';b' AS x; SELECT 2; -- ;";
        assert_eq!(
            statements(Driver::Hive, hive).unwrap(),
            ["SELECT 'a\\';b' AS x", "SELECT 2"]
        );
        assert!(statements(Driver::Hive, "SELECT 1; SELECT 'open").is_err());
    }

    #[test]
    fn transaction_comments_keep_the_cursor_on_the_original_command() {
        for (driver, command, normalized) in [
            (Driver::Dameng, "begin", "BEGIN"),
            (
                Driver::Iris,
                "start /* ; */ transaction",
                "START TRANSACTION",
            ),
            (Driver::Cache, "start\r\ntransaction", "START TRANSACTION"),
            (Driver::Gbase8s, "begin { ; } work", "BEGIN"),
            (Driver::Gbase8s, "rollback work", "ROLLBACK"),
        ] {
            let script = format!("SELECT '😀;'; {command} /* 末尾 */  ; SELECT 2");
            let cursor = script[..script.find("末尾").unwrap()]
                .encode_utf16()
                .count();
            assert_eq!(
                native_current_statement(driver, &script, cursor).unwrap(),
                normalized
            );
            assert_eq!(
                statements(driver, &script).unwrap(),
                ["SELECT '😀;'", normalized, "SELECT 2"]
            );
        }
        assert!(statements(Driver::Gbase8s, "SELECT 1; { open").is_err());
    }

    #[test]
    fn clickhouse_raw_format_preserves_lines_and_semicolons() {
        let payload = "INSERT INTO events FORMAT TSV\nO'Brien;abc\n  ";
        let script = format!("SELECT 1;{payload}");
        assert_eq!(
            statements(Driver::Clickhouse, &script).unwrap(),
            ["SELECT 1", payload]
        );
        for insert in [
            "INSERT INTO format VALUES ('a;b')",
            "INSERT INTO db.format (format) VALUES ('a;b')",
            "INSERT INTO events (id, format) SELECT 1, 'a;b'",
        ] {
            let script = format!("{insert}; SELECT 1");
            assert_eq!(
                statements(Driver::Clickhouse, &script).unwrap(),
                [insert, "SELECT 1"]
            );
        }
    }
}
