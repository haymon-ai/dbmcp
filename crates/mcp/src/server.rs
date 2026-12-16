//! Shared MCP server wrapper and metadata.
//!
//! Provides the cloneable, generic [`Server`] consumed by the
//! stdio and HTTP transports. It advertises the caller's server info and the
//! source's [`Features::instructions`] and routes calls to its [`Features::tools`].

use std::fmt;
use std::sync::Arc;

use rmcp::handler::server::tool::ToolCallContext;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult, PaginatedRequestParams,
    ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::{ErrorData, RoleServer, ServerHandler};

use crate::tool::{ErrorContext, Features, ToolManager};

/// Cloneable MCP server over one source `S`.
///
/// Clones share the source's [`Arc`], and with it the connection pools.
pub struct Server<S> {
    name: &'static str,
    version: &'static str,
    description: &'static str,
    homepage: &'static str,
    source: Arc<S>,
    tools: Arc<ToolManager<S>>,
    instructions: Arc<str>,
    error_context: Option<ErrorContext>,
}

impl<S> Clone for Server<S> {
    fn clone(&self) -> Self {
        Self {
            name: self.name,
            version: self.version,
            description: self.description,
            homepage: self.homepage,
            source: Arc::clone(&self.source),
            tools: Arc::clone(&self.tools),
            instructions: Arc::clone(&self.instructions),
            error_context: self.error_context.clone(),
        }
    }
}

impl<S> fmt::Debug for Server<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Server").finish_non_exhaustive()
    }
}

impl<S: Features> Server<S> {
    /// Builds `source`'s tools and instructions once; clones share them.
    ///
    /// `name`, `version`, `description` and `homepage` are what the server
    /// advertises as `serverInfo` at the handshake.
    pub fn new(
        name: &'static str,
        version: &'static str,
        description: &'static str,
        homepage: &'static str,
        source: S,
    ) -> Self {
        Self {
            name,
            version,
            description,
            homepage,
            tools: Arc::new(source.tools()),
            instructions: source.instructions().into(),
            source: Arc::new(source),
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
        self.source.ping().await
    }

    /// Closes every live connection pool. Idempotent.
    pub async fn shutdown(&self) {
        self.source.shutdown().await;
    }
}

impl<S: Features> ServerHandler for Server<S> {
    fn get_info(&self) -> ServerConfig {
        let capabilities = ServerCapabilities::builder().enable_tools().build();
        let server_info = Implementation::new(self.name, self.version)
            .with_description(self.description)
            .with_website_url(self.homepage);
        ServerConfig::new(capabilities)
            .with_server_info(server_info)
            .with_instructions(&*self.instructions)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        mut context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        if let Some(error_context) = &self.error_context {
            context.extensions.insert(error_context.clone());
        }
        self.tools
            .0
            .call(ToolCallContext::new(&*self.source, request, context))
            .await
    }

    /// Lists the source's tools without cache hints.
    ///
    /// The tool list depends on server config, so no hint is set: rmcp
    /// fills the conservative `ttlMs: 0` / `cacheScope: private`.
    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.tools.list_all()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tools.get(name).cloned()
    }

    /// Logs the handshake, as rmcp's default does, and asks telemetry for an early export.
    async fn on_initialized(&self, _context: NotificationContext<RoleServer>) {
        tracing::info!("client initialized");
        dbmcp_telemetry::connected();
    }
}
