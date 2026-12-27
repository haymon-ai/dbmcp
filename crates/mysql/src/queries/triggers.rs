//! Trigger listing statements.

use dbmcp_source::listing::Page;
use dbmcp_sql::sanitize::quote_ident;
use dbmcp_sql::{Connection as _, Dialect, SqlError};
use serde_json::Value;
use sqlx::{AssertSqlSafe, Row as _};
use tracing::warn;

use crate::connection::MysqlConnection;

const NAMES: &str = r"
    SELECT CAST(TRIGGER_NAME AS CHAR)
    FROM information_schema.TRIGGERS
    WHERE TRIGGER_SCHEMA = ?
      AND (? IS NULL OR LOWER(TRIGGER_NAME) LIKE LOWER(CONCAT('%', ?, '%')))
    ORDER BY TRIGGER_NAME
    LIMIT ? OFFSET ?";

pub(crate) async fn names(
    connection: &MysqlConnection,
    page: Page,
    pattern: Option<&str>,
    database: &str,
) -> Result<Vec<String>, SqlError> {
    connection
        .fetch_scalar(
            sqlx::query(NAMES)
                .bind(database)
                .bind(pattern)
                .bind(pattern)
                .bind(page.limit())
                .bind(page.offset()),
            None,
        )
        .await
}

/// `EVENT_MANIPULATION` holds one event, or on `MariaDB` 12.0 and later a list
/// such as `INSERT,UPDATE`; `CREATE TRIGGER` wants `OR` between them. Trigger
/// names are unique per schema, so `ORDER BY TRIGGER_NAME` needs no tiebreaker.
const DETAILS: &str = r#"
    SELECT
        CAST(TRIGGER_NAME AS CHAR) AS name,
        JSON_OBJECT(
            'schema',              CAST(EVENT_OBJECT_SCHEMA AS CHAR),
            'table',               CAST(EVENT_OBJECT_TABLE  AS CHAR),
            'timing',              CAST(ACTION_TIMING       AS CHAR),
            'events',              JSON_EXTRACT(CONCAT('["', REPLACE(EVENT_MANIPULATION, ',', '","'), '"]'), '$'),
            'activationLevel',     CAST(ACTION_ORIENTATION  AS CHAR),
            'definition',          CONCAT(
                'CREATE DEFINER=`',
                REPLACE(LEFT(DEFINER, LENGTH(DEFINER) - LENGTH(SUBSTRING_INDEX(DEFINER, '@', -1)) - 1), '`', '``'),
                '`@`',
                REPLACE(SUBSTRING_INDEX(DEFINER, '@', -1), '`', '``'),
                '`',
                ' TRIGGER ',
                '`', REPLACE(TRIGGER_NAME, '`', '``'), '`',
                ' ', ACTION_TIMING, ' ', REPLACE(EVENT_MANIPULATION, ',', ' OR '),
                ' ON ',
                '`', REPLACE(EVENT_OBJECT_TABLE,  '`', '``'), '`',
                ' FOR EACH ROW ', ACTION_STATEMENT
            ),
            'sqlMode',             CAST(SQL_MODE                AS CHAR),
            'characterSetClient',  CAST(CHARACTER_SET_CLIENT    AS CHAR),
            'collationConnection', CAST(COLLATION_CONNECTION    AS CHAR),
            'databaseCollation',   CAST(DATABASE_COLLATION      AS CHAR)
        ) AS entry
    FROM information_schema.TRIGGERS
    WHERE TRIGGER_SCHEMA = ?
      AND (? IS NULL OR LOWER(TRIGGER_NAME) LIKE LOWER(CONCAT('%', ?, '%')))
    ORDER BY TRIGGER_NAME
    LIMIT ? OFFSET ?"#;

pub(crate) async fn details(
    connection: &MysqlConnection,
    page: Page,
    pattern: Option<&str>,
    database: &str,
) -> Result<Vec<(String, Value)>, SqlError> {
    let mut rows: Vec<(String, Value)> = connection
        .fetch(
            sqlx::query(DETAILS)
                .bind(database)
                .bind(pattern)
                .bind(pattern)
                .bind(page.limit())
                .bind(page.offset()),
            None,
        )
        .await?;
    let definitions = rows
        .iter_mut()
        .map(|(name, entry)| (name.clone(), &mut entry["definition"]))
        .collect();
    add_update_columns(connection, database, definitions).await?;
    Ok(rows)
}

/// 1 where a trigger can have an `UPDATE OF` column list, else 0.
const HAS_UPDATE_COLUMNS: &str = "SELECT 0 /*M!110800 + 1 */";

const CREATE: &str = "SHOW CREATE TRIGGER";

