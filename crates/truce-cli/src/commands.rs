//! `truce init`, `join`, `status` and `check`.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use truce_core::{Command, Hello, RoomError, Secret, contract};
use truce_mcp::{
    check::{self, Severity},
    client::{ClientError, HubClient, View, Welcome, connect},
    contract_file::{self, CONTRACT_FILE},
    project::{self, CONFIG_FILE, CREDENTIALS_FILE, Config, Credentials, Project},
};

use crate::setup::{self, Tool};

const DEFAULT_HUB: &str = "ws://127.0.0.1:4180/ws";
const STARTER_CONTRACT: &str = "\
# The API your team agreed on, as OpenAPI 3. Change it with the truce_contract_propose
# tool, so that teammates' AIs can accept or reject the change.
openapi: 3.1.0
info:
  title: Our API
  version: 0.1.0
paths:
  /health:
    get:
      summary: Say that the server is up
      responses:
        '200':
          description: The server is up
components:
  schemas: {}
";

/// Who is joining, and with what.
pub struct Me {
    pub member: Option<String>,
    pub tool: Option<Tool>,
}

pub async fn init(name: Option<String>, hub: Option<&str>, me: Me) -> anyhow::Result<()> {
    let root = project_root().await?;
    refuse_if_joined(&root)?;
    if root.join(CONFIG_FILE).exists() {
        bail!("this project already has a room; use `truce join` with its token");
    }
    let hub = hub_url(hub.unwrap_or(DEFAULT_HUB))?;
    let folder = root.file_name().unwrap_or_default().to_string_lossy();
    let name = name.unwrap_or_else(|| identifier(&folder, "room"));
    // Read the contract first: a mistake in it should stop us before there is
    // a room.
    let existing = contract_file::load(&root)?;

    let hello = Hello::CreateRoom {
        name,
        member: member_name(&me, &root).await,
        tool: tool_name(&me),
        create_key: std::env::var("TRUCE_CREATE_KEY").ok().map(Secret),
    };
    let welcome = enter(&hub, &hello).await?;
    let join_token = welcome
        .join_token
        .clone()
        .context("the hub sent no join token")?;
    let project = save(&root, hub, &welcome)?;

    let doc = match existing {
        Some(doc) => doc,
        None => {
            std::fs::write(root.join(CONTRACT_FILE), STARTER_CONTRACT)?;
            contract_file::load(&root)?.context("the contract file is gone")?
        }
    };
    let changes = contract::diff(&welcome.view.state.contract.doc, &doc);
    if !changes.is_empty() {
        let command = Command::Propose {
            summary: format!("First contract, from {CONTRACT_FILE}"),
            changes,
            affected: None,
        };
        let shared = client(&project).run(command).await;
        shared.context("the room exists, but its contract couldn't be set")?;
    }

    let Config { hub, room } = &project.config;
    println!("Created room {room}. You are {}.", you(&welcome.view));
    println!(
        "Commit {CONFIG_FILE} and {CONTRACT_FILE}. Then each teammate runs this in their clone:\n"
    );
    println!("  truce join {room} --token {} --hub {hub}\n", join_token.0);
    println!(
        "The token lets anyone into the room, so share it privately. It is also kept in {CREDENTIALS_FILE}."
    );
    finish(&root, me.tool)
}

pub async fn join(room: String, token: Secret, hub: Option<&str>, me: Me) -> anyhow::Result<()> {
    let root = project_root().await?;
    refuse_if_joined(&root)?;
    let config_path = root.join(CONFIG_FILE);
    let shared: Option<Config> = match config_path.exists() {
        true => Some(project::read(config_path)?),
        false => None,
    };
    if let Some(shared) = &shared
        && shared.room != room
    {
        bail!("this project's room is {}, not {room}", shared.room);
    }
    let hub = match (hub, shared) {
        (Some(hub), _) => hub_url(hub)?,
        (None, Some(shared)) => shared.hub,
        (None, None) => DEFAULT_HUB.into(),
    };
    let hello = Hello::Join {
        room,
        token,
        member: member_name(&me, &root).await,
        tool: tool_name(&me),
    };
    let welcome = enter(&hub, &hello).await?;
    let project = save(&root, hub, &welcome)?;
    let contract = &welcome.view.state.contract;
    if contract.version > 0 && !root.join(CONTRACT_FILE).exists() {
        contract_file::write(&root, &contract.doc)?;
    }
    println!(
        "Joined room {}. You are {}.",
        project.config.room,
        you(&welcome.view)
    );
    finish(&root, me.tool)
}

