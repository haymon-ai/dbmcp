//! Logic of the `objects` tool.

use dbmcp_mcp::validate::names_only;
use dbmcp_source::listing;

use crate::SqliteSource;
use crate::queries;
use dbmcp_backend::ToolError;
use dbmcp_source::types::ListObjectsResponse;

use crate::types::{ObjectKind, ObjectsRequest};

impl SqliteSource {
    /// Lists one page of database objects of the requested kind.
    ///
    /// # Errors
    ///
    /// Returns a [`ToolError::Mcp`] when `kind: view` gets `search`
    /// or `detail: full`, and [`ToolError::Statement`] if the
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
                listing::objects(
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
                listing::names(cursor, page_size, async |page| {
                    queries::views::names(&self.connection, page).await
                })
                .await
            }
            ObjectKind::Trigger => {
                listing::objects(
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
