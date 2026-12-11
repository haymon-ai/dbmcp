Return the execution plan for a SQL query to diagnose performance. Use this tool instead of running EXPLAIN directly through `read` — it provides structured output via EXPLAIN QUERY PLAN.

<usecase>
Use when:
- A query runs slowly and you need to understand why
- Understanding how SQLite will scan tables and use indexes
- Deciding whether to add an index
</usecase>

<when_not_to_use>
- Running actual queries → use `read`, or `write` for data changes (not available in read-only mode)
- Checking table structure → use objects with `detail: "full"`
- PRAGMA statements are refused here; run the allowed PRAGMA reads through `read`
</when_not_to_use>

<examples>
✓ "Why is my SELECT on orders slow?" → explain(query="SELECT ...")
✓ "How will SQLite execute this join?" → `explain`
✗ "Run this SELECT" → use `read`
</examples>

<what_it_returns>
A JSON array of EXPLAIN QUERY PLAN rows showing how SQLite will scan tables, use indexes, and order operations.

Long string values are cut and end in `…[truncated, N chars total]`, and rows past the response size cap are dropped and counted in `rowsOmitted`; when either happens the response carries `truncated: true` and a `hint`.
</what_it_returns>