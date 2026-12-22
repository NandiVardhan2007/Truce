//! JSON messages between a client and the hub, one per WebSocket text frame.

use serde::{Deserialize, Serialize};

use crate::{Change, Event, MemberId, RoomError, RoomState};

/// The largest frame the hub accepts from a client.
pub const MAX_CLIENT_FRAME_BYTES: usize = 256 * 1024;

/// A token. Its `Debug` output hides the value so it can't end up in logs.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

/// The first frame on every connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Hello {
    CreateRoom {
        name: String,
        member: String,
        tool: String,
        /// Needed only when the hub is open to other machines.
        create_key: Option<Secret>,
    },
    Join {
        room: String,
        token: Secret,
        member: String,
        tool: String,
    },
    Resume {
        room: String,
        member_token: Secret,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Chosen by the client and repeated in the reply.
    pub id: u64,
    pub command: Command,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Command {
    Announce {
        text: String,
    },
    Claim {
        patterns: Vec<String>,
        note: Option<String>,
    },
    /// `None` releases all of the sender's claims.
    Release {
        claim_ids: Option<Vec<u64>>,
    },
    /// `to` is a member name or `all`.
    Send {
        to: String,
        body: String,
        reply_to: Option<u64>,
    },
    ReadInbox {
        up_to: u64,
    },
    /// `affected` names who must accept; `None` means everyone else.
    Propose {
        summary: String,
        changes: Vec<Change>,
        affected: Option<Vec<String>>,
    },
    Respond {
        proposal_id: u64,
        decision: Decision,
        reason: Option<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Accept,
    Reject,
    /// Only for the member who made the proposal.
    Withdraw,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerFrame {
    Welcome {
        room: String,
        you: MemberId,
        /// Sent once, to a member who just joined.
        member_token: Option<Secret>,
        /// Sent once, to the member who created the room.
        join_token: Option<Secret>,
        snapshot: Box<RoomState>,
    },
    Event(Event),
    /// Who is connected now. Not logged, because it isn't history.
    Presence {
        online: Vec<MemberId>,
    },
    /// The command worked and led to these events, already sent as `Event`s.
    Ok {
        id: u64,
        events: Vec<Event>,
    },
    /// `id` is missing when the failure isn't about one request.
    Error {
        id: Option<u64>,
        error: RoomError,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_hides_tokens() {
        let hello = Hello::Resume {
            room: "r".into(),
            member_token: Secret("hunter2".into()),
        };
        assert!(!format!("{hello:?}").contains("hunter2"));
        assert!(serde_json::to_string(&hello).unwrap().contains("hunter2"));
    }
}
