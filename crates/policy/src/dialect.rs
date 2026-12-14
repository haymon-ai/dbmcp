//! Maps a configured backend to its SQL dialect.

use dbmcp_sql_lineage::Dialect;
use dbmcp_types::database;

/// Returns the SQL dialect `backend` speaks.
#[must_use]
pub(crate) fn dialect(backend: database::Backend) -> Dialect {
    match backend {
        database::Backend::Mysql => Dialect::Mysql,
        database::Backend::Mariadb => Dialect::Mariadb,
        database::Backend::Postgres => Dialect::Postgres,
        database::Backend::Sqlite => Dialect::Sqlite,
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
