//! `spacemonitor-lite-mcp`: SpaceMonitor Lite's MCP server over stdio, for AI agents.
//!
//! ```text
//! spacemonitor-lite-mcp --target <folder | D:> [--log-dir <dir>]
//! spacemonitor-lite-mcp query <tool> ['<json args>'] --target ...   # debug: run one tool, print JSON
//! spacemonitor-lite-mcp tools                                       # list tool names
//! ```
//!
//! stdout carries JSON-RPC only; logs go to a file. The handshake is answered at once; the
//! index is loaded in the background: SpaceMonitor Lite's saved snapshot when it is fresh,
//! otherwise built here, and the snapshot (with its age) when the target cannot be read now
//! (a whole drive without administrator rights). The snapshot is only read, never written.

mod server;
mod tools;

use std::path::PathBuf;

use anyhow::Result;
use rmcp::ServiceExt;
use sm_host_core::Target;

/// SpaceMonitor Lite's data folder and the variable that moves its index (see the app).
const DATA_FOLDER: &str = "SpaceMonitorLite";
const INDEX_VAR: &str = "SM_LITE_INDEX_DIR";

fn log_dir() -> PathBuf {
    let env = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let home = env("USERPROFILE").or_else(|| env("HOME")).unwrap_or_else(|| PathBuf::from("."));
    let base = if cfg!(windows) {
        env("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData").join("Local")).join(DATA_FOLDER)
    } else if cfg!(target_os = "macos") {
        home.join("Library/Application Support").join(DATA_FOLDER)
    } else {
        env("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share")).join(DATA_FOLDER.to_lowercase())
    };
    base.join("logs")
}

fn main() -> Result<()> {
    // Before anything reads the index folder: SpaceMonitor Lite's, never another app's.
    sm_host_core::snapshot::set_app(DATA_FOLDER, INDEX_VAR);
    let mut target = None;
    let mut logs = None;
    let mut rest = Vec::new();
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--target" => target = it.next(),
            "--log-dir" => logs = it.next().map(PathBuf::from),
            _ => rest.push(x),
        }
    }
    let target = target.as_deref().map(Target::parse).transpose()?;
    let state = tools::State::new(target);
    match rest.first().map(String::as_str) {
        Some("tools") => {
            for t in tools::TOOL_NAMES {
                println!("{t}");
            }
            Ok(())
        }
        Some("query") => {
            let name = rest.get(1).cloned().unwrap_or_else(|| "status".into());
            let args: serde_json::Value = rest.get(2).map(|s| serde_json::from_str(s)).transpose()?.unwrap_or(serde_json::json!({}));
            state.start_indexing();
            if state.target.is_some() && name != "status" {
                while state.index.read().unwrap().is_none() && state.error.lock().unwrap().is_none() {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
            println!("{}", serde_json::to_string_pretty(&tools::call(&state, &name, &args)?)?);
            Ok(())
        }
        _ => {
            // Logs to a file only: stdout is the JSON-RPC channel.
            let _ = sm_host_core::logging::init(&logs.unwrap_or_else(log_dir), "lite-mcp", "info");
            tracing::info!(target = ?state.target.as_ref().map(Target::label), "mcp_start");
            state.start_indexing();
            let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
            rt.block_on(async move {
                let service = server::Lite::new(state).serve(rmcp::transport::stdio()).await?;
                service.waiting().await?;
                anyhow::Ok(())
            })?;
            tracing::info!("mcp_exit");
            Ok(())
        }
    }
}
