A MySQL or MariaDB <% if mode.pinned { %>database<% } else { %>server<% } %>. Use these tools for questions about its data and schema<% if !mode.readonly { %>, and to change them<% } %>.

- Call `objects` before you write SQL. Do not guess table or column names.
<% if !mode.pinned { %>- Tools use the active database. Pass `database` to target another.
<% } %><% if mode.readonly { %>- This server is read-only. It refuses every data or schema change. Tell the user; do not look for a way around it.
<% } %><% if mode.masking { %>- Some values come back masked. A masked value is final. Do not try to recover it with another query.
<% } %>
