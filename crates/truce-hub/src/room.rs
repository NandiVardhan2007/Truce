use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use axum::extract::ws::Utf8Bytes;
use tokio::sync::{Mutex, mpsc};
use truce_core::{
    Event, EventKind, Hello, MemberId, Request, RoomError, RoomState, Secret, ServerFrame,
};

use crate::{
    store::{Store, StoredRoom},
    token::{TokenHash, new_token, random_hex},
};

/// How long a member must be gone before others may release its claims.
const LONG_OFFLINE: Duration = Duration::from_secs(30 * 60);
/// Frames that may wait for a slow client before it is disconnected. It gets a
/// fresh snapshot when it reconnects, so nothing is lost.
const OUTBOX_FRAMES: usize = 256;

pub type Outbox = mpsc::Receiver<Utf8Bytes>;

pub struct Rooms {
    store: Arc<Store>,
    create_key: Option<TokenHash>,
    // shortcut: rooms stay loaded until the hub stops; unload idle ones if a
    // hub ever serves many teams.
    open: Mutex<HashMap<String, Arc<Room>>>,
}

pub struct Room {
    id: String,
    store: Arc<Store>,
    /// Held while a command is checked, saved and sent out. That is what gives
    /// every member the same events in the same order.
    live: Mutex<Live>,
}

struct Live {
    stored: StoredRoom,
    connections: HashMap<u64, Connection>,
    next_connection: u64,
    offline_since: BTreeMap<MemberId, Instant>,
}

struct Connection {
    member: MemberId,
    outbox: mpsc::Sender<Utf8Bytes>,
}

/// A member's authenticated connection to a room.
pub struct Session {
    pub room: Arc<Room>,
    pub member: MemberId,
    connection: u64,
}

impl Rooms {
    pub fn new(store: Store, create_key: Option<Secret>) -> Self {
        Self {
            store: Arc::new(store),
            create_key: create_key.as_ref().map(TokenHash::of),
            open: Mutex::default(),
        }
    }

    /// Checks a client's first frame and connects it. Its welcome is already in
    /// the outbox when this returns.
    pub async fn enter(&self, hello: Hello) -> Result<(Session, Outbox), RoomError> {
        match hello {
            Hello::CreateRoom {
                name,
                member,
                tool,
                create_key,
            } => {
                if let Some(expected) = &self.create_key
                    && !create_key.is_some_and(|key| expected.matches(&key))
                {
                    return Err(RoomError::Unauthorized);
                }
                self.create(&name, &member, &tool).await
            }
            Hello::Join {
                room,
                token,
                member,
                tool,
            } => self.find(&room).await?.join(&token, &member, &tool).await,
            Hello::Resume { room, member_token } => {
                self.find(&room).await?.resume(&member_token).await
            }
        }
    }

    async fn create(
        &self,
        name: &str,
        member: &str,
        tool: &str,
    ) -> Result<(Session, Outbox), RoomError> {
        let mut state = RoomState::new();
        let kinds = [
            RoomState::decide_create(name)?,
            state.decide_join(member, tool)?,
        ];
        // The creator joins with event 2, so that is its id.
        let events = number(&state, 2, kinds);
        for event in &events {
            state.apply(event).map_err(internal)?;
        }
        let suffix = random_hex(4).map_err(internal)?;
        let id = format!("{}-{suffix}", state.name);
        let join_token = new_token().map_err(internal)?;
        let member_token = new_token().map_err(internal)?;
        let join_hash = TokenHash::of(&join_token);
        let member_hash = TokenHash::of(&member_token);
        self.store
            .create_room(&id, join_hash, (2, member_hash), &events)
            .await
            .map_err(internal)?;

        let stored = StoredRoom {
            join_hash,
            member_hashes: BTreeMap::from([(2, member_hash)]),
            state,
        };
        let room = Arc::new(Room::new(id.clone(), self.store.clone(), stored));
        self.open.lock().await.insert(id, room.clone());
        let mut live = room.live.lock().await;
        Ok(room.connect(&mut live, 2, Some(member_token), Some(join_token)))
    }

    /// An unknown room gives the same error as a wrong token, so room ids can't
    /// be probed.
    async fn find(&self, id: &str) -> Result<Arc<Room>, RoomError> {
        let mut open = self.open.lock().await;
        if let Some(room) = open.get(id) {
            return Ok(room.clone());
        }
        let stored = self.store.load(id).await.map_err(internal)?;
        let stored = stored.ok_or(RoomError::Unauthorized)?;
        let room = Arc::new(Room::new(id.to_owned(), self.store.clone(), stored));
        open.insert(id.to_owned(), room.clone());
        Ok(room)
    }
}

impl Room {
    fn new(id: String, store: Arc<Store>, stored: StoredRoom) -> Self {
        let now = Instant::now();
        let offline_since = stored.state.members.keys().map(|id| (*id, now)).collect();
        Self {
            id,
            store,
            live: Mutex::new(Live {
                stored,
                connections: HashMap::new(),
                next_connection: 0,
                offline_since,
            }),
        }
    }

    async fn join(
        self: Arc<Self>,
        token: &Secret,
        name: &str,
        tool: &str,
    ) -> Result<(Session, Outbox), RoomError> {
        let mut live = self.live.lock().await;
        if !live.stored.join_hash.matches(token) {
            return Err(RoomError::Unauthorized);
        }
        let joined = live.stored.state.decide_join(name, tool)?;
        let member = live.stored.state.seq + 1;
        let member_token = new_token().map_err(internal)?;
        let hash = TokenHash::of(&member_token);
        self.record(&mut live, member, Some(hash), [joined]).await?;
        live.stored.member_hashes.insert(member, hash);
        Ok(self.connect(&mut live, member, Some(member_token), None))
    }

