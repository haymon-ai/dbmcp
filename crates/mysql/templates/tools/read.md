Run one read-only SQL statement (SELECT, SHOW, DESCRIBE) and return its rows.

Use for queries, aggregates, server variables and table structure. For query plans use `<%= prefix %>explain`; to find tables and columns use `<%= prefix %>objects`.<% if !mode.readonly { %> For INSERT, UPDATE, DELETE or DDL use `<%= prefix %>write`.<% } %>

Limits:
- One statement per call.
- USE is refused<% if !mode.pinned { %>; pass `database` instead<% } %>.
<% if mode.rules { %>- Some columns have privacy rules. The server refuses a statement it cannot prove safe for them; simplify the statement and retry.
<% } %>- On a timeout, check the plan with `<%= prefix %>explain`, filter on indexed columns, or reduce inner results before a join or aggregate.<% if let Some(timeout) = mode.timeout { %> For a query known to be slow, pass `timeout` in seconds: default <%- timeout.default %>, up to <%- timeout.max %>.<% } %>

Results: SELECT results come in pages. Pass `nextCursor` back as `cursor`. Order by a unique key so pages do not skip or repeat rows. Write a row limit as a literal `LIMIT n`. A long string ends in "…[truncated, N chars total]"; read the rest with SUBSTRING. When `truncated` is true, follow `hint`.
