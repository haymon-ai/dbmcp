# @haymon-ai/dbmcp

The privacy first MCP server for SQL databases. Works with MySQL, MariaDB, PostgreSQL, and SQLite.

This package is a thin launcher: npm installs the prebuilt binary for your platform as an optional dependency (`@haymon-ai/dbmcp-<os>-<arch>`), and `dbmcp` runs it.

Supported platforms: Linux x64 and arm64 (glibc 2.34+ and libstdc++ from GCC 12+), macOS arm64, Windows x64.

## Usage

```json
{
  "mcpServers": {
    "dbmcp": {
      "command": "npx",
      "args": ["-y", "@haymon-ai/dbmcp"],
      "env": {
        "DBMCP_DB_BACKEND": "mysql",
        "DBMCP_DB_USER": "root"
      }
    }
  }
}
```

## Telemetry

dbmcp sends usage metrics (counts, durations, and one feature setting's state only; no SQL, no data, no identifiers) to a collector. Turn it off with `DO_NOT_TRACK=1` or `DBMCP_TELEMETRY_MODE=off`, in CI too. See [Telemetry](https://dbmcp.haymon.ai/telemetry) for the full payload.

See the [documentation](https://dbmcp.haymon.ai/) for every setting and the [repository](https://github.com/haymon-ai/dbmcp) for source and issues.
