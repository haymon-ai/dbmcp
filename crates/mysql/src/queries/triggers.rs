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
    let triggers = rows
        .iter_mut()
        .filter_map(|(name, entry)| {
            Some((
                entry["schema"].as_str()?.to_owned(),
                name.clone(),
                &mut entry["definition"],
            ))
        })
        .collect();
    add_update_columns(connection, database, triggers).await?;
    Ok(rows)
}

/// The `UPDATE OF` support: 0 none, 1 in `SHOW CREATE TRIGGER` only, 2 also in
/// `information_schema.TRIGGERED_UPDATE_COLUMNS`; then the server version.
const SUPPORT: &str = "SELECT 0 /*M!110800 + 1 */ /*M!120200 + 1 */, CAST(@@version AS CHAR)";

/// The rows of a trigger come in the order its author wrote the columns.
const UPDATE_COLUMNS: &str = r"
    SELECT
        CAST(TRIGGER_SCHEMA      AS CHAR),
        CAST(TRIGGER_NAME        AS CHAR),
        CAST(EVENT_OBJECT_COLUMN AS CHAR)
    FROM information_schema.TRIGGERED_UPDATE_COLUMNS
    WHERE TRIGGER_SCHEMA = ?";

const CREATE: &str = "SHOW CREATE TRIGGER";

/// A listed trigger: its schema, its name, and its definition.
pub(crate) type Trigger<'a> = (String, String, &'a mut Value);

/// Adds the missing `UPDATE OF` column lists to the definitions of the `triggers`.
///
/// `MariaDB` 11.8 has such triggers, but `information_schema` lists their columns
/// only from 12.2, so 11.8 to 12.1 read them with one `SHOW CREATE TRIGGER` per
/// update trigger. A timeout keeps the definitions read before it.
pub(crate) async fn add_update_columns(
    connection: &MysqlConnection,
    database: &str,
    triggers: Vec<Trigger<'_>>,
) -> Result<(), SqlError> {
    let mut updates: Vec<_> = triggers
        .into_iter()
        .filter(|(_, name, definition)| {
            definition
                .as_str()
                .and_then(|definition| split_events(name, definition))
                .is_some_and(|(_, events, _)| events.contains("UPDATE"))
        })
        .collect();
    if updates.is_empty() {
        return Ok(());
    }
    let result = connection
        .with_connection(CREATE, None, connection.query_timeout(), false, async |conn| {
            let (support, version) = sqlx::query_as::<_, (i64, String)>(SUPPORT).fetch_one(&mut *conn).await?;
            match support {
                0 => {}
                1 => {
                    let version = version_id(&version);
                    for (schema, name, definition) in &mut updates {
                        let sql = format!(
                            "{CREATE} {}.{}",
                            quote_ident(schema, Dialect::Mariadb),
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
                        if let Some(columns) = update_columns(&String::from_utf8_lossy(&statement), version) {
                            add_columns(name, definition, &columns);
                        }
                    }
                }
                _ => {
                    let rows = sqlx::query_as::<_, (String, String, String)>(UPDATE_COLUMNS)
                        .bind(database)
                        .fetch_all(&mut *conn)
                        .await?;
                    for (schema, name, definition) in &mut updates {
                        let columns: Vec<_> = rows
                            .iter()
                            .filter(|row| row.0 == *schema && row.1 == *name)
                            .map(|row| quote_ident(&row.2, Dialect::Mariadb))
                            .collect();
                        if !columns.is_empty() {
                            add_columns(name, definition, &columns.join(", "));
                        }
                    }
                }
            }
            Ok(())
        })
        .await;
    match result {
        Err(error @ SqlError::QueryTimeout { .. }) => {
            warn!(%error, "the UPDATE OF columns of some trigger definitions are missing");
            Ok(())
        }
        result => result,
    }
}

/// Puts the quoted `columns` after the events of the `definition` of trigger `name`.
fn add_columns(name: &str, definition: &mut Value, columns: &str) {
    if let Some((head, events, tail)) = definition.as_str().and_then(|d| split_events(name, d)) {
        // The server accepts a column list only on the last event.
        let events = events.replace("UPDATE OR DELETE", "DELETE OR UPDATE");
        *definition = format!("{head}{events} OF {columns}{tail}").into();
    }
}

/// The number for a version such as `11.8.10-MariaDB`, as executable comments write it: `110810`.
fn version_id(version: &str) -> u32 {
    version
        .split(|c: char| !c.is_ascii_digit())
        .take(3)
        .map(|part| part.parse().unwrap_or(0))
        .fold(0, |id, part: u32| id * 100 + part)
}

/// Splits a listed `definition` around its timing and events, such as `BEFORE INSERT OR UPDATE`.
fn split_events<'a>(name: &str, definition: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
    let name = format!("` TRIGGER {} ", quote_ident(name, Dialect::Mariadb));
    let start = definition.find(&name)? + name.len();
    let end = start + definition[start..].find(" ON ")?;
    Some((&definition[..start], &definition[start..end], &definition[end..]))
}

