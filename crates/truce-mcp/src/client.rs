//! The connection to the hub. It stays open so teammates see this member as
//! online, and keeps a live copy of the room.

use std::{collections::HashMap, time::Duration};

use futures_util::{SinkExt, StreamExt};
use thiserror::Error;
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot, watch},
    time::{Instant, sleep, sleep_until, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};
use truce_core::{
    Command, Event, Hello, MemberId, Request, RoomError, RoomState, Secret, ServerFrame,
};

use crate::project::Project;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a tool call waits for a connection that is still being made.
const READY_TIMEOUT: Duration = Duration::from_secs(5);
const REPLY_TIMEOUT: Duration = Duration::from_secs(15);
/// The hub pings every 30 seconds, so a longer silence means it is gone.
const SILENCE_LIMIT: Duration = Duration::from_secs(90);
const FIRST_RETRY: Duration = Duration::from_millis(250);
const LAST_RETRY: Duration = Duration::from_secs(5);

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("the hub refused: {0}")]
    Refused(#[from] RoomError),
    #[error("not connected to the hub: {0}")]
    Offline(String),
    #[error(
        "lost the hub before it answered, so this may or may not have happened; check truce_status"
    )]
    Unanswered,
}

/// The room as this member sees it.
#[derive(Debug, Clone)]
pub struct View {
    pub room: String,
    pub you: MemberId,
    pub state: RoomState,
    pub online: Vec<MemberId>,
}

/// What the hub sends when a connection is accepted.
pub struct Welcome {
    pub view: View,
    pub member_token: Option<Secret>,
    pub join_token: Option<Secret>,
}

/// Opens a connection and says hello.
pub async fn connect(url: &str, hello: &Hello) -> Result<(Socket, Welcome), ClientError> {
    let offline = |why: String| ClientError::Offline(why);
    // Needed once for `wss://`. An error means it is already installed.
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let greeting = async {
        let (mut socket, _) = connect_async(url)
            .await
            .map_err(|e| offline(e.to_string()))?;
        let text = serde_json::to_string(hello).map_err(|e| offline(e.to_string()))?;
        socket
            .send(Message::text(text))
            .await
            .map_err(|e| offline(e.to_string()))?;
        loop {
            match socket.next().await {
                Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                    Ok(ServerFrame::Welcome {
                        room,
                        you,
                        member_token,
                        join_token,
                        snapshot,
                    }) => {
                        let welcome = Welcome {
                            view: View {
                                room,
                                you,
                                state: *snapshot,
                                online: vec![you],
                            },
                            member_token,
                            join_token,
                        };
                        return Ok((socket, welcome));
                    }
                    Ok(ServerFrame::Error { error, .. }) => return Err(error.into()),
                    _ => return Err(offline("unexpected reply; is this a Truce hub?".into())),
                },
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Err(error)) => return Err(offline(error.to_string())),
                _ => return Err(offline("the hub closed the connection".into())),
            }
        }
    };
    match timeout(CONNECT_TIMEOUT, greeting).await {
        Ok(result) => result,
        Err(_) => Err(offline(format!("no answer from {url}"))),
    }
}

/// The connection right now.
pub enum Link {
    /// Not connected, and why. It keeps trying.
    Down(String),
    Up(Box<View>),
}

struct Job {
    command: Command,
    reply: oneshot::Sender<Result<Vec<Event>, RoomError>>,
}

/// A connection that reconnects by itself for as long as this value lives.
pub struct HubClient {
    link: watch::Receiver<Link>,
    jobs: mpsc::Sender<Job>,
}

impl HubClient {
    /// Must be called inside a Tokio runtime.
    pub fn start(url: String, room: String, member_token: Secret) -> Self {
        let (link_tx, link) = watch::channel(Link::Down("still connecting".into()));
        let (jobs, jobs_rx) = mpsc::channel(16);
        let hello = Hello::Resume { room, member_token };
        tokio::spawn(stay_connected(url, hello, link_tx, jobs_rx));
        Self { link, jobs }
    }

    /// Must be called inside a Tokio runtime.
    pub fn for_project(project: &Project) -> Self {
        Self::start(
            project.hub().to_owned(),
            project.config.room.clone(),
            project.credentials.member_token.clone(),
        )
    }

    /// The room right now, after waiting briefly if a connection is being made.
    pub async fn view(&self) -> Result<View, ClientError> {
        let mut link = self.link.clone();
        let ready = link.wait_for(|l| matches!(l, Link::Up(_)));
        let _ = timeout(READY_TIMEOUT, ready).await;
        match &*self.link.borrow() {
            Link::Up(view) => Ok(View::clone(view)),
            Link::Down(why) => Err(ClientError::Offline(why.clone())),
        }
    }

