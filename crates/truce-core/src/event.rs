use serde::{Deserialize, Serialize};

use crate::{Change, MemberId};

/// One entry in a room's append-only log.
///
/// An event that creates something also names it: the new claim, message,
/// proposal or member has the event's `seq` as its id and `actor` as its owner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// Starts at 1 and has no gaps within a room.
    pub seq: u64,
    pub at_ms: i64,
    pub actor: MemberId,
    pub kind: EventKind,
}

// Externally tagged on purpose, here and in `protocol`: serde's internal tags
// buffer content, which breaks maps with integer keys.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    RoomCreated {
        name: String,
    },
    MemberJoined {
        name: String,
        tool: String,
    },
    WorkAnnounced {
        text: String,
    },
    Claimed {
        patterns: Vec<String>,
        note: Option<String>,
    },
    Released {
        claim_ids: Vec<u64>,
    },
    MessageSent {
        to: Recipient,
        body: String,
        reply_to: Option<u64>,
    },
    InboxRead {
        up_to: u64,
    },
    ProposalOpened {
        summary: String,
        changes: Vec<Change>,
        voters: Vec<MemberId>,
    },
    ProposalAnswered {
        proposal_id: u64,
        accept: bool,
        reason: Option<String>,
    },
    /// The proposal ended without changing the contract.
    ProposalClosed {
        proposal_id: u64,
        outcome: Outcome,
    },
    /// The proposal was accepted and its changes are now in the contract.
    ContractChanged {
        proposal_id: u64,
        version: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recipient {
    All,
    Member(MemberId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Rejected,
    Withdrawn,
    /// Another change got there first, so it must be proposed again.
    Stale,
}
