//! Maps a configured backend to its SQL dialect.

use dbmcp_sql_lineage::Dialect;
use dbmcp_types::source;

/// Returns the SQL dialect `backend` speaks.
#[must_use]
pub(crate) fn dialect(backend: source::Backend) -> Dialect {
    match backend {
        source::Backend::Mysql => Dialect::Mysql,
        source::Backend::Mariadb => Dialect::Mariadb,
        source::Backend::Postgres => Dialect::Postgres,
        source::Backend::Sqlite => Dialect::Sqlite,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialect_maps_every_backend() {
        assert_eq!(dialect(source::Backend::Mysql), Dialect::Mysql);
        assert_eq!(dialect(source::Backend::Mariadb), Dialect::Mariadb);
        assert_eq!(dialect(source::Backend::Postgres), Dialect::Postgres);
        assert_eq!(dialect(source::Backend::Sqlite), Dialect::Sqlite);
    }
}
