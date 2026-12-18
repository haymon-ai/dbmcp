Return the plan of one SQL statement (EXPLAIN QUERY PLAN): how SQLite will scan tables, use indexes and order operations. Use it to find out why a query is slow or whether an index would help.

Use this instead of running EXPLAIN through `<%= prefix %>read`. To run a query use `<%= prefix %>read`<% if !mode.readonly { %>; to change data use `<%= prefix %>write`<% } %>. To see a table's columns and indexes use `<%= prefix %>objects`.

Limits:
- One statement per call.
- PRAGMA is refused here; run PRAGMA reads through `<%= prefix %>read`.
<% if mode.rules { %>- Some columns have privacy rules. The server refuses a statement it cannot prove safe for them.
<% } %>
Results: one row per plan step. When `truncated` is true, follow `hint`.
