use sqlparser::{
    dialect::MySqlDialect,
    tokenizer::{Token, Tokenizer},
};
use sqlx::{AssertSqlSafe, MySqlConnection, Row};

use crate::{ObjectIndex, Result, mysql_grid::identifier, network::database_error};

#[derive(Debug, PartialEq)]
pub(crate) struct AnalyticKey {
    pub(crate) primary: bool,
    pub(crate) columns: Vec<String>,
}

impl AnalyticKey {
    fn index(self) -> ObjectIndex {
        let kind = if self.primary {
            "PRIMARY KEY"
        } else {
            "UNIQUE KEY"
        };
        let names = self
            .columns
            .iter()
            .map(|name| identifier(name))
            .collect::<Vec<_>>();
        ObjectIndex {
            name: format!("{kind} ({})", names.join(", ")),
            unique: true,
            primary_key: self.primary,
        }
    }
}

pub(crate) async fn table_key(
    db: &mut MySqlConnection,
    schema: &str,
    table: &str,
) -> Result<Option<AnalyticKey>> {
    let relation = format!("{}.{}", identifier(schema), identifier(table));
    Ok(parse_key(&definition(db, &relation).await?))
}

pub(crate) async fn indexes(
    db: &mut MySqlConnection,
    schema: &str,
    table: &str,
) -> Result<Vec<ObjectIndex>> {
    let mut indexes: Vec<_> = table_key(db, schema, table)
        .await?
        .into_iter()
        .map(AnalyticKey::index)
        .collect();
    // 两种 FE 均将二级索引的 Non_unique 返回为空字符串，原生行键来自建表定义。
    let relation = format!("{}.{}", identifier(schema), identifier(table));
    let rows = sqlx::raw_sql(AssertSqlSafe(format!("SHOW INDEX FROM {relation}")))
        .fetch_all(db)
        .await
        .map_err(database_error)?;
    for row in rows {
        let name: String = row.try_get(2).map_err(database_error)?;
        if !indexes.iter().any(|index| index.name == name) {
            indexes.push(ObjectIndex {
                name,
                unique: false,
                primary_key: false,
            });
        }
    }
    Ok(indexes)
}

pub(crate) async fn definition(db: &mut MySqlConnection, relation: &str) -> Result<String> {
    let row = sqlx::raw_sql(AssertSqlSafe(format!("SHOW CREATE TABLE {relation}")))
        .fetch_one(db)
        .await
        .map_err(database_error)?;
    row.try_get(1).map_err(database_error)
}

pub(crate) fn parse_key(create_sql: &str) -> Option<AnalyticKey> {
    let tokens = Tokenizer::new(&MySqlDialect {}, create_sql)
        .tokenize()
        .ok()?
        .into_iter()
        .filter(|token| !matches!(token, Token::Whitespace(_)))
        .collect::<Vec<_>>();
    let word_is = |token: Option<&Token>, expected: &str| matches!(token, Some(Token::Word(word)) if word.quote_style.is_none() && word.value.eq_ignore_ascii_case(expected));
    if !word_is(tokens.first(), "CREATE") || !word_is(tokens.get(1), "TABLE") {
        return None;
    }
    let start = tokens
        .iter()
        .position(|token| matches!(token, Token::LParen))?;
    let mut depth = 1;
    let mut end = start + 1;
    while depth > 0 {
        match tokens.get(end)? {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ => {}
        }
        end += 1;
    }
    // 只接受列定义之后的原生 OLAP 表模型，避免将列注释或表达式误判为键。
    let model = tokens.get(end..)?;
    if !word_is(model.first(), "ENGINE")
        || !matches!(model.get(1), Some(Token::Eq))
        || !word_is(model.get(2), "OLAP")
        || !(word_is(model.get(3), "PRIMARY") || word_is(model.get(3), "UNIQUE"))
        || !word_is(model.get(4), "KEY")
        || !matches!(model.get(5), Some(Token::LParen))
    {
        return None;
    }
    let mut names = Vec::new();
    let mut expect_name = true;
    for token in &model[6..] {
        match (expect_name, token) {
            (true, Token::Word(word)) => {
                names.push(word.value.clone());
                expect_name = false;
            }
            (false, Token::Comma) => expect_name = true,
            (false, Token::RParen) => {
                return (!names.is_empty()).then_some(AnalyticKey {
                    primary: word_is(model.get(3), "PRIMARY"),
                    columns: names,
                });
            }
            _ => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{AnalyticKey, parse_key};

    #[test]
    fn parses_analytic_unique_key() {
        assert_eq!(
            parse_key(
                "CREATE TABLE records (id bigint NOT NULL, note varchar(40)) ENGINE=OLAP UNIQUE KEY(id) DISTRIBUTED BY HASH(id) BUCKETS 1"
            ),
            Some(AnalyticKey {
                primary: false,
                columns: vec!["id".into()]
            })
        );
    }

    #[test]
    fn parses_composite_primary_key() {
        assert_eq!(
            parse_key(
                "CREATE TABLE records (shard INT, id BIGINT) ENGINE=OLAP PRIMARY KEY (shard, id)"
            ),
            Some(AnalyticKey {
                primary: true,
                columns: vec!["shard".into(), "id".into()]
            })
        );
    }

    #[test]
    fn rejects_duplicate_or_aggregate_table_keys() {
        assert_eq!(
            parse_key(
                "CREATE TABLE records (id BIGINT, amount DECIMAL) ENGINE=OLAP DUPLICATE KEY(id)"
            ),
            None
        );
        assert_eq!(
            parse_key(
                "CREATE TABLE records (id BIGINT, amount DECIMAL) ENGINE=OLAP AGGREGATE KEY(id)"
            ),
            None
        );
    }

    #[test]
    fn ignores_key_text_in_comments_and_literals() {
        assert_eq!(
            parse_key(
                "CREATE TABLE records (id BIGINT, note VARCHAR(40) COMMENT 'UNIQUE KEY(fake)') /* PRIMARY KEY(nope) */ ENGINE=OLAP UNIQUE KEY (id)"
            ),
            Some(AnalyticKey {
                primary: false,
                columns: vec!["id".into()]
            })
        );
    }
    #[test]
    fn rejects_external_engines_and_expression_markers() {
        for ddl in [
            "CREATE TABLE records (id INT) ENGINE=MYSQL UNIQUE KEY(id)",
            "CREATE VIEW records AS SELECT PRIMARY KEY(id) FROM source",
            "CREATE TABLE records (id INT, UNIQUE KEY(id)) ENGINE=OLAP DUPLICATE KEY(id)",
            "CREATE TABLE records (id INT) ENGINE=OLAP UNIQUE KEY(lower(id))",
        ] {
            assert_eq!(parse_key(ddl), None, "{ddl}");
        }
    }
}
