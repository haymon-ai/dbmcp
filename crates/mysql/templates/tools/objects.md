List the tables, views, triggers, functions or procedures<% if !mode.pinned { %>, or the databases on the server<% } %>: names, or full metadata keyed by name. Call this before writing SQL, instead of querying the catalog with `<%= prefix %>read`.

Examples:
- <%= prefix %>objects() → table names
- <%= prefix %>objects(search="orders", detail="full") → columns, keys, indexes
- <%= prefix %>objects(kind="trigger") → trigger names
<% if !mode.pinned { %>- <%= prefix %>objects(kind="database") → databases on the server
<% } %>
Metadata per kind with detail="full":
- table: `schema`, `kind`, `owner`, `comment`, `columns`, `constraints`, `indexes`, `triggers`.
- view: `schema`, `definer`, `security`, `checkOption`, `updatable`, `characterSetClient`, `collationConnection`, `definition` (the SELECT body).
- trigger: `schema`, `table`, `timing`, `events`, `activationLevel`, `definition`, `sqlMode`, `characterSetClient`, `collationConnection`, `databaseCollation`.
- function: `schema`, `language`, `arguments`, `returnType`, `deterministic`, `sqlDataAccess`, `security`, `definer`, `description`, `definition`, `sqlMode`, `characterSetClient`, `collationConnection`, `databaseCollation`.
- procedure: `schema`, `language`, `arguments`, `deterministic`, `sqlDataAccess`, `security`, `definer`, `description`, `definition`, `sqlMode`, `characterSetClient`, `collationConnection`, `databaseCollation`.
- database: names only<% if mode.pinned { %>, and only the pinned one; `search` and `detail` are rejected<% } else { %>; `search`, `detail` and `database` are rejected<% } %>.

For several pages, keep kind, search and detail the same.
