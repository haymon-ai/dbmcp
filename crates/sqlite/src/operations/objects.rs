//! Logic of the `objects` tool.

use dbmcp_server::listing;
use dbmcp_server::types::names_only;

use crate::SqliteBackend;
use crate::error::ToolError;
use crate::queries;
use crate::types::{ListObjectsResponse, ObjectKind, ObjectsRequest};

impl SqliteBackend {
    /// Lists one page of database objects of the requested kind.
    ///
    /// # Errors
    ///
    /// Returns a [`ToolError::Mcp`] when `kind: view` gets `search`
    /// or `detail: full`, and [`ToolError::Sql`] if the
    /// underlying query fails.
    pub async fn objects(
        &self,
        ObjectsRequest {
            kind,
            search,
            detail,
            cursor,
        }: ObjectsRequest,
    ) -> Result<ListObjectsResponse, ToolError> {
        let page_size = self.config.page_size;
        let search = search.as_deref();
        match kind {
            ObjectKind::Table => {
                listing::list_objects(
                    cursor,
                    page_size,
                    detail,
                    async |page| queries::tables::names(&self.connection, page, search).await,
                    async |page| queries::tables::details(&self.connection, page, search).await,
                )
                .await
            }
            ObjectKind::View => {
                names_only("view", search, detail)?;
                listing::paginate(cursor, page_size, async |page| {
                    queries::views::names(&self.connection, page).await
                })
                .await
                .map(|(names, next_cursor)| ListObjectsResponse::brief(names, next_cursor))
            }
            ObjectKind::Trigger => {
                listing::list_objects(
                    cursor,
                    page_size,
                    detail,
                    async |page| queries::triggers::names(&self.connection, page, search).await,
                    async |page| queries::triggers::details(&self.connection, page, search).await,
                )
                .await
            }
        }
        .map_err(Into::into)
    }
}
