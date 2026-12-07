//! Shared MCP server wrapper and metadata.
//!
//! Provides the cloneable, generic [`Server`] consumed by the
//! stdio and HTTP transports. It advertises the shared server info and the
//! backend's [`Backend::instructions`].

use std::fmt;
use std::sync::Arc;

use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::tool::{Backend, ErrorContext};

/// Hardcoded product name matching the root binary crate.
const NAME: &str = "dbmcp";

/// The current version, derived from the workspace `Cargo.toml` at compile time.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Human-readable title for the MCP server.
const TITLE: &str = "dbmcp";

/// Website URL, derived from the workspace `Cargo.toml` at compile time.
const HOMEPAGE: &str = env!("CARGO_PKG_HOMEPAGE");

const DESCRIPTION: &str = "The privacy first MCP server for SQL databases.";

/// Cloneable MCP server over one backend `B`.
///
/// Clones share the backend's [`Arc`], and with it the connection pools.
pub struct Server<B> {
    backend: Arc<B>,
    error_context: Option<ErrorContext>,
}

impl<B> Clone for Server<B> {
    fn clone(&self) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
            error_context: self.error_context.clone(),
        }
    }
}

impl<B> fmt::Debug for Server<B> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server").finish_non_exhaustive()
    }
}

impl<B: Backend> Server<B> {
    /// Creates a new server from a backend.
    pub fn new(backend: B) -> Self {
        Self {
            backend: Arc::new(backend),
            error_context: None,
        }
    }

    /// Appends `context` to tool error messages it selects, before redaction.
    #[must_use]
    pub fn with_error_context(mut self, context: ErrorContext) -> Self {
        self.error_context = Some(context);
        self
    }

    /// Returns `true` when the default database answers a trivial query.
    pub async fn ping(&self) -> bool {
        self.backend.ping().await
    }

    /// Closes every live connection pool. Idempotent.
    pub async fn shutdown(&self) {
        self.backend.shutdown().await;
    }
}

impl<B: Backend> ServerHandler for Server<B> {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        let server_info = Implementation::new(NAME, VERSION)
            .with_title(TITLE)
            .with_description(DESCRIPTION)
            .with_website_url(HOMEPAGE);
        ServerConfig::new(capabilities)
            .with_server_info(server_info)
            .with_instructions(self.backend.instructions())
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if let Some(error_context) = &self.error_context {
            context.extensions.insert(error_context.clone());
        }
        self.backend
            .tool_router()
            .call(ToolCallContext::new(&*self.backend, request, context))
            .await
    }

    /// Lists the backend's tools without cache hints.
    ///
    /// The tool list depends on server config, so no hint is set: rmcp
    /// fills the conservative `ttlMs: 0` / `cacheScope: private`.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.backend.tool_router().list_all()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.backend.tool_router().get(name).cloned()
    }

    /// Logs the handshake, as rmcp's default does, and asks telemetry for an early export.
    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        tracing::info!("client initialized");
        dbmcp_telemetry::connected();
    }
}
