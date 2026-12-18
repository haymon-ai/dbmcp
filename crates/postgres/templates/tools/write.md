Run one SQL statement that changes data or schema (INSERT, UPDATE, DELETE, CREATE, ALTER, DROP) and return the affected count.

For SELECT or SHOW use `<%= prefix %>read`. For plans use `<%= prefix %>explain`.

Limits:
- One statement per call.
<% if mode.rules { %>- Column rules are active: the server refuses a statement it cannot prove safe for ruled columns, among them <% if !mode.pinned { %>CREATE DATABASE, DROP DATABASE and <% } %>DROP … CASCADE.
<% } %>
Results: `rowsAffected`, and the rows of a RETURNING clause. There is no `lastInsertId`: add `RETURNING id` to get generated keys. No follow-up SELECT is needed to confirm the write. When `truncated` is true, follow `hint`.
