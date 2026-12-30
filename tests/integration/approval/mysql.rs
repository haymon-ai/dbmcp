//! `MySQL` approval tests.

use super::common;

common::server_backend_tests!(dbmcp_mysql::MysqlSource, dbmcp_types::database::Backend::Mysql);
