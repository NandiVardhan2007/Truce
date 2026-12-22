//! What runs on each teammate's machine: the hub connection, the check before
//! merging, and the MCP server that offers both to an AI tool.

pub mod check;
pub mod client;
pub mod contract_file;
pub mod project;
mod routes;
pub mod server;

use rmcp::{ServiceExt, transport::stdio};

/// Serves MCP on stdin and stdout until the AI tool closes them.
pub async fn serve_stdio(project: project::Project) -> Result<(), String> {
    let server = server::TruceServer::new(project);
    let running = server.serve(stdio()).await.map_err(|e| e.to_string())?;
    running.waiting().await.map_err(|e| e.to_string())?;
    Ok(())
}
