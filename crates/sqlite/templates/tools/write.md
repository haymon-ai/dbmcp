Run one SQL statement that changes data or schema (INSERT, UPDATE, DELETE, CREATE, ALTER, DROP) and return the affected count.

For SELECT or PRAGMA reads use `<%= prefix %>read`. For plans use `<%= prefix %>explain`.

Limits:
- One statement per call.
<% if mode.rules { %>- Column rules are active: the server refuses a statement it cannot prove safe for ruled columns.
<% } %>
Results: `rowsAffected`, `lastInsertId` (the rowid of the last row an INSERT or REPLACE added), and the rows of a RETURNING clause; use RETURNING for WITHOUT ROWID tables and upserts. No follow-up SELECT is needed to confirm the write. When `truncated` is true, follow `hint`.
