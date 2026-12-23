use std::{io::IsTerminal, net::SocketAddr, path::PathBuf, process::ExitCode};

use anyhow::Context;
use clap::{Parser, Subcommand};
use tokio::net::TcpListener;
use truce_cli::{
    commands::{self, Invite, Me},
    setup::{self, Tool},
};
use truce_core::Secret;
use truce_mcp::project::{Project, ProjectError};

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
    /// Create a room for this project
    Init {
        /// The room's name. By default, the project folder's name
        name: Option<String>,
        /// The hub's address
        #[arg(long)]
        hub: Option<String>,
        #[command(flatten)]
        me: MeArgs,
    },
    /// Share this project's room over the internet, from this computer
    ///
    /// Runs a hub here and opens a free Cloudflare tunnel to it. Creates the room
    /// the first time. Needs `cloudflared`.
    Share {
        /// The room's name. By default, the project folder's name
        name: Option<String>,
        #[command(flatten)]
        me: MeArgs,
    },
    /// Join a teammate's room, or move to its new address
    Join {
        room: String,
        /// The token `truce init` printed
        #[arg(long)]
        token: String,
        /// The hub's address. By default, the one in truce.toml
        #[arg(long)]
        hub: Option<String>,
        #[command(flatten)]
        me: MeArgs,
    },
    /// Show who is here, what they claimed and what is waiting
    Status,
    /// Check your git changes against the claims and the contract
    Check {
        /// The branch you will merge into. By default, the remote's main branch
        #[arg(long)]
        base: Option<String>,
    },
    /// Connect AI tools to this project's room
    Setup {
        /// By default, every tool found on this computer
        tool: Option<Tool>,
        /// Show the files instead of writing them
        #[arg(long)]
        print: bool,
    },
    /// Serve MCP over stdin and stdout. Your AI tool runs this, not you
    Mcp {
        /// The project folder. By default, the one the tool starts this in
        #[arg(long)]
        dir: Option<PathBuf>,
    },
}

#[derive(clap::Args)]
struct MeArgs {
    /// Your AI's name in the room, such as `frontend`. By default, your git name
    #[arg(long = "as", value_name = "NAME")]
    member: Option<String>,
    /// Your AI tool, to set it up as well
    #[arg(long)]
    tool: Option<Tool>,
}

impl From<MeArgs> for Me {
    fn from(MeArgs { member, tool }: MeArgs) -> Self {
        Self { member, tool }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<ExitCode> {
    // stderr, because stdout belongs to the MCP protocol in `truce mcp`.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(std::io::stderr().is_terminal())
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
        Command::Init { name, hub, me } => {
            commands::init(name, hub.as_deref(), me.into()).await?;
        }
        Command::Join {
            room,
            token,
            hub,
            me,
        } => {
            let token = Secret(token);
            commands::join(Invite { room, token, hub }, me.into()).await?;
        }
        Command::Share { name, me } => commands::share(name, me.into()).await?,
        Command::Status => commands::status(&find_project(None)?).await?,
        Command::Check { base } => {
            if !commands::check(&find_project(None)?, base.as_deref()).await? {
                return Ok(ExitCode::FAILURE);
            }
        }
        Command::Setup { tool, print } => setup::run(tool, &find_project(None)?.root, print)?,
        Command::Mcp { dir } => {
            let project = find_project(dir)?;
            truce_mcp::serve_stdio(project)
                .await
                .map_err(anyhow::Error::msg)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn find_project(dir: Option<PathBuf>) -> anyhow::Result<Project> {
    if let Some(dir) = dir {
        return Ok(Project::find(&dir)?);
    }
    let found = Project::find(&std::env::current_dir()?);
    // Claude Code doesn't promise which folder it starts servers in, but names
    // the project in this variable.
    if let Err(ProjectError::NotFound(_)) = &found
        && let Some(dir) = std::env::var_os("CLAUDE_PROJECT_DIR")
    {
        return Ok(Project::find(&PathBuf::from(dir))?);
    }
    Ok(found?)
}
