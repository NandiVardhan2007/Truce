//! Shared types and rules for Truce. No I/O: the hub and every client run the
//! same code over the same events, so they always agree on the room's state.

pub mod contract;
pub mod error;
pub mod event;
pub mod pattern;
pub mod protocol;
pub mod room;

pub use contract::{Change, Contract, Target};
pub use error::{Overlap, RoomError};
pub use event::{Event, EventKind, Outcome, Recipient};
pub use protocol::{Command, Decision, Hello, Request, Secret, ServerFrame};
pub use room::{Claim, Member, Message, Proposal, RoomState, Vote};

pub type MemberId = u64;
