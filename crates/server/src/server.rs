//! Shared MCP server wrapper and metadata.
//!
//! Provides the cloneable, generic [`Server`] consumed by the
//! stdio and HTTP transports, plus [`server_info`] used by per-backend
//! [`ToolHandler::get_info`] implementations.

use std::fmt;
use std::sync::Arc;

use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::tool::{ErrorContext, ToolHandler};

/// Hardcoded product name matching the root binary crate.
const NAME: &str = "dbmcp";

/// The current version, derived from the workspace `Cargo.toml` at compile time.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Human-readable title for the MCP server.
const TITLE: &str = "dbmcp";

/// Website URL, derived from the workspace `Cargo.toml` at compile time.
const HOMEPAGE: &str = env!("CARGO_PKG_HOMEPAGE");

/// Cloneable MCP server over one backend handler `H`.
///
/// Clones share the handler's [`Arc`], and with it the connection pools.
pub struct Server<H> {
    handler: Arc<H>,
    error_context: Option<ErrorContext>,
}

impl<H> Clone for Server<H> {
    fn clone(&self) -> Self {
        Self {
            handler: Arc::clone(&self.handler),
            error_context: self.error_context.clone(),
        }
    }
}

impl<H> fmt::Debug for Server<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server").finish_non_exhaustive()
    }
}

impl<H: ToolHandler> Server<H> {
    /// Creates a new server from a backend handler.
    pub fn new(handler: H) -> Self {
        Self {
            handler: Arc::new(handler),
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
        self.handler.ping().await
    }

    /// Closes every live connection pool. Idempotent.
    pub async fn shutdown(&self) {
        self.handler.shutdown().await;
    }
}

impl<H: ToolHandler> ServerHandler for Server<H> {
    fn get_info(&self) -> ServerConfig {
        self.handler.get_info()
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if let Some(error_context) = &self.error_context {
            context.extensions.insert(error_context.clone());
        }
        self.handler
            .tool_router()
            .call(ToolCallContext::new(&*self.handler, request, context))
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
        Ok(ListToolsResult::with_all_items(self.handler.tool_router().list_all()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.handler.tool_router().get(name).cloned()
    }

    /// Logs the handshake, as rmcp's default does, and asks telemetry for an early export.
    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        tracing::info!("client initialized");
        dbmcp_telemetry::connected();
    }
}

/// Returns the shared [`ServerConfig`] for all server implementations.
///
/// Builds base [`Implementation`] metadata (name, version, title, URL).
/// Backend handlers extend this with a backend-specific description
/// and instructions via the public fields on [`ServerConfig`].
#[must_use]
pub fn server_info() -> ServerConfig {
    let capabilities = ServerCapabilities::builder().enable_tools().build();

    let server_info = Implementation::new(NAME, VERSION)
        .with_title(TITLE)
        .with_website_url(HOMEPAGE);

    ServerConfig::new(capabilities).with_server_info(server_info)
}
