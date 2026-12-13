## Workflow

1. Call `objects` to discover tables, views, and triggers before writing SQL.
2. Use `read` for read-only SQL (SELECT).
<% if !mode.read_only() { %>3. Use `write` for data and schema changes (INSERT, UPDATE, DELETE, CREATE, ALTER, DROP).
<% } %><% if mode.read_only() { %>3<% } else { %>4<% } %>. Use `explain` to analyze query execution plans and diagnose slow queries.

## Constraints

<% if mode.read_only() { %>- The server runs in read-only mode. Data and schema changes are not possible.
<% } %>- Multi-statement queries are not supported. Send one statement per request.
