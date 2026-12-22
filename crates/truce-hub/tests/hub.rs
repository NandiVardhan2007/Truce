//! Runs a real hub on a free port and talks to it over WebSockets.

#![allow(clippy::unwrap_used, clippy::expect_used)] // helpers here are test code too

use std::{path::Path, time::Duration};

use futures_util::{SinkExt, StreamExt};
use tokio::{net::TcpListener, net::TcpStream, task::JoinHandle, time::timeout};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest},
};
use truce_core::{
    Command, Event, Hello, MemberId, Request, RoomError, RoomState, Secret, ServerFrame,
    protocol::MAX_CLIENT_FRAME_BYTES,
};
use truce_hub::{Config, HubError, serve};

struct Hub {
    url: String,
    task: JoinHandle<Result<(), HubError>>,
}

impl Hub {
    async fn start(database: &Path, create_key: Option<&str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws", listener.local_addr().unwrap());
        let config = Config {
            database: database.to_owned(),
            create_key: create_key.map(|k| Secret(k.into())),
        };
        let task = tokio::spawn(serve(listener, config));
        Self { url, task }
    }
}

struct Client {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    room: String,
    you: MemberId,
    member_token: Option<Secret>,
    join_token: Option<Secret>,
    state: RoomState,
    events: Vec<Event>,
    online: Vec<MemberId>,
}

impl Client {
    async fn connect(hub: &Hub, hello: Hello) -> Result<Self, RoomError> {
        let (mut socket, _) = connect_async(&hub.url).await.unwrap();
        let text = serde_json::to_string(&hello).unwrap();
        socket.send(Message::text(text)).await.unwrap();
        match next_frame(&mut socket).await.expect("a reply to hello") {
            ServerFrame::Welcome {
                room,
                you,
                member_token,
                join_token,
                snapshot,
            } => Ok(Self {
                socket,
                room,
                you,
                member_token,
                join_token,
                state: *snapshot,
                events: vec![],
                online: vec![],
            }),
            ServerFrame::Error { error, .. } => Err(error),
            other => panic!("unexpected {other:?}"),
        }
    }

    async fn create(hub: &Hub) -> Self {
        Self::connect(hub, create("frontend", None)).await.unwrap()
    }

    async fn join(&self, hub: &Hub, name: &str) -> Result<Self, RoomError> {
        Self::connect(
            hub,
            join(&self.room, self.join_token.clone().unwrap(), name),
        )
        .await
    }

    fn resume(&self) -> Hello {
        Hello::Resume {
            room: self.room.clone(),
            member_token: self.member_token.clone().unwrap(),
        }
    }

    async fn step(&mut self) -> ServerFrame {
        let frame = next_frame(&mut self.socket).await.expect("open socket");
        match &frame {
            ServerFrame::Event(event) => {
                self.state.apply(event).unwrap();
                self.events.push(event.clone());
            }
            ServerFrame::Presence { online } => self.online = online.clone(),
            _ => {}
        }
        frame
    }

    async fn request(&mut self, id: u64, command: Command) {
        let text = serde_json::to_string(&Request { id, command }).unwrap();
        self.socket.send(Message::text(text)).await.unwrap();
    }

    async fn run(&mut self, command: Command) -> Result<Vec<Event>, RoomError> {
        self.request(7, command).await;
        loop {
            match self.step().await {
                ServerFrame::Ok { id: 7, events } => return Ok(events),
                ServerFrame::Error { id, error } => {
                    assert_eq!(id, Some(7));
                    return Err(error);
                }
                _ => {}
            }
        }
    }

    async fn until(&mut self, done: impl Fn(&Self) -> bool) {
        while !done(self) {
            self.step().await;
        }
    }
}

/// The next frame, or `None` if the hub closed the connection.
async fn next_frame<S>(socket: &mut S) -> Option<ServerFrame>
where
    S: StreamExt<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let wait = Duration::from_secs(5);
    loop {
        match timeout(wait, socket.next()).await.expect("hub went quiet") {
            Some(Ok(Message::Text(text))) => return Some(serde_json::from_str(&text).unwrap()),
            Some(Ok(Message::Ping(_))) => {}
            _ => return None,
        }
    }
}

