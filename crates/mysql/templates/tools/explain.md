Return the execution plan of one SQL statement as JSON (EXPLAIN FORMAT=JSON), to find out why a query is slow or whether an index would help.

Use this instead of running EXPLAIN through `<%= prefix %>read`. To run a query use `<%= prefix %>read`<% if !mode.readonly { %>; to change data use `<%= prefix %>write`<% } %>. To see a table's columns and indexes use `<%= prefix %>objects`.

Limits:
- One statement per call.
- `analyze` runs the statement, so it accepts read-only statements only. Without it, nothing runs: the plan comes from a read-only transaction.
<% if mode.rules { %>- Some columns have privacy rules. The server refuses a statement it cannot prove safe for them.
<% } %><% if let Some(timeout) = mode.timeout { %>- With `analyze`, the timeout covers running the statement. To measure a slow query, pass `timeout` in seconds: default <%- timeout.default %>, up to <%- timeout.max %>.
<% } %>
Results: plan rows with access methods, join types, row estimates and costs. When `truncated` is true, follow `hint`.
