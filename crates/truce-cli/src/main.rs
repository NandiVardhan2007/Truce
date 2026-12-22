use std::{net::SocketAddr, path::PathBuf};

use anyhow::Context;
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use truce_core::Secret;

/// Your AIs agree before your code collides.
#[derive(Parser)]
#[command(name = "truce", version)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run the shared server that a team's AIs connect to
    Hub {
        /// Address to listen on. Anything but localhost needs TRUCE_CREATE_KEY
        #[arg(long, default_value = "127.0.0.1:4180")]
        listen: SocketAddr,
        /// File that keeps every room's history
        #[arg(long, default_value = "truce-hub.db")]
        database: PathBuf,
    },
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // stderr, because stdout belongs to the MCP protocol in `truce mcp`.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .init();
    match Cli::parse().command {
        Command::Hub { listen, database } => {
            let listener = TcpListener::bind(listen)
                .await
                .with_context(|| format!("can't listen on {listen}"))?;
            // Only from the environment: arguments show up in process lists.
            let create_key = std::env::var("TRUCE_CREATE_KEY").ok().map(Secret);
            let config = truce_hub::Config {
                database,
                create_key,
            };
            // Every event is on disk before it is sent, so stopping is safe.
            tokio::select! {
                result = truce_hub::serve(listener, config) => result?,
                result = tokio::signal::ctrl_c() => result?,
            }
        }
    }
    Ok(())
}
