//! A room's state and rules. The hub calls [`RoomState::decide`] to turn a
//! command into events, and everyone calls [`RoomState::apply`] on each event.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    Change, Command, Contract, Decision, Event, EventKind, MemberId, Outcome, Overlap, Recipient,
    RoomError, contract, error::invalid, pattern,
};

const MAX_MEMBERS: usize = 32;
const MAX_NAME_CHARS: usize = 32;
const MAX_LINE_CHARS: usize = 500;
const MAX_MESSAGE_BYTES: usize = 16 * 1024;
const MAX_PATTERNS_PER_MEMBER: usize = 200;
const MAX_CHANGES: usize = 100;
const MAX_OPEN_PROPOSALS: usize = 50;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomState {
    pub name: String,
    /// The last applied event.
    pub seq: u64,
    pub members: BTreeMap<MemberId, Member>,
    pub claims: BTreeMap<u64, Claim>,
    // shortcut: messages stay in memory for the room's life; prune the ones
    // everybody has read if rooms start to outlive a hackathon.
    pub messages: Vec<Message>,
    pub contract: Contract,
    /// Open proposals only.
    pub proposals: BTreeMap<u64, Proposal>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: MemberId,
    pub name: String,
    pub tool: String,
    pub working_on: Option<String>,
    pub read_up_to: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Claim {
    pub id: u64,
    pub member: MemberId,
    pub patterns: Vec<String>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: u64,
    pub at_ms: i64,
    pub from: MemberId,
    pub to: Recipient,
    pub body: String,
    pub reply_to: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub id: u64,
    pub from: MemberId,
    pub summary: String,
    pub base_version: u64,
    pub changes: Vec<Change>,
    pub voters: Vec<MemberId>,
    pub votes: Vec<Vote>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Vote {
    pub member: MemberId,
    pub accept: bool,
    pub reason: Option<String>,
}

impl Proposal {
    pub fn awaits(&self, member: MemberId) -> bool {
        self.voters.contains(&member) && !self.votes.iter().any(|v| v.member == member)
    }
}

/// The log is damaged or an event was missed, so the state can't be trusted.
#[derive(Debug, PartialEq, Eq, Error)]
#[error("expected event {expected}, got {got}")]
pub struct OutOfOrder {
    pub expected: u64,
    pub got: u64,
}

impl RoomState {
    /// A room before its first event.
    pub fn new() -> Self {
        Self {
            name: String::new(),
            seq: 0,
            members: BTreeMap::new(),
            claims: BTreeMap::new(),
            messages: Vec::new(),
            contract: Contract::empty(""),
            proposals: BTreeMap::new(),
        }
    }

    pub fn member_named(&self, name: &str) -> Option<&Member> {
        self.members
            .values()
            .find(|m| m.name.eq_ignore_ascii_case(name.trim()))
    }

    /// Messages for `member` that it hasn't read, oldest first.
    pub fn unread(&self, member: MemberId) -> impl Iterator<Item = &Message> {
        let read_up_to = self.members.get(&member).map_or(0, |m| m.read_up_to);
        self.messages.iter().filter(move |m| {
            let for_member = match m.to {
                Recipient::All => m.from != member,
                Recipient::Member(to) => to == member,
            };
            // Messages from before a member joined aren't news to it.
            for_member && m.id > read_up_to.max(member)
        })
    }

    /// Open proposals that still need this member's answer.
    pub fn awaiting(&self, member: MemberId) -> impl Iterator<Item = &Proposal> {
        self.proposals.values().filter(move |p| p.awaits(member))
    }

    /// The state to send a connecting member, without messages it doesn't need.
    pub fn snapshot_for(&self, member: MemberId) -> Self {
        Self {
            messages: self.unread(member).cloned().collect(),
            name: self.name.clone(),
            seq: self.seq,
            members: self.members.clone(),
            claims: self.claims.clone(),
            contract: self.contract.clone(),
            proposals: self.proposals.clone(),
        }
    }

    /// Checks a new room's name and returns its first event.
    pub fn decide_create(name: &str) -> Result<EventKind, RoomError> {
        Ok(EventKind::RoomCreated {
            name: identifier(name, "room name")?,
        })
    }

    /// Checks a new member. The event's `actor` must be its own `seq`.
    pub fn decide_join(&self, name: &str, tool: &str) -> Result<EventKind, RoomError> {
        let name = identifier(name, "member name")?;
        let tool = identifier(tool, "tool name")?;
        if name.eq_ignore_ascii_case("all") {
            return invalid("`all` is reserved for messages to everyone");
        }
        if self.member_named(&name).is_some() {
            return invalid(format!("the name `{name}` is already taken in this room"));
        }
        if self.members.len() >= MAX_MEMBERS {
            return invalid(format!("the room is full ({MAX_MEMBERS} members)"));
        }
        Ok(EventKind::MemberJoined { name, tool })
    }

    /// Checks a command and returns the events it causes, in order, to be given
    /// the next `seq` numbers. `long_offline` lists members gone long enough
    /// for others to release their claims.
    pub fn decide(
        &self,
        actor: MemberId,
        command: Command,
        long_offline: &[MemberId],
    ) -> Result<Vec<EventKind>, RoomError> {
        if !self.members.contains_key(&actor) {
            return Err(RoomError::Unauthorized);
        }
        match command {
            Command::Announce { text } => Ok(vec![EventKind::WorkAnnounced {
                text: line(&text, "text")?,
            }]),
            Command::Claim { patterns, note } => self.decide_claim(actor, &patterns, note),
            Command::Release { claim_ids } => self.decide_release(actor, claim_ids, long_offline),
            Command::Send { to, body, reply_to } => self.decide_send(&to, body, reply_to),
            Command::ReadInbox { up_to } => {
                if up_to > self.seq {
                    return invalid("can't mark future messages as read");
                }
                Ok(vec![EventKind::InboxRead { up_to }])
            }
            Command::Propose {
                summary,
                changes,
                affected,
            } => self.decide_propose(actor, &summary, changes, affected),
            Command::Respond {
                proposal_id,
                decision,
                reason,
            } => self.decide_respond(actor, proposal_id, decision, reason),
        }
    }

    fn decide_claim(
        &self,
        actor: MemberId,
        patterns: &[String],
        note: Option<String>,
    ) -> Result<Vec<EventKind>, RoomError> {
        let mine = self.claims.values().filter(|c| c.member == actor);
        let held: usize = mine.map(|c| c.patterns.len()).sum();
        if patterns.is_empty() || held + patterns.len() > MAX_PATTERNS_PER_MEMBER {
            return invalid(format!(
                "claim at least one pattern, and at most {MAX_PATTERNS_PER_MEMBER} in total"
            ));
        }
        let patterns = patterns
            .iter()
            .map(|p| pattern::normalize(p))
            .collect::<Result<Vec<_>, _>>()?;

        let mut overlaps = Vec::new();
        for claim in self.claims.values().filter(|c| c.member != actor) {
            for theirs in &claim.patterns {
                for ours in patterns.iter().filter(|p| pattern::overlaps(p, theirs)) {
                    overlaps.push(Overlap {
                        pattern: ours.clone(),
                        held_by: self.name_of(claim.member),
                        their_pattern: theirs.clone(),
                    });
                }
            }
        }
        if !overlaps.is_empty() {
            return Err(RoomError::ClaimOverlap(overlaps));
        }
        Ok(vec![EventKind::Claimed {
            patterns,
            note: note.map(|n| line(&n, "note")).transpose()?,
        }])
    }

    fn decide_release(
        &self,
        actor: MemberId,
        claim_ids: Option<Vec<u64>>,
        long_offline: &[MemberId],
    ) -> Result<Vec<EventKind>, RoomError> {
        let claim_ids = match claim_ids {
            None => {
                let mine = self.claims.values().filter(|c| c.member == actor);
                mine.map(|c| c.id).collect()
            }
            Some(mut ids) => {
                ids.sort_unstable();
                ids.dedup();
                for id in &ids {
                    let Some(claim) = self.claims.get(id) else {
                        return Err(RoomError::NotFound(format!("claim {id}")));
                    };
                    if claim.member != actor && !long_offline.contains(&claim.member) {
                        return Err(RoomError::NotAllowed(format!(
                            "claim {id} belongs to {}; ask them to release it",
                            self.name_of(claim.member)
                        )));
                    }
                }
                ids
            }
        };
        if claim_ids.is_empty() {
            return Ok(vec![]);
        }
        Ok(vec![EventKind::Released { claim_ids }])
    }

    fn decide_send(
        &self,
        to: &str,
        body: String,
        reply_to: Option<u64>,
    ) -> Result<Vec<EventKind>, RoomError> {
        let to = if to.trim().eq_ignore_ascii_case("all") {
            Recipient::All
        } else {
            Recipient::Member(self.require_member(to)?)
        };
        if body.trim().is_empty() || body.len() > MAX_MESSAGE_BYTES {
            return invalid(format!(
                "a message must have 1 to {MAX_MESSAGE_BYTES} bytes"
            ));
        }
        if let Some(id) = reply_to
            && !self.messages.iter().any(|m| m.id == id)
        {
            return Err(RoomError::NotFound(format!("message {id}")));
        }
        Ok(vec![EventKind::MessageSent { to, body, reply_to }])
    }

    fn decide_propose(
        &self,
        actor: MemberId,
        summary: &str,
        changes: Vec<Change>,
        affected: Option<Vec<String>>,
    ) -> Result<Vec<EventKind>, RoomError> {
        let summary = line(summary, "summary")?;
        if changes.len() > MAX_CHANGES {
            return invalid(format!("a proposal can have at most {MAX_CHANGES} changes"));
        }
        if self.proposals.len() >= MAX_OPEN_PROPOSALS {
            return invalid("too many open proposals; answer or withdraw some first");
        }
        let changes = contract::normalize(changes)?;
        let new_doc = contract::apply(&self.contract.doc, &changes);
        contract::validate(&new_doc)?;
        if new_doc == self.contract.doc {
            return invalid("the proposal doesn't change the contract");
        }

        let others = self.members.keys().copied().filter(|id| *id != actor);
        let voters: Vec<MemberId> = match affected {
            None => others.collect(),
            Some(names) => {
                let mut ids = names
                    .iter()
                    .map(|name| self.require_member(name))
                    .collect::<Result<Vec<_>, _>>()?;
                ids.retain(|id| *id != actor);
                ids.sort_unstable();
                ids.dedup();
                if ids.is_empty() && self.members.len() > 1 {
                    return invalid("`affected` must name at least one other member");
                }
                ids
            }
        };

        let agreed = voters.is_empty();
        let mut events = vec![EventKind::ProposalOpened {
            summary,
            changes: changes.clone(),
            voters,
        }];
        if agreed {
            let proposal_id = self.seq + 1;
            events.extend(self.accepted(proposal_id, &changes));
        }
        Ok(events)
    }

    fn decide_respond(
        &self,
        actor: MemberId,
        proposal_id: u64,
        decision: Decision,
        reason: Option<String>,
    ) -> Result<Vec<EventKind>, RoomError> {
        let Some(proposal) = self.proposals.get(&proposal_id) else {
            return Err(RoomError::NotFound(format!("open proposal {proposal_id}")));
        };
        let reason = reason.map(|r| line(&r, "reason")).transpose()?;
        let accept = match decision {
            Decision::Withdraw if proposal.from == actor => {
                return Ok(vec![EventKind::ProposalClosed {
                    proposal_id,
                    outcome: Outcome::Withdrawn,
                }]);
            }
            Decision::Withdraw => {
                return Err(RoomError::NotAllowed(
                    "only the proposer can withdraw a proposal".into(),
                ));
            }
            Decision::Accept => true,
            Decision::Reject => false,
        };
        if !proposal.awaits(actor) {
            return Err(RoomError::NotAllowed(format!(
                "proposal {proposal_id} isn't waiting for your answer"
            )));
        }

        let mut events = vec![EventKind::ProposalAnswered {
            proposal_id,
            accept,
            reason: reason.clone(),
        }];
        if !accept {
            let why = reason.map_or(String::new(), |r| format!(": {r}"));
            events.extend(close(
                proposal,
                Outcome::Rejected,
                &format!("was rejected{why}"),
            ));
        } else if proposal.votes.len() + 1 == proposal.voters.len() {
            // Accepted by all, but other changes since may have broken it, for
            // example by removing a schema it uses.
            let new_doc = contract::apply(&self.contract.doc, &proposal.changes);
            match contract::validate(&new_doc) {
                Err(error) => events.extend(close(
                    proposal,
                    Outcome::Stale,
                    &format!("no longer fits the contract: {error}"),
                )),
                Ok(()) => {
                    events.extend(self.accepted(proposal_id, &proposal.changes));
                    events.push(notice(
                        Recipient::All,
                        format!(
                            "Proposal {proposal_id} ({}) was accepted. The contract is now version {}.",
                            proposal.summary,
                            self.contract.version + 1
                        ),
                    ));
                }
            }
        }
        Ok(events)
    }

    /// Changes the contract and closes open proposals for the same parts.
    fn accepted(&self, proposal_id: u64, changes: &[Change]) -> Vec<EventKind> {
        let clashes = |p: &&Proposal| {
            p.id != proposal_id
                && p.changes
                    .iter()
                    .any(|theirs| changes.iter().any(|c| c.target == theirs.target))
        };
        let mut events = vec![EventKind::ContractChanged {
            proposal_id,
            version: self.contract.version + 1,
        }];
        for proposal in self.proposals.values().filter(clashes) {
            let why =
                format!("is out of date because proposal {proposal_id} changed the same part");
            events.extend(close(proposal, Outcome::Stale, &why));
        }
        events
    }

    fn require_member(&self, name: &str) -> Result<MemberId, RoomError> {
        match self.member_named(name) {
            Some(member) => Ok(member.id),
            None => {
                let names: Vec<_> = self.members.values().map(|m| m.name.as_str()).collect();
                Err(RoomError::NotFound(format!(
                    "member `{}`; the room has: {}",
                    name.trim(),
                    names.join(", ")
                )))
            }
        }
    }

    pub fn name_of(&self, member: MemberId) -> String {
        self.members
            .get(&member)
            .map_or_else(|| format!("member {member}"), |m| m.name.clone())
    }

    /// Applies the next event. Events are facts, so they aren't checked again.
    pub fn apply(&mut self, event: &Event) -> Result<(), OutOfOrder> {
        let expected = self.seq + 1;
        if event.seq != expected {
            return Err(OutOfOrder {
                expected,
                got: event.seq,
            });
        }
        self.seq = event.seq;
        let (id, actor) = (event.seq, event.actor);
        match event.kind.clone() {
            EventKind::RoomCreated { name } => {
                self.contract = Contract::empty(&name);
                self.name = name;
            }
            EventKind::MemberJoined { name, tool } => {
                self.members.insert(
                    id,
                    Member {
                        id,
                        name,
                        tool,
                        working_on: None,
                        read_up_to: 0,
                    },
                );
            }
            EventKind::WorkAnnounced { text } => {
                if let Some(member) = self.members.get_mut(&actor) {
                    member.working_on = Some(text);
                }
            }
            EventKind::Claimed { patterns, note } => {
                self.claims.insert(
                    id,
                    Claim {
                        id,
                        member: actor,
                        patterns,
                        note,
                    },
                );
            }
            EventKind::Released { claim_ids } => {
                self.claims.retain(|id, _| !claim_ids.contains(id));
            }
            EventKind::MessageSent { to, body, reply_to } => self.messages.push(Message {
                id,
                at_ms: event.at_ms,
                from: actor,
                to,
                body,
                reply_to,
            }),
            EventKind::InboxRead { up_to } => {
                if let Some(member) = self.members.get_mut(&actor) {
                    member.read_up_to = member.read_up_to.max(up_to);
                }
            }
            EventKind::ProposalOpened {
                summary,
                changes,
                voters,
            } => {
                self.proposals.insert(
                    id,
                    Proposal {
                        id,
                        from: actor,
                        summary,
                        base_version: self.contract.version,
                        changes,
                        voters,
                        votes: Vec::new(),
                    },
                );
            }
            EventKind::ProposalAnswered {
                proposal_id,
                accept,
                reason,
            } => {
                if let Some(proposal) = self.proposals.get_mut(&proposal_id) {
                    proposal.votes.push(Vote {
                        member: actor,
                        accept,
                        reason,
                    });
                }
            }
            EventKind::ProposalClosed { proposal_id, .. } => {
                self.proposals.remove(&proposal_id);
            }
            EventKind::ContractChanged {
                proposal_id,
                version,
            } => {
                if let Some(proposal) = self.proposals.remove(&proposal_id) {
                    self.contract.doc = contract::apply(&self.contract.doc, &proposal.changes);
                    self.contract.version = version;
                }
            }
        }
        Ok(())
    }
}

impl Default for RoomState {
    fn default() -> Self {
        Self::new()
    }
}

/// Closes a proposal and tells its author why. The inbox is the only place an
/// AI is sure to look, so outcomes have to arrive as messages.
fn close(proposal: &Proposal, outcome: Outcome, why: &str) -> [EventKind; 2] {
    let closed = EventKind::ProposalClosed {
        proposal_id: proposal.id,
        outcome,
    };
    let text = format!("Proposal {} ({}) {why}.", proposal.id, proposal.summary);
    [closed, notice(Recipient::Member(proposal.from), text)]
}

fn notice(to: Recipient, body: String) -> EventKind {
    EventKind::MessageSent {
        to,
        body: format!("[truce] {body}"),
        reply_to: None,
    }
}

/// A short name that is safe to print and to use in commands.
fn identifier(raw: &str, what: &str) -> Result<String, RoomError> {
    let name = raw.trim();
    let valid = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    if name.is_empty() || name.len() > MAX_NAME_CHARS || !name.chars().all(valid) {
        return invalid(format!(
            "{what} must be 1 to {MAX_NAME_CHARS} letters, digits, `-` or `_`"
        ));
    }
    Ok(name.to_owned())
}

/// A single line of text.
fn line(raw: &str, what: &str) -> Result<String, RoomError> {
    let text = raw.trim();
    let length = text.chars().count();
    if length == 0 || length > MAX_LINE_CHARS || text.chars().any(char::is_control) {
        return invalid(format!(
            "{what} must be one line of 1 to {MAX_LINE_CHARS} characters"
        ));
    }
    Ok(text.to_owned())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{ServerFrame, Target};

    /// A room that keeps its log, as the hub will.
    struct Room {
        state: RoomState,
        log: Vec<Event>,
    }

    impl Room {
        /// Creates a room and returns the ids of its members.
        fn with<const N: usize>(names: [&str; N]) -> (Self, [MemberId; N]) {
            let mut room = Self {
                state: RoomState::new(),
                log: vec![],
            };
            room.record(2, vec![RoomState::decide_create("todo").unwrap()]);
            let ids = names.map(|name| {
                let id = room.state.seq + 1;
                let joined = room.state.decide_join(name, "claude").unwrap();
                room.record(id, vec![joined]);
                id
            });
            (room, ids)
        }

        fn record(&mut self, actor: MemberId, kinds: Vec<EventKind>) {
            for kind in kinds {
                let event = Event {
                    seq: self.state.seq + 1,
                    at_ms: 0,
                    actor,
                    kind,
                };
                self.state.apply(&event).unwrap();
                self.log.push(event);
            }
        }

        /// Runs a command and returns the id of its first event.
        fn run(&mut self, actor: MemberId, command: Command) -> Result<u64, RoomError> {
            let first = self.state.seq + 1;
            let events = self.state.decide(actor, command, &[])?;
            self.record(actor, events);
            Ok(first)
        }

        fn inbox(&self, member: MemberId) -> Vec<&str> {
            self.state.unread(member).map(|m| m.body.as_str()).collect()
        }

        fn respond(
            &mut self,
            who: MemberId,
            id: u64,
            decision: Decision,
        ) -> Result<u64, RoomError> {
            self.run(
                who,
                Command::Respond {
                    proposal_id: id,
                    decision,
                    reason: Some("because".into()),
                },
            )
        }
    }

    fn claim(patterns: &[&str]) -> Command {
        Command::Claim {
            patterns: patterns.iter().map(|p| p.to_string()).collect(),
            note: None,
        }
    }

    fn send(to: &str, body: &str) -> Command {
        Command::Send {
            to: to.into(),
            body: body.into(),
            reply_to: None,
        }
    }

    fn change(path: &str, response: &str) -> Change {
        Change {
            target: Target::Operation {
                method: "POST".into(),
                path: path.into(),
            },
            value: Some(json!({ "responses": { "200": { "description": response } } })),
        }
    }

    fn propose(changes: Vec<Change>, affected: Option<&[&str]>) -> Command {
        Command::Propose {
            summary: "login".into(),
            changes,
            affected: affected.map(|names| names.iter().map(|n| n.to_string()).collect()),
        }
    }

    #[test]
    fn overlapping_claims_are_refused_until_released() {
        let (mut room, [front, back]) = Room::with(["frontend", "backend"]);
        let id = room.run(front, claim(&["web/"])).unwrap();
        room.run(front, claim(&["web/app.ts"])).unwrap(); // own overlap is fine
        let error = room.run(back, claim(&["api", "web/*.ts"])).unwrap_err();
        let RoomError::ClaimOverlap(overlaps) = &error else {
            panic!("unexpected {error:?}");
        };
        assert_eq!(overlaps.len(), 2);
        assert_eq!(overlaps[0].held_by, "frontend");
        assert_eq!(overlaps[0].their_pattern, "web");

        let release = |ids| Command::Release { claim_ids: ids };
        let refused = room.run(back, release(Some(vec![id])));
        assert!(matches!(refused, Err(RoomError::NotAllowed(_))));
        let missing = room.run(front, release(Some(vec![999])));
        assert!(matches!(missing, Err(RoomError::NotFound(_))));
        room.run(front, release(None)).unwrap();
        room.run(back, claim(&["web/*.ts"])).unwrap();
    }

    #[test]
    fn claims_of_long_offline_members_can_be_released() {
        let (mut room, [front, back]) = Room::with(["frontend", "backend"]);
        let id = room.run(front, claim(&["web"])).unwrap();
        let release = Command::Release {
            claim_ids: Some(vec![id]),
        };
        let events = room.state.decide(back, release, &[front]).unwrap();
        room.record(back, events);
        assert!(room.state.claims.is_empty());
    }

    #[test]
    fn messages_reach_only_their_recipients_until_read() {
        let (mut room, [front, back, ops]) = Room::with(["frontend", "backend", "ops"]);
        let first = room.run(front, send("Backend", "need userId")).unwrap();
        room.run(back, send("ALL", "done")).unwrap();
        assert_eq!(room.inbox(back), ["need userId"]);
        assert_eq!(room.inbox(front), ["done"]);
        assert_eq!(room.inbox(ops), ["done"]);
        assert_eq!(room.state.snapshot_for(ops).messages.len(), 1);

        room.run(back, Command::ReadInbox { up_to: first }).unwrap();
        assert!(room.inbox(back).is_empty());
        assert!(room.run(back, Command::ReadInbox { up_to: 999 }).is_err());
        assert!(room.run(back, send("nobody", "hi")).is_err());
        assert!(
            room.run(back, send("all", &"x".repeat(MAX_MESSAGE_BYTES + 1)))
                .is_err()
        );

        let late = room.state.seq + 1;
        let joined = room.state.decide_join("late", "codex").unwrap();
        room.record(late, vec![joined]);
        assert!(room.inbox(late).is_empty(), "old messages aren't unread");
    }

    #[test]
    fn a_proposal_needs_every_voter() {
        let (mut room, [front, back, ops]) = Room::with(["frontend", "backend", "ops"]);
        let id = room
            .run(front, propose(vec![change("/login", "userId")], None))
            .unwrap();
        assert_eq!(room.state.awaiting(back).count(), 1);
        assert_eq!(room.state.awaiting(front).count(), 0);
        assert!(room.respond(front, id, Decision::Accept).is_err());

        room.respond(back, id, Decision::Accept).unwrap();
        assert_eq!(room.state.contract.version, 0);
        assert!(
            room.respond(back, id, Decision::Reject).is_err(),
            "one vote each"
        );
        room.respond(ops, id, Decision::Accept).unwrap();
        assert_eq!(room.state.contract.version, 1);
        let operation = &room.state.contract.doc["paths"]["/login"]["post"];
        assert_eq!(operation["responses"]["200"]["description"], "userId");
        assert!(room.state.proposals.is_empty());
        assert!(room.inbox(front)[0].contains("accepted"));
        assert!(room.respond(ops, id, Decision::Accept).is_err(), "closed");
    }

    #[test]
    fn one_rejection_closes_a_proposal_and_tells_the_author() {
        let (mut room, [front, back, ops]) = Room::with(["frontend", "backend", "ops"]);
        let id = room
            .run(front, propose(vec![change("/login", "x")], None))
            .unwrap();
        room.respond(back, id, Decision::Reject).unwrap();
        assert_eq!(room.state.contract.version, 0);
        assert!(room.state.proposals.is_empty());
        assert!(room.inbox(front)[0].contains("rejected: because"));
        assert!(room.inbox(ops).is_empty());
    }

    #[test]
    fn only_the_author_can_withdraw() {
        let (mut room, [front, back]) = Room::with(["frontend", "backend"]);
        let id = room
            .run(front, propose(vec![change("/login", "x")], None))
            .unwrap();
        assert!(room.respond(back, id, Decision::Withdraw).is_err());
        room.respond(front, id, Decision::Withdraw).unwrap();
        assert!(room.state.proposals.is_empty());
    }

    #[test]
    fn affected_narrows_the_voters() {
        let (mut room, [front, back, ops]) = Room::with(["frontend", "backend", "ops"]);
        let login = || vec![change("/login", "x")];
        for bad in [&[][..], &["frontend"], &["nobody"]] {
            assert!(room.run(front, propose(login(), Some(bad))).is_err());
        }
        let id = room
            .run(front, propose(login(), Some(&["backend"])))
            .unwrap();
        assert!(room.respond(ops, id, Decision::Reject).is_err());
        room.respond(back, id, Decision::Accept).unwrap();
        assert_eq!(room.state.contract.version, 1);
    }

    #[test]
    fn a_lone_member_changes_the_contract_directly() {
        let (mut room, [solo]) = Room::with(["solo"]);
        room.run(solo, propose(vec![change("/login", "x")], None))
            .unwrap();
        assert_eq!(room.state.contract.version, 1);
        let same = room.run(solo, propose(vec![change("/login", "x")], None));
        assert!(same.is_err(), "nothing would change");
        let broken = room.run(solo, propose(vec![change("login", "x")], None));
        assert!(broken.is_err());
        assert_eq!(room.state.contract.version, 1);
    }

    #[test]
    fn accepting_makes_only_clashing_proposals_stale() {
        let (mut room, [front, back]) = Room::with(["frontend", "backend"]);
        let first = room
            .run(front, propose(vec![change("/login", "a")], None))
            .unwrap();
        let clash = room
            .run(back, propose(vec![change("/login", "b")], None))
            .unwrap();
        let other = room
            .run(front, propose(vec![change("/todos", "c")], None))
            .unwrap();
        room.respond(back, first, Decision::Accept).unwrap();
        assert!(!room.state.proposals.contains_key(&clash));
        assert!(room.state.proposals.contains_key(&other));
        assert!(room.inbox(back).iter().any(|m| m.contains("out of date")));
        room.respond(back, other, Decision::Accept).unwrap();
        assert_eq!(room.state.contract.version, 2);
    }

    #[test]
    fn a_proposal_broken_by_another_change_goes_stale() {
        let (mut room, [front, back]) = Room::with(["frontend", "backend"]);
        let user = |value| Change {
            target: Target::Schema {
                name: "User".into(),
            },
            value,
        };
        let add = room
            .run(front, propose(vec![user(Some(json!({})))], None))
            .unwrap();
        room.respond(back, add, Decision::Accept).unwrap();

        let mut uses_user = change("/me", "x");
        uses_user.value = Some(json!({
            "responses": { "200": { "$ref": "#/components/schemas/User" } }
        }));
        let uses = room.run(front, propose(vec![uses_user], None)).unwrap();
        let remove = room.run(front, propose(vec![user(None)], None)).unwrap();
        room.respond(back, remove, Decision::Accept).unwrap();
        room.respond(back, uses, Decision::Accept).unwrap();
        assert_eq!(room.state.contract.version, 2);
        assert!(
            room.inbox(front)
                .iter()
                .any(|m| m.contains("no longer fits"))
        );
    }

    #[test]
    fn names_are_checked() {
        let (room, _) = Room::with(["frontend"]);
        for bad in ["", "all", "FRONTEND", "a b", "a\nb", &"x".repeat(33)] {
            assert!(room.state.decide_join(bad, "claude").is_err(), "{bad:?}");
        }
        assert!(RoomState::decide_create("my room").is_err());
        let stranger = room.state.decide(99, send("all", "hi"), &[]);
        assert_eq!(stranger, Err(RoomError::Unauthorized));
    }

    #[test]
    fn events_apply_only_in_order_and_replay_to_the_same_state() {
        let (mut room, [front, back]) = Room::with(["frontend", "backend"]);
        room.run(front, Command::Announce { text: "ui".into() })
            .unwrap();
        room.run(front, claim(&["web"])).unwrap();
        room.run(back, send("frontend", "hi")).unwrap();
        room.run(front, propose(vec![change("/login", "x")], None))
            .unwrap();

        let mut replayed = RoomState::new();
        for event in &room.log {
            let skipped = Event {
                seq: event.seq + 1,
                ..event.clone()
            };
            let before = replayed.clone();
            assert!(replayed.apply(&skipped).is_err(), "gap");
            assert_eq!(replayed, before, "a refused event changes nothing");
            // Through JSON, as in the hub's log.
            let json = serde_json::to_string(event).unwrap();
            replayed
                .apply(&serde_json::from_str(&json).unwrap())
                .unwrap();
            assert!(replayed.apply(event).is_err(), "repeat");
        }
        assert_eq!(replayed, room.state);

        let frame = ServerFrame::Welcome {
            room: "r".into(),
            you: front,
            member_token: None,
            join_token: None,
            snapshot: Box::new(replayed),
        };
        let json = serde_json::to_string(&frame).unwrap();
        assert_eq!(serde_json::from_str::<ServerFrame>(&json).unwrap(), frame);
    }
}
