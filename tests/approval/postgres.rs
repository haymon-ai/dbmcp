//! `PostgreSQL` approval tests.
//!
//! Captures MCP tool schemas and server info as golden files using `insta`.

mod common;

common::server_backend_tests!(dbmcp_postgres::PostgresSource, dbmcp_types::database::Backend::Postgres);
