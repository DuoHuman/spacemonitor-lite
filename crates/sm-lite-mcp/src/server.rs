//! The MCP layer: tool definitions over [`crate::tools`]. Every tool is read-only. Blocking
//! work runs on tokio's blocking pool so the server stays responsive.

use std::sync::Arc;

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResult, ContentBlock, Implementation, ServerCapabilities, ServerConfig};
use rmcp::{schemars, tool, tool_handler, tool_router, ErrorData as McpError, ServerHandler};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::tools::{self, State};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SearchArgs {
    /// Everything-like query: `*.apk`, `ext:log size:>100mb`, `!tmp`, `a|b`, `path:proj`, `age:<7d`, `file:`, `folder:`, `regex:`.
    pub query: String,
    /// Fuzzy mode: letters in order with gaps (rlsapk finds release-app.apk).
    pub fuzzy: Option<bool>,
    /// Max results (default 50, max 200).
    pub limit: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct LargestArgs {
    /// Folder depth 1..6 (default 2).
    pub depth: Option<u64>,
    pub limit: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct FolderArgs {
    /// Absolute path of a folder inside the target.
    pub path: String,
    /// Largest children listed (default 20).
    pub limit: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct DupesArgs {
    /// Ignore files smaller than this many MB (default 10).
    pub min_mb: Option<u64>,
    /// Stop after reading this many GB of file content (default 2).
    pub budget_gb: Option<f64>,
    /// Groups listed (default 20).
    pub limit: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ProcArgs {
    /// memory (default) or cpu.
    pub by: Option<String>,
    pub limit: Option<u64>,
}

#[derive(Clone)]
pub struct Lite {
    state: Arc<State>,
    tool_router: ToolRouter<Lite>,
}

async fn run(state: Arc<State>, f: impl FnOnce(&State) -> anyhow::Result<Value> + Send + 'static) -> Result<CallToolResult, McpError> {
    let r = tokio::task::spawn_blocking(move || f(&state)).await.map_err(|e| McpError::internal_error(e.to_string(), None))?;
    Ok(match r {
        Ok(v) => CallToolResult::success(vec![ContentBlock::json(v)?]),
        Err(e) => CallToolResult::error(vec![ContentBlock::text(format!("{e:#}"))]),
    })
}

#[tool_router]
impl Lite {
    pub fn new(state: Arc<State>) -> Self {
        Self { state, tool_router: Self::tool_router() }
    }

    #[tool(description = "Target, administrator rights, index state (or build progress) and its age, the drive's size and free space.", annotations(read_only_hint = true, open_world_hint = false))]
    async fn status(&self) -> Result<CallToolResult, McpError> {
        run(self.state.clone(), tools::status).await
    }

    #[tool(description = "Largest folders of the target down to a depth.", annotations(read_only_hint = true, open_world_hint = false))]
    async fn largest_dirs(&self, Parameters(a): Parameters<LargestArgs>) -> Result<CallToolResult, McpError> {
        run(self.state.clone(), move |s| tools::largest_dirs(s, &json!({"depth": a.depth, "limit": a.limit}))).await
    }

    #[tool(description = "One folder: total size, number of files and folders, its largest children, its newest change.", annotations(read_only_hint = true, open_world_hint = false))]
    async fn folder_summary(&self, Parameters(a): Parameters<FolderArgs>) -> Result<CallToolResult, McpError> {
        run(self.state.clone(), move |s| tools::folder_summary(s, &json!({"path": a.path, "limit": a.limit}))).await
    }

    #[tool(description = "Search file and folder names in the target's index (Everything-like syntax or fuzzy). Returns paths, sizes, last change; never file contents.", annotations(read_only_hint = true, open_world_hint = false))]
    async fn search_files(&self, Parameters(a): Parameters<SearchArgs>) -> Result<CallToolResult, McpError> {
        run(self.state.clone(), move |s| tools::search_files(s, &json!({"query": a.query, "fuzzy": a.fuzzy, "limit": a.limit}))).await
    }

    #[tool(description = "Identical files in the target: same size, then the same content (reads files up to a byte budget). Cloud placeholders are never read; hard links are not duplicates. Deletes nothing.", annotations(read_only_hint = true, open_world_hint = false))]
    async fn find_duplicates(&self, Parameters(a): Parameters<DupesArgs>) -> Result<CallToolResult, McpError> {
        run(self.state.clone(), move |s| tools::find_duplicates(s, &json!({"min_mb": a.min_mb, "budget_gb": a.budget_gb, "limit": a.limit}))).await
    }

    #[tool(description = "Running programs (their processes summed) by memory or CPU over one second. Read only; command lines are not read; nothing is stopped.", annotations(read_only_hint = true, open_world_hint = false))]
    async fn top_processes(&self, Parameters(a): Parameters<ProcArgs>) -> Result<CallToolResult, McpError> {
        run(self.state.clone(), move |_| tools::top_processes(&json!({"by": a.by, "limit": a.limit}))).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Lite {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("spacemonitor-lite", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "SpaceMonitor Lite: where the space on a drive or in a folder is, file search by name, duplicate files and running programs. All tools are read-only and return paths and sizes, never file contents. Never delete anything yourself: show the user what you found and let them decide. Check status first: the index may come from a snapshot of some minutes ago (age_s).",
            )
    }
}