    /// The connection, for callers that react to every change.
    pub fn link(&self) -> watch::Receiver<Link> {
        self.link.clone()
    }

    /// The room if connected, without waiting.
    pub fn view_now(&self) -> Option<View> {
        match &*self.link.borrow() {
            Link::Up(view) => Some(View::clone(view)),
            Link::Down(_) => None,
        }
    }

    /// Runs a command. When this returns, `view` already includes its events.
    pub async fn run(&self, command: Command) -> Result<Vec<Event>, ClientError> {
        self.view().await?;
        let (reply, answer) = oneshot::channel();
        let job = Job { command, reply };
        if self.jobs.send(job).await.is_err() {
            return Err(ClientError::Offline("the connection task stopped".into()));
        }
        match timeout(REPLY_TIMEOUT, answer).await {
            Ok(Ok(result)) => Ok(result?),
            _ => Err(ClientError::Unanswered),
        }
    }
}

async fn stay_connected(
    url: String,
    hello: Hello,
    link: watch::Sender<Link>,
    mut jobs: mpsc::Receiver<Job>,
) {
    let mut retry = FIRST_RETRY;
    while !jobs.is_closed() {
        let why = match connect(&url, &hello).await {
            Ok((socket, welcome)) => {
                link.send_replace(Link::Up(Box::new(welcome.view)));
                retry = FIRST_RETRY;
                match follow(socket, &link, &mut jobs).await {
                    Some(why) => why,
                    None => return,
                }
            }
            Err(ClientError::Offline(why)) => why,
            Err(error) => error.to_string(),
        };
        tracing::warn!(%why, "not connected to the hub");
        link.send_replace(Link::Down(why));
        sleep(retry).await;
        retry = (retry * 2).min(LAST_RETRY);
    }
}

/// Keeps the view current until the connection ends, and says why it did.
/// Returns `None` once the `HubClient` is gone.
async fn follow(
    mut socket: Socket,
    link: &watch::Sender<Link>,
    jobs: &mut mpsc::Receiver<Job>,
) -> Option<String> {
    // Dropped with this function, which tells the callers they got no answer.
    let mut waiting = HashMap::new();
    let mut next_id = 0;
    let mut deadline = Instant::now() + SILENCE_LIMIT;
    loop {
        tokio::select! {
            job = jobs.recv() => {
                let Job { command, reply } = job?;
                next_id += 1;
                let request = Request { id: next_id, command };
                let text = match serde_json::to_string(&request) {
                    Ok(text) => text,
                    Err(error) => return Some(error.to_string()),
                };
                waiting.insert(next_id, reply);
                match timeout(CONNECT_TIMEOUT, socket.send(Message::text(text))).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => return Some(error.to_string()),
                    Err(_) => return Some("sending timed out".into()),
                }
            }
            message = socket.next() => {
                deadline = Instant::now() + SILENCE_LIMIT;
                let text = match message {
                    Some(Ok(Message::Text(text))) => text,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                    Some(Err(error)) => return Some(error.to_string()),
                    _ => return Some("the hub closed the connection".into()),
                };
                match serde_json::from_str(&text) {
                    Ok(ServerFrame::Event(event)) => {
                        let mut applied = Ok(());
                        link.send_modify(|link| {
                            if let Link::Up(view) = link {
                                applied = view.state.apply(&event);
                            }
                        });
                        if let Err(error) = applied {
                            return Some(error.to_string());
                        }
                    }
                    Ok(ServerFrame::Presence { online }) => link.send_modify(|link| {
                        if let Link::Up(view) = link {
                            view.online = online;
                        }
                    }),
                    Ok(ServerFrame::Ok { id, events }) => answer(&mut waiting, id, Ok(events)),
                    Ok(ServerFrame::Error { id: Some(id), error }) => {
                        answer(&mut waiting, id, Err(error));
                    }
                    Ok(ServerFrame::Error { id: None, error }) => return Some(error.to_string()),
                    Ok(ServerFrame::Welcome { .. }) | Err(_) => {
                        return Some("unexpected frame; are hub and client the same version?".into());
                    }
                }
            }
            () = sleep_until(deadline) => return Some("the hub went silent".into()),
        }
    }
}

type Reply = Result<Vec<Event>, RoomError>;

fn answer(waiting: &mut HashMap<u64, oneshot::Sender<Reply>>, id: u64, reply: Reply) {
    if let Some(sender) = waiting.remove(&id) {
        // The caller may have timed out, which is fine.
        let _ = sender.send(reply);
    }
}