/// Adds the missing `UPDATE OF` column lists to the `definitions`, given by trigger name.
///
/// `MariaDB` 11.8 has such triggers, but `information_schema` lists their columns
/// only from 12.2, so every version is read with one `SHOW CREATE TRIGGER` per update trigger.
pub(crate) async fn add_update_columns(
    connection: &MysqlConnection,
    database: &str,
    definitions: Vec<(String, &mut Value)>,
) -> Result<(), SqlError> {
    let mut updates: Vec<_> = definitions
        .into_iter()
        .filter(|(name, definition)| {
            definition
                .as_str()
                .and_then(|definition| split_events(name, definition))
                .is_some_and(|(_, events, _)| events.contains("UPDATE"))
        })
        .collect();
    if updates.is_empty() {
        return Ok(());
    }
    connection
        .with_connection(CREATE, None, connection.query_timeout(), false, async |conn| {
            if sqlx::query_scalar::<_, i64>(HAS_UPDATE_COLUMNS)
                .fetch_one(&mut *conn)
                .await?
                == 0
            {
                return Ok(());
            }
            for (name, definition) in &mut updates {
                let sql = format!(
                    "{CREATE} {}.{}",
                    quote_ident(database, Dialect::Mariadb),
                    quote_ident(name, Dialect::Mariadb)
                );
                let row = match sqlx::raw_sql(AssertSqlSafe(sql)).fetch_one(&mut *conn).await {
                    Ok(row) => row,
                    // The trigger was dropped after it was listed, or its table cannot be opened.
                    Err(error @ sqlx::Error::Database(_)) if !MysqlConnection::is_timeout(&error) => {
                        warn!(%error, "could not read a trigger; its definition may lack the UPDATE OF columns");
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                // A body can hold bytes that are not UTF-8.
                let statement: Vec<u8> = row.try_get_unchecked("SQL Original Statement")?;
                let columns = update_columns(&String::from_utf8_lossy(&statement));
                if let Some(columns) = columns
                    && let Some((head, events, tail)) = definition.as_str().and_then(|d| split_events(name, d))
                {
                    // The server accepts a column list only on the last event.
                    let events = events.replace("UPDATE OR DELETE", "DELETE OR UPDATE");
                    **definition = format!("{head}{events} OF {columns}{tail}").into();
                }
            }
            Ok(())
        })
        .await
}

/// Splits a listed `definition` around its timing and events, such as `BEFORE INSERT OR UPDATE`.
fn split_events<'a>(name: &str, definition: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
    let name = format!("` TRIGGER {} ", quote_ident(name, Dialect::Mariadb));
    let start = definition.find(&name)? + name.len();
    let end = start + definition[start..].find(" ON ")?;
    Some((&definition[..start], &definition[start..end], &definition[end..]))
}

/// Reads the quoted `UPDATE OF` column list of a `CREATE TRIGGER` statement as its author wrote it.
fn update_columns(mut statement: &str) -> Option<String> {
    let mut previous = "";
    loop {
        let token = next_token(&mut statement)?;
        // After a dot, the server also takes a keyword as the trigger name.
        if token.eq_ignore_ascii_case("UPDATE") && previous != "." {
            break;
        }
        previous = token;
    }
    if !next_token(&mut statement)?.eq_ignore_ascii_case("OF") {
        return None;
    }
    let mut columns = Vec::new();
    loop {
        let name = next_token(&mut statement)?;
        let name = match name.chars().next()? {
            quote @ ('`' | '"') => name[1..name.len() - 1].replace(&format!("{quote}{quote}"), &quote.to_string()),
            _ => name.to_owned(),
        };
        columns.push(quote_ident(&name, Dialect::Mariadb));
        if next_token(&mut statement)? != "," {
            return Some(columns.join(", "));
        }
    }
}

/// Takes the next name, keyword or symbol off a trigger header, skipping comments; names keep their quotes.
///
/// sqlparser splits unquoted names such as `2e` and `0x1g`, which the server reads whole.
fn next_token<'a>(sql: &mut &'a str) -> Option<&'a str> {
    loop {
        *sql = sql.trim_ascii_start();
        let end = if sql.starts_with('#') || sql.starts_with("--") {
            "\n"
        } else if sql.starts_with("/*") {
            "*/"
        } else {
            break;
        };
        *sql = sql.split_once(end)?.1;
    }
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '$') || !c.is_ascii();
    let length = match sql.chars().next()? {
        quote @ ('`' | '"') => {
            let mut end = 1;
            loop {
                end += sql[end..].find(quote)? + 1;
                if !sql[end..].starts_with(quote) {
                    break end;
                }
                end += 1;
            }
        }
        first if in_name(first) => sql.find(|c| !in_name(c)).unwrap_or(sql.len()),
        _ => 1,
    };
    let (token, rest) = sql.split_at(length);
    *sql = rest;
    Some(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_columns_reads_the_list_as_written() {
        for (statement, expected) in [
            ("CREATE TRIGGER t BEFORE UPDATE ON x FOR EACH ROW SET @a = 1", None),
            (
                "CREATE TRIGGER t BEFORE UPDATE OF a ON x FOR EACH ROW SET @a = 1",
                Some("`a`"),
            ),
            (
                "create trigger t before insert or update of `b``c`,`d,e`, `on` on x for each row set @a = 1",
                Some("`b``c`, `d,e`, `on`"),
            ),
            (
                "CREATE TRIGGER /* UPDATE OF q */ `UPDATE OF r` BEFORE UPDATE /* s */ OF a, # t\n 1b, -- u\n é,$c ON x",
                Some("`a`, `1b`, `é`, `$c`"),
            ),
            (
                r#"CREATE DEFINER="root"@"%" TRIGGER "t" BEFORE UPDATE OF "a""b", C ON x FOR EACH ROW SET @a = 1"#,
                Some(r#"`a"b`, `C`"#),
            ),
            ("CREATE TRIGGER s.update BEFORE UPDATE OF a ON x", Some("`a`")),
            ("CREATE TRIGGER t BEFORE UPDATE OF 2e, 0x1g ON x", Some("`2e`, `0x1g`")),
        ] {
            assert_eq!(update_columns(statement).as_deref(), expected, "{statement}");
        }
    }

    #[test]
    fn split_events_ignores_look_alikes_in_names() {
        let definition = "CREATE DEFINER=`x TRIGGER ``t`` BEFORE UPDATE ON `@`%` TRIGGER `t` AFTER DELETE ON `u`";
        let (_, events, tail) = split_events("t", definition).expect("splits");
        assert_eq!((events, tail), ("AFTER DELETE", " ON `u`"));
    }
}
