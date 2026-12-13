## Workflow

1. Call `objects` to discover tables, views, materialized views, triggers, functions, <% if mode.pinned() { %>and procedures (in the `public` schema)<% } else { %>procedures (in the `public` schema), and databases<% } %> before writing SQL.
2. Use `read` for read-only SQL (SELECT, SHOW, EXPLAIN).
<% if !mode.read_only() { %>3. Use `write` for data and schema changes (INSERT, UPDATE, DELETE, CREATE, ALTER, DROP<% if !mode.pinned() { %>, CREATE DATABASE, DROP DATABASE<% } %>).
<% } %><% if mode.read_only() { %>3<% } else { %>4<% } %>. Use `explain` to analyze query execution plans and diagnose slow queries.
<% if !mode.pinned() { %>
Tools default to the active database; pass `database` to target another.
<% } %>
## Constraints

<% if mode.pinned() { %>- This server is scoped to a single configured database.
<% } %><% if mode.read_only() { %>- The server runs in read-only mode. Data and schema changes are not possible.
<% } else if !mode.pinned() { %>- While column rules (`privacy.rules`) exist, `write` refuses `CREATE DATABASE`, `DROP DATABASE`, and `DROP … CASCADE`.
<% } %>- Multi-statement queries are not supported. Send one statement per request.