    async fn resume(self: Arc<Self>, token: &Secret) -> Result<(Session, Outbox), RoomError> {
        let mut live = self.live.lock().await;
        // Checks every member, so timing doesn't show which one matched.
        let mut found = None;
        for (id, hash) in &live.stored.member_hashes {
            if hash.matches(token) {
                found = Some(*id);
            }
        }
        let member = found.ok_or(RoomError::Unauthorized)?;
        Ok(self.connect(&mut live, member, None, None))
    }

    fn connect(
        self: &Arc<Self>,
        live: &mut Live,
        member: MemberId,
        member_token: Option<Secret>,
        join_token: Option<Secret>,
    ) -> (Session, Outbox) {
        let (outbox, receiver) = mpsc::channel(OUTBOX_FRAMES);
        let connection = live.next_connection;
        live.next_connection += 1;
        live.offline_since.remove(&member);
        live.connections
            .insert(connection, Connection { member, outbox });
        let welcome = ServerFrame::Welcome {
            room: self.id.clone(),
            you: member,
            member_token,
            join_token,
            snapshot: Box::new(live.stored.state.snapshot_for(member)),
        };
        live.send(connection, &welcome);
        live.broadcast_presence();
        let session = Session {
            room: self.clone(),
            member,
            connection,
        };
        (session, receiver)
    }

    /// Saves events first, then applies them and sends them to everyone.
    async fn record(
        &self,
        live: &mut Live,
        actor: MemberId,
        new_member: Option<TokenHash>,
        kinds: impl IntoIterator<Item = EventKind>,
    ) -> Result<Vec<Event>, RoomError> {
        let events = number(&live.stored.state, actor, kinds);
        self.store
            .append(&self.id, new_member.map(|hash| (actor, hash)), &events)
            .await
            .map_err(internal)?;
        for event in &events {
            live.stored.state.apply(event).map_err(internal)?;
            live.broadcast(&ServerFrame::Event(event.clone()));
        }
        Ok(events)
    }
}

impl Session {
    /// Runs one command. The reply goes to the outbox, after its events.
    pub async fn run(&self, request: Request) {
        let mut live = self.room.live.lock().await;
        let id = request.id;
        let long_offline = live.long_offline(Instant::now());
        let decided = live
            .stored
            .state
            .decide(self.member, request.command, &long_offline);
        let result = match decided {
            Ok(kinds) => self.room.record(&mut live, self.member, None, kinds).await,
            Err(error) => Err(error),
        };
        let reply = match result {
            Ok(events) => ServerFrame::Ok { id, events },
            Err(error) => ServerFrame::Error {
                id: Some(id),
                error,
            },
        };
        live.send(self.connection, &reply);
    }

    pub async fn leave(self) {
        let mut live = self.room.live.lock().await;
        live.connections.remove(&self.connection);
        if !live.connections.values().any(|c| c.member == self.member) {
            live.offline_since.insert(self.member, Instant::now());
            live.broadcast_presence();
        }
    }
}

impl Live {
    fn long_offline(&self, now: Instant) -> Vec<MemberId> {
        self.offline_since
            .iter()
            .filter(|(_, since)| now.duration_since(**since) >= LONG_OFFLINE)
            .map(|(id, _)| *id)
            .collect()
    }

    fn broadcast_presence(&mut self) {
        let mut online: Vec<_> = self.connections.values().map(|c| c.member).collect();
        online.sort_unstable();
        online.dedup();
        self.broadcast(&ServerFrame::Presence { online });
    }

    fn broadcast(&mut self, frame: &ServerFrame) {
        if let Some(text) = encode(frame) {
            // Dropping a full outbox ends that connection's task.
            self.connections
                .retain(|_, c| c.outbox.try_send(text.clone()).is_ok());
        }
    }

    fn send(&mut self, connection: u64, frame: &ServerFrame) {
        if let Some(text) = encode(frame)
            && let Some(c) = self.connections.get(&connection)
            && c.outbox.try_send(text).is_err()
        {
            self.connections.remove(&connection);
        }
    }
}

pub fn encode(frame: &ServerFrame) -> Option<Utf8Bytes> {
    serde_json::to_string(frame)
        .inspect_err(|error| tracing::error!(%error, "can't encode a frame"))
        .ok()
        .map(Utf8Bytes::from)
}

fn number(
    state: &RoomState,
    actor: MemberId,
    kinds: impl IntoIterator<Item = EventKind>,
) -> Vec<Event> {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    let at_ms = since_epoch.map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    (state.seq + 1..)
        .zip(kinds)
        .map(|(seq, kind)| Event {
            seq,
            at_ms,
            actor,
            kind,
        })
        .collect()
}

/// Logs the details here and tells the client only that something failed.
fn internal(error: impl std::fmt::Display) -> RoomError {
    tracing::error!(%error, "hub error");
    RoomError::Internal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn members_count_as_long_offline_after_the_limit() {
        let now = Instant::now();
        let live = Live {
            stored: StoredRoom {
                join_hash: TokenHash([0; 32]),
                member_hashes: BTreeMap::new(),
                state: RoomState::new(),
            },
            connections: HashMap::new(),
            next_connection: 0,
            offline_since: BTreeMap::from([(2, now)]),
        };
        let second = Duration::from_secs(1);
        assert!(live.long_offline(now + LONG_OFFLINE - second).is_empty());
        assert_eq!(live.long_offline(now + LONG_OFFLINE), [2]);
    }
}
