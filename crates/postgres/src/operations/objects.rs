//! Logic of the `objects` tool.

use dbmcp_server::listing;

use crate::PostgresBackend;
use crate::error::ToolError;
use crate::queries;
use crate::types::{ListObjectsResponse, ObjectKind, PinnedObjectsRequest};

impl PostgresBackend {
    /// Lists one page of database objects of the requested kind.
    ///
    /// # Errors
    ///
    /// Returns [`ToolError::Sql`] if `database` is invalid or the underlying
    /// query fails.
    pub async fn objects(
        &self,
        PinnedObjectsRequest {
            kind,
            search,
            detail,
            cursor,
        }: PinnedObjectsRequest,
        database: Option<String>,
    ) -> Result<ListObjectsResponse, ToolError> {
        let database = database.as_deref();
        let page_size = self.config.page_size;
        let search = search.as_deref();
        match kind {
            ObjectKind::Table => {
                listing::objects(
                    cursor,
                    page_size,
                    detail,
                    async |page| queries::tables::names(&self.connection, page, search, database).await,
                    async |page| queries::tables::details(&self.connection, page, search, database).await,
                )
                .await
            }
            ObjectKind::View => {
                listing::objects(
                    cursor,
                    page_size,
                    detail,
                    async |page| queries::views::names(&self.connection, page, search, database).await,
                    async |page| queries::views::details(&self.connection, page, search, database).await,
                )
                .await
            }
            ObjectKind::MaterializedView => {
                listing::objects(
                    cursor,
                    page_size,
                    detail,
                    async |page| queries::materialized_views::names(&self.connection, page, search, database).await,
                    async |page| queries::materialized_views::details(&self.connection, page, search, database).await,
                )
                .await
            }
            ObjectKind::Trigger => {
                listing::objects(
                    cursor,
                    page_size,
                    detail,
                    async |page| queries::triggers::names(&self.connection, page, search, database).await,
                    async |page| queries::triggers::details(&self.connection, page, search, database).await,
                )
                .await
            }
            ObjectKind::Function => {
                listing::objects(
                    cursor,
                    page_size,
                    detail,
                    async |page| queries::functions::names(&self.connection, page, search, database).await,
                    async |page| queries::functions::details(&self.connection, page, search, database).await,
                )
                .await
            }
            ObjectKind::Procedure => {
                listing::objects(
                    cursor,
                    page_size,
                    detail,
                    async |page| queries::procedures::names(&self.connection, page, search, database).await,
                    async |page| queries::procedures::details(&self.connection, page, search, database).await,
                )
                .await
            }
        }
        .map_err(Into::into)
    }
}
