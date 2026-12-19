Run one SQL statement that changes data or schema (INSERT, UPDATE, DELETE, CREATE, ALTER, DROP) and return the affected count.

For SELECT or SHOW use `<%= prefix %>read`. For plans use `<%= prefix %>explain`.

Limits:
- One statement per call.
- USE is refused<% if !mode.pinned { %>; pass `database` instead<% } %>.
<% if mode.rules { %>- Column rules are active: the server refuses a statement it cannot prove safe for ruled columns, among them <% if !mode.pinned { %>CREATE DATABASE, DROP DATABASE and <% } %>DROP … CASCADE.
<% } %>
Results: `rowsAffected` (UPDATE counts matched rows, changed or not; RETURNING counts the returned rows, so a REPLACE that replaced a row counts 1, not 2), `lastInsertId` for an AUTO_INCREMENT insert (the first id of a multi-row insert; absent with RETURNING), and the rows of a RETURNING clause on MariaDB. No follow-up SELECT is needed to confirm the write. When `truncated` is true, follow `hint`.