pub async fn status(project: &Project) -> anyhow::Result<()> {
    let View {
        room,
        you,
        state,
        online,
    } = client(project).view().await?;
    println!("Room {room}, contract version {}\n", state.contract.version);
    println!("Members");
    for member in state.members.values() {
        let presence = match (member.id == you, online.contains(&member.id)) {
            (true, _) => "you",
            (_, true) => "online",
            (_, false) => "offline",
        };
        let work = member.working_on.as_deref().unwrap_or("-");
        println!("  {} ({}, {presence}): {work}", member.name, member.tool);
    }
    println!("\nClaims");
    for claim in state.claims.values() {
        let patterns = claim.patterns.join(", ");
        println!("  {} {}: {patterns}", claim.id, state.name_of(claim.member));
    }
    println!("\nOpen proposals");
    for proposal in state.proposals.values() {
        let waiting = proposal.voters.iter().filter(|id| proposal.awaits(**id));
        let waiting: Vec<_> = waiting.map(|id| state.name_of(*id)).collect();
        println!(
            "  {} {}: {} (waiting for {})",
            proposal.id,
            state.name_of(proposal.from),
            proposal.summary,
            waiting.join(", ")
        );
    }
    println!("\nUnread messages: {}", state.unread(you).count());
    Ok(())
}

/// Prints the report and returns whether it is safe to merge.
pub async fn check(project: &Project, base: Option<&str>) -> anyhow::Result<bool> {
    let view = client(project).view().await?;
    let report = check::check(&project.root, base, &view).await?;
    for conflict in &report.conflicts {
        let severity = match conflict.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let file = conflict.file.as_deref().map(|f| format!("{f}: "));
        println!(
            "{severity}: {}{}",
            file.unwrap_or_default(),
            conflict.detail
        );
    }
    if report.omitted > 0 {
        println!("... and {} more", report.omitted);
    }
    println!(
        "{}",
        match (report.ok, report.conflicts.is_empty()) {
            (true, true) => "No conflicts.",
            (true, false) => "No errors, only warnings.",
            (false, _) => "Fix the errors before you merge.",
        }
    );
    Ok(report.ok)
}

fn client(project: &Project) -> HubClient {
    HubClient::start(
        project.config.hub.clone(),
        project.config.room.clone(),
        project.credentials.member_token.clone(),
    )
}

async fn enter(hub: &str, hello: &Hello) -> anyhow::Result<Welcome> {
    if hub.starts_with("ws://") && !is_local(hub) {
        eprintln!(
            "Warning: {hub} isn't encrypted, so others on the network could read your token."
        );
    }
    match connect(hub, hello).await {
        Ok((_, welcome)) => Ok(welcome),
        Err(error @ ClientError::Offline(_)) => {
            Err(error).context(format!("is `truce hub` running at {hub}?"))
        }
        Err(error @ ClientError::Refused(RoomError::Unauthorized)) => {
            Err(error).context(match hello {
                Hello::CreateRoom { .. } => "creating a room here needs the hub's TRUCE_CREATE_KEY",
                _ => "the room or its token is wrong",
            })
        }
        Err(error) => Err(error.into()),
    }
}

fn save(root: &Path, hub: String, welcome: &Welcome) -> anyhow::Result<Project> {
    let member_token = welcome.member_token.clone();
    let project = Project {
        root: root.to_owned(),
        config: Config {
            hub,
            room: welcome.view.room.clone(),
        },
        credentials: Credentials {
            member_token: member_token.context("the hub sent no member token")?,
            join_token: welcome.join_token.clone(),
        },
    };
    project.save()?;
    Ok(project)
}

