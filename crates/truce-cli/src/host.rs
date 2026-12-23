//! Hosts a room on this computer: a hub, and a Cloudflare quick tunnel that lets
//! teammates reach it without an account, a server or an open port.

use std::{io::ErrorKind, path::Path, process::Stdio, time::Duration};

use anyhow::{Context, anyhow, bail};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    net::TcpListener,
    process::Child,
    task::JoinHandle,
    time::timeout,
};
use truce_core::Hello;
use truce_hub::HubError;
use truce_mcp::{
    check::background,
    client::connect,
    project::{self, CONFIG_FILE, CREDENTIALS_FILE, Project},
};

use crate::commands::{self, Me};

const DATABASE: &str = "hub.db";
const TUNNEL_TIMEOUT: Duration = Duration::from_secs(60);

/// A room that is open for as long as this value lives.
pub struct Host {
    pub project: Project,
    hub: Hub,
    tunnel: Child,
}

impl Host {
    /// Opens the room of the project in `root`, and creates it the first time.
    pub async fn start(root: &Path, name: Option<String>, me: &Me) -> anyhow::Result<Self> {
        let hub = Hub::start(root).await?;
        // Before the room is created, so a failure here leaves nothing behind.
        let (tunnel, address) = open_tunnel(root, hub.port).await?;
        let project = hub.open_room(root, name, address, me).await?;
        Ok(Self {
            project,
            hub,
            tunnel,
        })
    }

    /// Waits until the room closes by itself, and says why.
    pub async fn stopped(&mut self) -> anyhow::Error {
        tokio::select! {
            result = &mut self.hub.task => match result {
                Ok(Err(error)) => anyhow!(error).context("the hub stopped"),
                _ => anyhow!("the hub stopped"),
            },
            _ = self.tunnel.wait() => anyhow!("the tunnel closed; share again to get a new invite"),
        }
    }
}

struct Hub {
    port: u16,
    create_key: truce_core::Secret,
    /// The project, if its room exists.
    project: Option<Project>,
    task: JoinHandle<Result<(), HubError>>,
}

impl Drop for Hub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Hub {
    async fn start(root: &Path) -> anyhow::Result<Self> {
        let database = root.join(".truce").join(DATABASE);
        let project = match (
            root.join(CREDENTIALS_FILE).exists(),
            root.join(CONFIG_FILE).exists(),
        ) {
            (_, true) if !database.exists() => {
                bail!("this project's room is hosted elsewhere, so ask its host for an invite")
            }
            (true, true) => Some(Project::find(root)?),
            (false, false) => None,
            _ => bail!(
                "{CONFIG_FILE} and {CREDENTIALS_FILE} belong together, but one of them is gone"
            ),
        };
        let listener = listen(project.as_ref()).await?;
        let port = listener.local_addr()?.port();
        project::private_folder(root)?;
        // The tunnel makes the hub public, so creating rooms needs a key. Nobody
        // else needs it, so it isn't kept.
        let create_key = truce_hub::new_token()?;
        let config = truce_hub::Config {
            database,
            create_key: Some(create_key.clone()),
        };
        Ok(Self {
            port,
            create_key,
            project,
            task: tokio::spawn(truce_hub::serve(listener, config)),
        })
    }

    async fn open_room(
        &self,
        root: &Path,
        name: Option<String>,
        address: String,
        me: &Me,
    ) -> anyhow::Result<Project> {
        // This computer's own AIs skip the tunnel, so they keep working when it
        // closes and don't notice that it gets a new address each time.
        let local = format!("ws://127.0.0.1:{}/ws", self.port);
        let Some(mut project) = self.project.clone() else {
            let key = Some(self.create_key.clone());
            return commands::create(root, name, address, Some(local), key, me).await;
        };
        commands::enter(&local, &resume(&project)).await?;
        project.config.hub = address;
        project.credentials.local_hub = Some(local);
        project.save()?;
        Ok(project)
    }
}

fn resume(project: &Project) -> Hello {
    Hello::Resume {
        room: project.config.room.clone(),
        member_token: project.credentials.member_token.clone(),
    }
}

/// Listens on the same port as last time, so AI tools that are already running
/// find the hub again.
async fn listen(project: Option<&Project>) -> anyhow::Result<TcpListener> {
    let last = project.and_then(|p| Some((p, p.credentials.local_hub.as_deref()?)));
    if let Some((project, url)) = last {
        let address = url.trim_start_matches("ws://").trim_end_matches("/ws");
        match TcpListener::bind(address).await {
            // Two hubs on one database would lose each other's events.
            Err(error)
                if error.kind() == ErrorKind::AddrInUse
                    && connect(url, &resume(project)).await.is_ok() =>
            {
                bail!("this room is already being shared from this computer")
            }
            Err(_) => {}
            Ok(listener) => return Ok(listener),
        }
    }
    Ok(TcpListener::bind("127.0.0.1:0").await?)
}

