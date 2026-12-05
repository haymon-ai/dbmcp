//! Logic of the `objects` tool.

use dbmcp_server::listing;
use dbmcp_server::types::{names_only, unavailable_kind};
use rmcp::model::ErrorData;

use crate::PostgresHandler;
use crate::error::ToolError;
use crate::queries;
use crate::types::{ListObjectsResponse, ObjectKind, ObjectsRequest};

impl PostgresHandler {
    /// Lists one page of database objects of the requested kind.
    ///
    /// A blank `database` targets the active database.
    ///
    /// # Errors
    ///
    /// Returns a [`ToolError::Params`] when `kind: database` is asked
    /// for with a pinned database or gets `search`, `detail: full`, or
    /// `database`, and [`ToolError::Sql`] if
    /// `database` is invalid or the underlying query fails.
    pub async fn objects(
        &self,
        ObjectsRequest {
            kind,
            search,
            detail,
            cursor,
            database,
        }: ObjectsRequest,
    ) -> Result<ListObjectsResponse, ToolError> {
        let database = database.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let page_size = self.config.page_size;
        let search = search.as_deref();
        match kind {
            ObjectKind::Table => {
                listing::list_objects(
                    cursor,
                    page_size,
                    search,
                    detail,
                    async |page, pattern| queries::tables::names(&self.connection, page, pattern, database).await,
                    async |page, pattern| queries::tables::details(&self.connection, page, pattern, database).await,
                )
                .await
            }
            ObjectKind::View => {
                listing::list_objects(
                    cursor,
                    page_size,
                    search,
                    detail,
                    async |page, pattern| queries::views::names(&self.connection, page, pattern, database).await,
                    async |page, pattern| queries::views::details(&self.connection, page, pattern, database).await,
                )
                .await
            }
            ObjectKind::MaterializedView => {
                listing::list_objects(
                    cursor,
                    page_size,
                    search,
                    detail,
                    async |page, pattern| {
                        queries::materialized_views::names(&self.connection, page, pattern, database).await
                    },
                    async |page, pattern| {
                        queries::materialized_views::details(&self.connection, page, pattern, database).await
                    },
                )
                .await
            }
            ObjectKind::Trigger => {
                listing::list_objects(
                    cursor,
                    page_size,
                    search,
                    detail,
                    async |page, pattern| queries::triggers::names(&self.connection, page, pattern, database).await,
                    async |page, pattern| queries::triggers::details(&self.connection, page, pattern, database).await,
                )
                .await
            }
            ObjectKind::Function => {
                listing::list_objects(
                    cursor,
                    page_size,
                    search,
                    detail,
                    async |page, pattern| queries::functions::names(&self.connection, page, pattern, database).await,
                    async |page, pattern| queries::functions::details(&self.connection, page, pattern, database).await,
                )
                .await
            }
            ObjectKind::Procedure => {
                listing::list_objects(
                    cursor,
                    page_size,
                    search,
                    detail,
                    async |page, pattern| queries::procedures::names(&self.connection, page, pattern, database).await,
                    async |page, pattern| queries::procedures::details(&self.connection, page, pattern, database).await,
                )
                .await
            }
            ObjectKind::Database => {
                if self.config.name.is_some() {
                    return Err(unavailable_kind("database", "a database is pinned").into());
                }
                names_only("database", search, detail)?;
                if database.is_some() {
                    return Err(ErrorData::invalid_params(
                        "kind `database` lists every database on the server: omit `database`",
                        None,
                    )
                    .into());
                }
                // Server-wide catalog: the default pool lists every database.
                listing::paginate(cursor, page_size, async |page| {
                    queries::databases::names(&self.connection, page).await
                })
                .await
                .map(|(names, next_cursor)| ListObjectsResponse::brief(names, next_cursor))
            }
        }
        .map_err(Into::into)
    }
}