fn finish(root: &Path, tool: Option<Tool>) -> anyhow::Result<()> {
    match tool {
        Some(tool) => setup::run(tool, root, false),
        None => {
            println!("Next: truce setup <claude|codex|antigravity|cursor>");
            Ok(())
        }
    }
}

fn refuse_if_joined(root: &Path) -> anyhow::Result<()> {
    let credentials = root.join(CREDENTIALS_FILE);
    if credentials.exists() {
        bail!(
            "you already joined a room here; to leave it for good, delete {}",
            credentials.display()
        );
    }
    Ok(())
}

/// The git repo's top folder, because claims are relative to it.
async fn project_root() -> anyhow::Result<PathBuf> {
    let here = std::env::current_dir()?;
    match check::git(&here, &["rev-parse", "--show-toplevel"]).await {
        Ok(top) => Ok(PathBuf::from(top.trim_end())),
        Err(_) => {
            eprintln!("Warning: this isn't a git repo, so `truce check` won't work yet.");
            Ok(here)
        }
    }
}

async fn member_name(me: &Me, root: &Path) -> String {
    if let Some(name) = &me.member {
        return name.clone();
    }
    let name = check::git(root, &["config", "user.name"]).await;
    identifier(&name.unwrap_or_default(), "member")
}

fn tool_name(me: &Me) -> String {
    me.tool.map_or("other", Tool::name).into()
}

fn you(view: &View) -> String {
    view.state.name_of(view.you)
}

/// Turns any text into a name the hub accepts.
fn identifier(text: &str, fallback: &str) -> String {
    let words = text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    let words: Vec<_> = words.filter(|w| !w.is_empty()).collect();
    let name: String = words.join("-").chars().take(32).collect();
    if name.is_empty() {
        fallback.into()
    } else {
        name
    }
}

/// Accepts what people type, such as `192.168.1.5:4180`, and returns the hub's
/// WebSocket address.
fn hub_url(text: &str) -> anyhow::Result<String> {
    let text = text.trim();
    let (scheme, rest) = match text.split_once("://") {
        Some(("ws" | "http", rest)) => ("ws", rest),
        Some(("wss" | "https", rest)) => ("wss", rest),
        Some((other, _)) => bail!("`{other}://` isn't a hub address; use ws:// or wss://"),
        None => ("ws", text),
    };
    let rest = rest.trim_end_matches('/');
    if rest.is_empty() || rest.contains(['@', '?', '#']) || rest.contains(char::is_whitespace) {
        bail!("`{text}` isn't a hub address");
    }
    let path = if rest.contains('/') { "" } else { "/ws" };
    Ok(format!("{scheme}://{rest}{path}"))
}

fn is_local(hub: &str) -> bool {
    ["ws://127.0.0.1", "ws://localhost", "ws://[::1]"]
        .iter()
        .filter_map(|local| hub.strip_prefix(local))
        .any(|rest| rest.starts_with([':', '/']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_addresses_are_completed() {
        for (text, expected) in [
            ("127.0.0.1:4180", "ws://127.0.0.1:4180/ws"),
            ("http://pc.local:4180/", "ws://pc.local:4180/ws"),
            ("https://truce.example.com", "wss://truce.example.com/ws"),
            ("wss://example.com/team/ws", "wss://example.com/team/ws"),
        ] {
            assert_eq!(hub_url(text).unwrap(), expected);
        }
        for bad in ["", "ftp://x", "ws://", "ws://user:pw@host", "a b"] {
            assert!(hub_url(bad).is_err(), "{bad:?}");
        }
        assert!(is_local(DEFAULT_HUB));
        assert!(!is_local("ws://127.0.0.1.example.com/ws"));
    }

    #[test]
    fn names_are_made_acceptable() {
        assert_eq!(identifier("My App (v2)\n", "x"), "My-App-v2");
        assert_eq!(identifier("日本", "member"), "member");
        assert_eq!(identifier(&"a".repeat(50), "x").len(), 32);
    }
}
