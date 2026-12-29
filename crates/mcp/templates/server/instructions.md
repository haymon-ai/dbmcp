SQL databases, one set of tools per source. Each tool name starts with its source id: `<%- mounts[0].id.tool_prefix() %>read` runs `read` on `<%- mounts[0].id.as_str() %>`. Pick the source the question is about; dialect and mode differ per source.

- Call the source's `objects` tool (`<%- mounts[0].id.tool_prefix() %>objects`) before you write SQL. Do not guess table or column names.
<% if mounts.iter().any(|route| route.source.mode().readonly) { %>- A read-only source refuses every data or schema change. Tell the user; do not look for a way around it.
<% } %><% if mounts.iter().any(|route| !route.source.mode().pinned) { %>- On a server source, tools use the active database. Pass `database` to target another.
<% } %><% if mounts.iter().any(|route| route.source.mode().masking) { %>- Some values come back masked. A masked value is final. Do not try to recover it with another query.
<% } %>
Sources:<% for route in mounts { let mode = route.source.mode(); %>
- `<%- route.id.as_str() %>`: <%- route.source.backend() %> <% if mode.pinned { %>database<% } else { %>server<% } %><% if mode.readonly { %>, read-only<% } %><% if mode.masking { %>, values masked<% } %>.<% } %>