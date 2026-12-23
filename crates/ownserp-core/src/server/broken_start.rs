use std::future::Future;
use std::sync::Arc;

use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::stdio;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler, ServiceExt};
use serde_json::Value;

use super::{APP_NAME, VERSION};
use crate::error::{Error, Result};
use crate::tools::specs::STATUS_TOOL;

/// Answers a client in place of a server whose own parts could not be built, so the fault is not a silent end.
#[derive(Clone)]
struct BrokenStart {
    error: Arc<Error>,
}

impl BrokenStart {
    fn instructions(&self) -> String {
        format!(
            "OwnSERP version {VERSION} could not start its tools: {}. Fix: {} Then reconnect ownserp (/mcp in Claude Code). Tell the user; nothing was sent or billed.",
            self.error.problem_text(),
            self.error.remedy()
        )
    }
}

impl ServerHandler for BrokenStart {
    fn get_info(&self) -> ServerConfig {
        let mut server_config =
            ServerConfig::new(ServerCapabilities::builder().enable_tools().build());
        server_config.server_info = Implementation::new(APP_NAME, VERSION).with_title("OwnSERP");
        server_config.instructions = Some(self.instructions());
        server_config
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<ListToolsResult, McpError> {
        let mut schema = serde_json::Map::new();
        schema.insert("type".to_owned(), Value::from("object"));
        let status = Tool::new(
            STATUS_TOOL,
            "Says why ownserp could not start its tools; free.",
            Arc::new(schema),
        );
        Ok(ListToolsResult::with_all_items(vec![status]))
    }

    async fn call_tool(
        &self,
        _request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> std::result::Result<CallToolResponse, McpError> {
        Ok(CallToolResult::structured_error(self.error.to_json()).into())
    }
}

pub(super) async fn serve(error: Error, stop: impl Future<Output = ()>) -> Result<()> {
    tracing::error!(%error, causes = ?error.causes(), "the server could not start its tools, and it tells every client why");
    let broken = BrokenStart {
        error: Arc::new(error),
    };
    let session = async {
        if let Ok(service) = broken.serve(stdio()).await {
            let _ = service.waiting().await;
        }
    };
    tokio::select! {
        () = session => {}
        () = stop => {}
    }
    Ok(())
}
