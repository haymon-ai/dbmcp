List the tables, views, materialized views, triggers, functions or procedures in the `public` schema<% if !mode.pinned { %>, or the databases on the server<% } %>: names, or full metadata keyed by name. Call this before writing SQL, instead of querying the catalog with `<%= prefix %>read`.

Examples:
- <%= prefix %>objects() → table names
- <%= prefix %>objects(search="orders", detail="full") → columns, keys, indexes
- <%= prefix %>objects(kind="trigger") → trigger names
<% if !mode.pinned { %>- <%= prefix %>objects(kind="database") → databases on the server
<% } %>
Metadata per kind with detail="full":
- table: `schema`, `kind`, `owner`, `comment`, `columns`, `constraints`, `indexes`, `triggers`.
- view: `schema`, `owner`, `description`, `definition` (the SELECT body).
- materialized_view: `schema`, `owner`, `description`, `definition`, `populated`, `indexed`.
- trigger: `schema`, `table`, `status`, `timing`, `events`, `activationLevel`, `functionName`, `definition`; internal triggers excluded.
- function: keyed by `name(arguments)`, one key per overload: `schema`, `name`, `language`, `arguments`, `returnType`, `volatility`, `strict`, `security`, `parallelSafety`, `owner`, `description`, `definition`.
- procedure: keyed by `name(arguments)`: `schema`, `name`, `language`, `arguments`, `security`, `owner`, `description`, `definition`.
- database: names only<% if mode.pinned { %>, and only the pinned one; `search` and `detail` are rejected<% } else { %>; `search`, `detail` and `database` are rejected<% } %>.

For several pages, keep kind, search and detail the same.
