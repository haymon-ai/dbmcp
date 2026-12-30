//! `PostgreSQL` approval tests.

use super::common;

common::server_backend_tests!(dbmcp_postgres::PostgresSource, dbmcp_types::database::Backend::Postgres);
