//! Maps a configured backend to its SQL dialect, and a dialect to its parser.

use dbmcp_sql_lineage::Dialect;
use dbmcp_types::database;
use sqlparser::dialect::{MySqlDialect, PostgreSqlDialect, SQLiteDialect};

/// Returns the SQL dialect `backend` speaks.
#[must_use]
pub fn dialect(backend: database::Backend) -> Dialect {
    match backend {
        database::Backend::Mysql => Dialect::Mysql,
        database::Backend::Mariadb => Dialect::Mariadb,
        database::Backend::Postgres => Dialect::Postgres,
        database::Backend::Sqlite => Dialect::Sqlite,
    }
}

/// Returns the sqlparser dialect that reads `dialect`.
pub(crate) fn parser(dialect: Dialect) -> &'static dyn sqlparser::dialect::Dialect {
    match dialect {
        Dialect::Postgres => &PostgreSqlDialect {},
        Dialect::Mysql | Dialect::Mariadb => &MySqlDialect {},
        Dialect::Sqlite => &SQLiteDialect {},
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialect_maps_every_backend() {
        assert_eq!(dialect(database::Backend::Mysql), Dialect::Mysql);
        assert_eq!(dialect(database::Backend::Mariadb), Dialect::Mariadb);
        assert_eq!(dialect(database::Backend::Postgres), Dialect::Postgres);
        assert_eq!(dialect(database::Backend::Sqlite), Dialect::Sqlite);
    }
}