/// Reads the quoted `UPDATE OF` column list of a `CREATE TRIGGER` statement as its author wrote it,
/// on a server of the given `version`.
fn update_columns(statement: &str, version: u32) -> Option<String> {
    let mut tokens = Tokens {
        sql: statement,
        version,
        executable: false,
    };
    let mut previous = "";
    loop {
        let token = tokens.next()?;
        // After a dot, the server also takes a keyword as the trigger name.
        if token.eq_ignore_ascii_case("UPDATE") && previous != "." {
            break;
        }
        previous = token;
    }
    if !tokens.next()?.eq_ignore_ascii_case("OF") {
        return None;
    }
    let mut columns = Vec::new();
    loop {
        let name = tokens.next()?;
        let name = match name.chars().next()? {
            quote @ ('`' | '"') => name[1..name.len() - 1].replace(&format!("{quote}{quote}"), &quote.to_string()),
            _ => name.to_owned(),
        };
        columns.push(quote_ident(&name, Dialect::Mariadb));
        if tokens.next()? != "," {
            return Some(columns.join(", "));
        }
    }
}

/// The names, keywords and symbols of a trigger header, as the server reads them; names keep their quotes.
///
/// sqlparser cannot be used: it splits unquoted names such as `2e` and `0x1g`, which the server
/// reads whole, and it does not read executable comments and line comments as the server does.
struct Tokens<'a> {
    sql: &'a str,
    /// The server version, which decides the executable comments that run.
    version: u32,
    /// Inside an executable comment, whose text is code up to its `*/`.
    executable: bool,
}

impl Tokens<'_> {
    /// Skips spaces and comments; `None` at a comment without its end.
    fn skip(&mut self) -> Option<()> {
        loop {
            self.sql = self.sql.trim_ascii_start();
            let bytes = self.sql.as_bytes();
            if self.executable && self.sql.starts_with("*/") {
                self.executable = false;
                self.sql = &self.sql[2..];
            } else if bytes.first() == Some(&b'#')
                // The server starts a `--` comment only at an ASCII space or control character.
                || (self.sql.starts_with("--") && bytes.get(2).is_none_or(|c| c.is_ascii_whitespace() || c.is_ascii_control()))
            {
                // The server ends a line comment at a NUL byte too.
                self.sql = &self.sql[self.sql.find(['\n', '\0']).unwrap_or(self.sql.len())..];
            } else if let Some(rest) = self.sql.strip_prefix("/*!").or_else(|| self.sql.strip_prefix("/*M!")) {
                let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                let digits = match digits {
                    6.. => 6,
                    5 => 5,
                    _ => 0,
                };
                let runs = rest[..digits]
                    .parse()
                    .map_or(true, |version: u32| version <= self.version);
                if runs {
                    self.executable = true;
                    self.sql = &rest[digits..];
                } else {
                    self.sql = rest.split_once("*/")?.1;
                }
            } else if let Some(rest) = self.sql.strip_prefix("/*") {
                self.sql = rest.split_once("*/")?.1;
            } else {
                return Some(());
            }
        }
    }
}

impl<'a> Iterator for Tokens<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        self.skip()?;
        let sql = self.sql;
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
        self.sql = rest;
        Some(token)
    }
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
            assert_eq!(update_columns(statement, 110_800).as_deref(), expected, "{statement}");
        }
    }

    #[test]
    fn update_columns_reads_comments_as_the_server_does() {
        for (statement, version, expected) in [
            // The server runs an executable comment up to its version.
            (
                "CREATE TRIGGER t BEFORE UPDATE OF a /*!, b */ ON x",
                110_800,
                Some("`a`, `b`"),
            ),
            (
                "CREATE TRIGGER t BEFORE UPDATE OF a /*M!110800 , b */ ON x",
                110_800,
                Some("`a`, `b`"),
            ),
            (
                "CREATE TRIGGER t BEFORE UPDATE OF a /*M!110801 , b */ ON x",
                110_800,
                Some("`a`"),
            ),
            (
                "CREATE TRIGGER t BEFORE UPDATE OF a /*!50003 , `*/` */ ON x",
                110_800,
                Some("`a`, `*/`"),
            ),
            (
                "/*!50003 CREATE*/ /*!50017 DEFINER=`root`@`%`*/ /*!50003 TRIGGER t BEFORE UPDATE OF a ON x */",
                110_800,
                Some("`a`"),
            ),
            (
                "CREATE TRIGGER t BEFORE /*!120000 INSERT OR */ UPDATE OF a ON x",
                110_800,
                Some("`a`"),
            ),
            // `--` starts a comment only before an ASCII space or control character.
            (
                "CREATE TRIGGER t BEFORE UPDATE OF a --\tb\n, c ON x",
                110_800,
                Some("`a`, `c`"),
            ),
            (
                "CREATE TRIGGER t BEFORE UPDATE OF a, b--c ON x",
                110_800,
                Some("`a`, `b`"),
            ),
            ("CREATE TRIGGER t BEFORE UPDATE OF a /* , b ON x", 110_800, None),
        ] {
            assert_eq!(update_columns(statement, version).as_deref(), expected, "{statement}");
        }
    }

    #[test]
    fn version_id_reads_the_leading_numbers() {
        assert_eq!(version_id("11.8.10-MariaDB-ubu2404"), 110_810);
        assert_eq!(version_id("12.3.4-MariaDB"), 120_304);
    }

    #[test]
    fn split_events_ignores_look_alikes_in_names() {
        let definition = "CREATE DEFINER=`x TRIGGER ``t`` BEFORE UPDATE ON `@`%` TRIGGER `t` AFTER DELETE ON `u`";
        let (_, events, tail) = split_events("t", definition).expect("splits");
        assert_eq!((events, tail), ("AFTER DELETE", " ON `u`"));
    }
}
