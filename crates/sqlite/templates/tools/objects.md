List the tables, views or triggers: names, or full metadata keyed by name. Call this before writing SQL, instead of querying the catalog with `<%= prefix %>read`.

Examples:
- <%= prefix %>objects() → table names
- <%= prefix %>objects(search="orders", detail="full") → columns, keys, indexes
- <%= prefix %>objects(kind="trigger") → trigger names

Metadata per kind with detail="full":
- table: `schema`, `kind`, `owner`, `comment`, `columns`, `constraints`, `indexes`, `triggers`.
- view: names only; `search` and `detail` are rejected.
- trigger: `schema`, `table`, `definition` (the stored CREATE TRIGGER text).

For several pages, keep kind, search and detail the same.