/// Starts `cloudflared` and returns it with the hub's public address, once
/// teammates can use it.
async fn open_tunnel(root: &Path, port: u16) -> anyhow::Result<(Child, String)> {
    // Quick tunnels don't work with the person's own cloudflared config, so give
    // it another one. It may not be empty.
    let config = project::private_folder(root)?.join("cloudflared.yml");
    std::fs::write(&config, "no-autoupdate: true\n")?;
    let mut child = background("cloudflared")
        .args(["tunnel", "--no-autoupdate", "--config"])
        .arg(&config)
        .args(["--url", &format!("http://127.0.0.1:{port}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| match error.kind() {
            ErrorKind::NotFound => anyhow!(
                "sharing needs `cloudflared`, which isn't installed; get it with \
                 `winget install Cloudflare.cloudflared` or `brew install cloudflared`, or see \
                 https://developers.cloudflare.com/tunnel/downloads"
            ),
            _ => anyhow!(error).context("can't start cloudflared"),
        })?;
    let log = child.stderr.take().context("cloudflared has no output")?;
    let mut lines = BufReader::new(log).lines();
    let ready = async {
        let (mut address, mut last) = (None, String::new());
        while let Some(line) = lines.next_line().await? {
            address = address.or_else(|| tunnel_address(&line));
            if line.contains("Registered tunnel connection")
                && let Some(address) = address.take()
            {
                return Ok(address);
            }
            last = line;
        }
        Err(tunnel_problem(&last))
    };
    let address = timeout(TUNNEL_TIMEOUT, ready)
        .await
        .context("Cloudflare didn't open a tunnel in time; this network may block it")??;
    // Keep reading, or cloudflared stops once the pipe is full.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    Ok((child, address))
}

/// Finds the public address in a line of cloudflared's log.
fn tunnel_address(line: &str) -> Option<String> {
    let host = line
        .split_whitespace()
        .find_map(|word| word.strip_prefix("https://"))?;
    let name = host.strip_suffix(".trycloudflare.com")?;
    (name != "api").then(|| format!("wss://{host}/ws"))
}

fn tunnel_problem(last_line: &str) -> anyhow::Error {
    if last_line.contains("no such host") {
        anyhow!(
            "this network's DNS blocks Cloudflare tunnels (trycloudflare.com); try another \
             network, such as a phone hotspot, or another DNS server, such as 1.1.1.1. \
             Teammates need that too"
        )
    } else {
        anyhow!("cloudflared stopped: {last_line}")
    }
}

#[cfg(test)]
mod tests {
    use truce_mcp::client::HubClient;

    use super::*;
    use crate::commands::Invite;

    #[test]
    fn reads_cloudflareds_log() {
        let line = "2026-12-23T04:05:58Z INF |  https://two-odd-words.trycloudflare.com   |";
        let address = "wss://two-odd-words.trycloudflare.com/ws";
        assert_eq!(tunnel_address(line).as_deref(), Some(address));
        let refused = "failed to request quick Tunnel: Post \"https://api.trycloudflare.com/tunnel\": dial tcp: lookup api.trycloudflare.com: no such host";
        for line in [
            "see https://developers.cloudflare.com/x",
            "https://api.trycloudflare.com",
            refused,
        ] {
            assert_eq!(tunnel_address(line), None, "{line}");
        }
        assert!(tunnel_problem(refused).to_string().contains("1.1.1.1"));
    }

    fn me(name: &str) -> Me {
        Me {
            member: Some(name.into()),
            tool: None,
        }
    }

    /// Everything but cloudflared: the public address is the hub's own.
    async fn open(root: &Path) -> anyhow::Result<(Hub, Project)> {
        let hub = Hub::start(root).await?;
        let address = format!("ws://localhost:{}/ws", hub.port);
        let project = hub.open_room(root, None, address, &me("ana")).await?;
        Ok((hub, project))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_room_keeps_its_members_when_it_is_shared_again() {
        let (ana, ben) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (hub, project) = open(ana.path()).await.unwrap();
        let port = hub.port;
        let invite = Invite::of(&project).unwrap();
        let as_ben = me("ben");
        let joined = commands::accept(ben.path(), invite, &as_ben).await;
        joined.unwrap();

        let error = open(ana.path()).await.err().unwrap().to_string();
        assert!(error.contains("already being shared"), "{error}");
        let error = open(ben.path()).await.err().unwrap().to_string();
        assert!(error.contains("hosted elsewhere"), "{error}");

        drop(hub);
        let (hub, project) = loop {
            // The port is free once the aborted task is gone.
            match open(ana.path()).await {
                Ok(open) if open.0.port == port => break open,
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        // The new invite moves ben there without a second membership.
        let mut invite = Invite::of(&project).unwrap();
        invite.hub = Some(format!("127.0.0.1:{}", hub.port));
        let moved = commands::accept(ben.path(), invite, &as_ben).await.unwrap();
        assert!(moved.config.hub.starts_with("ws://127.0.0.1:"));
        let view = HubClient::for_project(&moved).view().await.unwrap();
        let names: Vec<_> = view.state.members.values().map(|m| &*m.name).collect();
        assert_eq!(names, ["ana", "ben"]);
        assert_eq!(view.state.contract.version, 1);
    }
}