fn create(member: &str, key: Option<&str>) -> Hello {
    Hello::CreateRoom {
        name: "todo".into(),
        member: member.into(),
        tool: "claude".into(),
        create_key: key.map(|k| Secret(k.into())),
    }
}

fn join(room: &str, token: Secret, member: &str) -> Hello {
    Hello::Join {
        room: room.into(),
        token,
        member: member.into(),
        tool: "codex".into(),
    }
}

fn send(to: &str, body: &str) -> Command {
    Command::Send {
        to: to.into(),
        body: body.into(),
        reply_to: None,
    }
}

fn claim(pattern: &str) -> Command {
    Command::Claim {
        patterns: vec![pattern.into()],
        note: None,
    }
}

fn db(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("hub.db")
}

#[tokio::test(flavor = "multi_thread")]
async fn everyone_sees_the_same_events_in_the_same_order() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(&db(&dir), None).await;
    let mut front = Client::create(&hub).await;
    let mut back = front.join(&hub, "backend").await.unwrap();
    let mut ops = front.join(&hub, "ops").await.unwrap();
    front.until(|c| c.state.seq == 4).await;
    back.until(|c| c.state.seq == 4).await;
    for client in [&mut front, &mut back, &mut ops] {
        client.events.clear();
    }

    // All three send at once, without waiting for each other.
    const EACH: u64 = 20;
    let talk = async |client: &mut Client| {
        for n in 0..EACH {
            client.request(n, send("all", &format!("{n}"))).await;
        }
        client.until(|c| c.events.len() as u64 == 3 * EACH).await;
    };
    tokio::join!(talk(&mut front), talk(&mut back), talk(&mut ops));

    assert_eq!(front.events, back.events);
    assert_eq!(front.events, ops.events);
    let seqs: Vec<u64> = front.events.iter().map(|e| e.seq).collect();
    assert_eq!(seqs, (5..5 + 3 * EACH).collect::<Vec<_>>());
}

#[tokio::test]
async fn racing_claims_have_one_winner() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(&db(&dir), None).await;
    let mut front = Client::create(&hub).await;
    let mut back = front.join(&hub, "backend").await.unwrap();
    let (a, b) = tokio::join!(front.run(claim("src")), back.run(claim("src/api.rs")));
    assert_eq!(a.is_ok() as u8 + b.is_ok() as u8, 1);
    let refused = a.err().or(b.err()).unwrap();
    assert!(matches!(refused, RoomError::ClaimOverlap(_)));
}

#[tokio::test]
async fn wrong_tokens_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(&db(&dir), None).await;
    let front = Client::create(&hub).await;
    let other = Client::create(&hub).await;
    let room = front.room.as_str();
    let join_token = front.join_token.clone().unwrap();
    let member_token = front.member_token.clone().unwrap();
    let resume = |room: &str, token: &Secret| Hello::Resume {
        room: room.into(),
        member_token: token.clone(),
    };
    for (why, hello) in [
        ("empty token", join(room, Secret("".into()), "eve")),
        ("made-up token", join(room, Secret("0".repeat(64)), "eve")),
        (
            "member token to join",
            join(room, member_token.clone(), "eve"),
        ),
        (
            "unknown room",
            join("todo-00000000", join_token.clone(), "eve"),
        ),
        (
            "another room's token",
            join(&other.room, join_token.clone(), "eve"),
        ),
        ("join token to resume", resume(room, &join_token)),
        ("another room's member", resume(&other.room, &member_token)),
    ] {
        let refused = Client::connect(&hub, hello).await.err();
        assert_eq!(refused, Some(RoomError::Unauthorized), "{why}");
    }
    let taken = front.join(&hub, "Frontend").await.err();
    assert!(matches!(taken, Some(RoomError::Invalid(_))));
}

