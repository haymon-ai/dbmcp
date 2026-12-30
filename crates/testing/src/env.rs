//! Settings that `./tests/run.sh` and CI give the database tests.

/// The value of the environment variable `name`.
///
/// # Panics
///
/// When `name` is not set.
#[must_use]
pub fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set (run via ./tests/run.sh)"))
}

/// The port in the environment variable `name`.
///
/// # Panics
///
/// When `name` is not set or holds no port.
#[must_use]
pub fn port(name: &str) -> u16 {
    var(name).parse().unwrap_or_else(|_| panic!("{name} must be a port"))
}

/// Host and port of the seeded database, from `DBMCP_DB_HOST` and `DBMCP_DB_PORT`.
///
/// # Panics
///
/// When either variable is not set, or the port is not a port.
#[must_use]
pub fn seeded() -> (String, u16) {
    (var("DBMCP_DB_HOST"), port("DBMCP_DB_PORT"))
}
