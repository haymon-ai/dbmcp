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
        "DBMCP_SOURCE_BACKEND": "mysql",
        "DBMCP_SOURCE_USER": "root"
      }
    }
  }
}
```

## Telemetry

Telemetry is off by default: dbmcp sends nothing unless you turn it on. If you'd like to help improve dbmcp, please consider setting `DBMCP_TELEMETRY_MODE=otlp`: it sends anonymous usage metrics (no SQL, no data, no identifiers) to the dbmcp maintainers. `DBMCP_TELEMETRY_MODE=log` shows what would be sent without sending it. See [Telemetry](https://dbmcp.haymon.ai/configuration/telemetry) for the full payload.

See the [documentation](https://dbmcp.haymon.ai/) for every setting and the [repository](https://github.com/haymon-ai/dbmcp) for source and issues.