#[tokio::test]
async fn a_restart_keeps_the_room_and_the_members() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(&db(&dir), None).await;
    let mut front = Client::create(&hub).await;
    let mut back = front.join(&hub, "backend").await.unwrap();
    front.run(claim("web")).await.unwrap();
    front.run(send("backend", "need userId")).await.unwrap();
    back.until(|c| c.state.seq == front.state.seq).await;
    hub.task.abort();
    assert!(hub.task.await.unwrap_err().is_cancelled());

    let hub = Hub::start(&db(&dir), None).await;
    let mut again = Client::connect(&hub, back.resume()).await.unwrap();
    assert_eq!(again.you, back.you);
    assert_eq!(again.state, back.state.snapshot_for(back.you));
    assert_eq!(again.state.unread(back.you).count(), 1);
    assert!(again.member_token.is_none(), "tokens are shown only once");
    let refused = again.run(claim("web/app.ts")).await;
    assert!(matches!(refused, Err(RoomError::ClaimOverlap(_))));
    let events = again.run(claim("api")).await.unwrap();
    assert_eq!(events[0].seq, back.state.seq + 1);
}

#[tokio::test]
async fn the_database_holds_no_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(&db(&dir), None).await;
    let mut front = Client::create(&hub).await;
    front.run(send("all", "findable")).await.unwrap();
    let mut stored = Vec::new();
    for file in std::fs::read_dir(dir.path()).unwrap() {
        stored.extend(std::fs::read(file.unwrap().path()).unwrap());
    }
    let contains = |text: &str| stored.windows(text.len()).any(|w| w == text.as_bytes());
    assert!(contains("findable"), "the search itself works");
    assert!(!contains(&front.join_token.unwrap().0));
    assert!(!contains(&front.member_token.unwrap().0));
}

#[tokio::test]
async fn presence_follows_connections() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(&db(&dir), None).await;
    let mut front = Client::create(&hub).await;
    let back = front.join(&hub, "backend").await.unwrap();
    let ids = [front.you, back.you];
    front.until(|c| c.online == ids).await;
    drop(back);
    front.until(|c| c.online == ids[..1]).await;
}

#[tokio::test]
async fn bad_input_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(&db(&dir), None).await;

    let mut front = Client::create(&hub).await;
    front.socket.send(Message::text("{nonsense")).await.unwrap();
    front.until(|c| !c.online.is_empty()).await;
    let reply = front.step().await;
    assert!(matches!(reply, ServerFrame::Error { id: None, .. }));
    front.run(claim("web")).await.unwrap(); // still connected

    let huge = "x".repeat(MAX_CLIENT_FRAME_BYTES + 1);
    // The hub may close while this is still being sent, so either is fine.
    let _ = front.socket.send(Message::text(huge)).await;
    assert_eq!(next_frame(&mut front.socket).await, None);

    let (mut socket, _) = connect_async(&hub.url).await.unwrap();
    socket.send(Message::text("not a hello")).await.unwrap();
    let reply = next_frame(&mut socket).await;
    assert!(matches!(reply, Some(ServerFrame::Error { .. })));
    assert_eq!(next_frame(&mut socket).await, None);
}

#[tokio::test]
async fn browsers_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::start(&db(&dir), None).await;
    let mut request = hub.url.as_str().into_client_request().unwrap();
    let origin = "https://evil.example".parse().unwrap();
    request.headers_mut().insert("origin", origin);
    let error = connect_async(request).await.unwrap_err().to_string();
    assert!(error.contains("403"), "{error}");
}

#[tokio::test]
async fn a_public_hub_needs_a_create_key() {
    let dir = tempfile::tempdir().unwrap();
    let serve_on = async |address: &str, key: Option<&str>| {
        let listener = TcpListener::bind(address).await.unwrap();
        let config = Config {
            database: db(&dir),
            create_key: key.map(|k| Secret(k.into())),
        };
        serve(listener, config).await.unwrap_err()
    };
    let open = serve_on("0.0.0.0:0", None).await;
    assert!(matches!(open, HubError::CreateKeyRequired(_)));
    let short = serve_on("127.0.0.1:0", Some("short")).await;
    assert!(matches!(short, HubError::CreateKeyTooShort));

    let key = "a-long-enough-key";
    let hub = Hub::start(&db(&dir), Some(key)).await;
    for wrong in [None, Some("a-long-enough-kez")] {
        let refused = Client::connect(&hub, create("eve", wrong)).await.err();
        assert_eq!(refused, Some(RoomError::Unauthorized));
    }
    let front = Client::connect(&hub, create("frontend", Some(key))).await;
    front.unwrap().join(&hub, "backend").await.unwrap();
}
