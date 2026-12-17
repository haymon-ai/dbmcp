//! Logic of the `objects` tool.

use dbmcp_mcp::validate::names_only;
use dbmcp_source::listing;
use rmcp::model::ErrorData;

use crate::PostgresSource;
use crate::error::ToolError;
use crate::queries;
use dbmcp_source::types::ListObjectsResponse;

use crate::types::{ObjectKind, ObjectsRequest};

impl PostgresSource {
    /// Lists one page of database objects of the requested kind.
    ///
    /// # Errors
    ///
    /// Returns a [`ToolError::Mcp`] when `kind: database` gets `search`,
    /// `detail: full`, or `database`, and [`ToolError::Statement`] if `database` is
    /// invalid or the underlying query fails.
    pub async fn objects(
        &self,
        ObjectsRequest {
            kind,
            search,
            detail,
            cursor,
        }: ObjectsRequest,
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
            ObjectKind::Database => {
                names_only("database", search, detail)?;
                if database.is_some() {
                    return Err(ErrorData::invalid_params(
                        "kind `database` lists every database on the server: omit `database`",
                        None,
                    )
                    .into());
                }
                let pinned = self.config.database.as_deref();
                listing::names(cursor, page_size, async |page| {
                    queries::databases::names(&self.connection, page, pinned).await
                })
                .await
            }
        }
        .map_err(Into::into)
    }
}
