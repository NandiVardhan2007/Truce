//! Drives the real window with clicks and typing, against a real hub.

use std::{net::SocketAddr, thread::sleep, time::Instant};

use gpui::{EntityInputHandler, Modifiers, TestAppContext, VisualTestContext};
use serde_json::json;
use tokio::{net::TcpListener, runtime::Runtime};
use truce_core::{Hello, RoomState, Secret, Target};
use truce_mcp::{
    client::{Welcome, connect},
    project::{Config, Credentials},
};

use super::*;

struct World {
    tokio: Runtime,
    dir: tempfile::TempDir,
    address: SocketAddr,

    room: String,
    join_token: Secret,
    ana: Secret,
}

impl World {
    /// A hub with one room, created by ana.
    fn new() -> Self {
        let tokio = Runtime::new().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let address = serve(&tokio, &dir);
        let hello = Hello::CreateRoom {
            name: "todo".into(),
            member: "ana".into(),
            tool: "claude".into(),
            create_key: None,
        };
        let welcome = enter(&tokio, address, &hello);
        Self {
            address,

            room: welcome.view.room,
            join_token: welcome.join_token.unwrap(),
            ana: welcome.member_token.unwrap(),
            tokio,
            dir,
        }
    }

    fn join(&self, name: &str) -> Arc<HubClient> {
        let hello = Hello::Join {
            room: self.room.clone(),
            token: self.join_token.clone(),
            member: name.into(),
            tool: "cursor".into(),
        };
        let token = enter(&self.tokio, self.address, &hello).member_token;
        self.client(token.unwrap())
    }

    fn client(&self, token: Secret) -> Arc<HubClient> {
        let _guard = self.tokio.enter();
        let url = format!("ws://{}/ws", self.address);
        Arc::new(HubClient::start(url, self.room.clone(), token))
    }

    /// Ana's clone. She created the room, so she can invite others.
    fn project(&self) -> Project {
        Project {
            root: self.dir.path().to_owned(),
            config: Config {
                hub: format!("ws://{}/ws", self.address),
                room: self.room.clone(),
            },
            credentials: Credentials {
                member_token: self.ana.clone(),
                join_token: Some(self.join_token.clone()),
                local_hub: None,
            },
        }
    }

    fn run(&self, client: &HubClient, command: Command) -> Vec<Event> {
        self.tokio.block_on(client.run(command)).unwrap()
    }

    fn say(&self, client: &HubClient, to: &str, body: &str) {
        let (to, body) = (to.to_owned(), body.to_owned());
        let reply_to = None;
        self.run(client, Command::Send { to, body, reply_to });
    }

    fn propose(&self, client: &HubClient, path: &str) -> u64 {
        let target = Target::Operation {
            method: "get".into(),
            path: path.into(),
        };
        let value = Some(json!({ "responses": { "200": { "description": "ok" } } }));
        let command = Command::Propose {
            summary: format!("Add {path}"),
            changes: vec![Change { target, value }],
            affected: None,
        };
        self.run(client, command)[0].seq
    }

    fn state(&self, client: &HubClient) -> RoomState {
        self.tokio.block_on(client.view()).unwrap().state
    }

    /// Ana's window, once it shows the room.
    fn open<'a>(
        &self,
        cx: &'a mut TestAppContext,
    ) -> (Entity<RoomWindow>, &'a mut VisualTestContext) {
        cx.executor().allow_parking();
        cx.update(crate::input::bind_keys);
        let (project, tokio) = (self.project(), self.tokio.handle().clone());
        let (window, cx) = cx.add_window_view(|_, cx| RoomWindow::new(project, tokio, cx));
        until(&window, cx, |w| w.offline.is_none());
        (window, cx)
    }
}

fn serve(tokio: &Runtime, dir: &tempfile::TempDir) -> SocketAddr {
    let listener = tokio.block_on(TcpListener::bind("127.0.0.1:0")).unwrap();
    let address = listener.local_addr().unwrap();
    let config = truce_hub::Config {
        database: dir.path().join("hub.db"),
        create_key: None,
    };
    tokio.spawn(async move {
        let _ = truce_hub::serve(listener, config).await;
    });
    address
}

fn enter(tokio: &Runtime, address: SocketAddr, hello: &Hello) -> Welcome {
    let url = format!("ws://{address}/ws");
    tokio.block_on(connect(&url, hello)).unwrap().1
}

/// The hub runs on other threads in real time, which GPUI's test clock ignores.
#[track_caller]
fn until(
    window: &Entity<RoomWindow>,
    cx: &mut VisualTestContext,
    ready: impl Fn(&RoomWindow) -> bool,
) {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        if window.read_with(cx, |window, _| ready(window)) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "timed out");
        sleep(Duration::from_millis(10));
    }
}

#[track_caller]
fn click(cx: &mut VisualTestContext, button: String) {
    cx.run_until_parked();
    let bounds = cx.debug_bounds(Box::leak(button.clone().into_boxed_str()));
    let bounds = bounds.unwrap_or_else(|| panic!("no button {button}"));
    cx.simulate_click(bounds.center(), Modifiers::default());
}

fn proposals(window: &RoomWindow) -> usize {
    window.view.as_ref().unwrap().state.proposals.len()
}

#[gpui::test]
fn accepts_a_proposal(cx: &mut TestAppContext) {
    let world = World::new();
    let ben = world.join("ben");
    let (window, cx) = world.open(cx);
    let id = world.propose(&ben, "/todos");
    until(&window, cx, |w| proposals(w) == 1);
    click(cx, format!("accept-{id}"));
    until(&window, cx, |w| proposals(w) == 0 && !w.voting);
    let state = world.state(&ben);
    assert_eq!(state.contract.version, 1);
    assert!(state.contract.doc["paths"]["/todos"].is_object());
}

#[gpui::test]
fn rejects_with_a_reason_that_reaches_the_proposer(cx: &mut TestAppContext) {
    let world = World::new();
    let ben = world.join("ben");
    let (window, cx) = world.open(cx);
    let (id, other) = (world.propose(&ben, "/todo"), world.propose(&ben, "/users"));
    until(&window, cx, |w| proposals(w) == 2);
    click(cx, format!("reject-{id}"));
    cx.simulate_input("use the plural");
    click(cx, format!("confirm-reject-{id}"));
    until(&window, cx, |w| proposals(w) == 1 && !w.voting);
    let state = world.state(&ben);
    assert_eq!(state.contract.version, 0);
    let last = &state.messages.last().unwrap().body;
    assert!(last.contains("was rejected: use the plural"), "{last}");

    // The reason must not carry over to the next proposal.
    click(cx, format!("reject-{other}"));
    window.read_with(cx, |w, cx| assert_eq!(w.reason.read(cx).text(), ""));
    cx.simulate_keystrokes("enter");
    until(&window, cx, |w| proposals(w) == 0);
}

#[gpui::test]
fn sends_to_everyone_or_one_member(cx: &mut TestAppContext) {
    let world = World::new();
    let ben = world.join("ben");
    let ben_id = world.state(&ben).member_named("ben").unwrap().id;
    let (window, cx) = world.open(cx);
    let draft = window.read_with(cx, |w, _| w.draft.clone());
    draft.update_in(cx, |draft, window, cx| {
        window.focus(&draft.focus_handle(cx), cx);
    });
    cx.simulate_input("hello all");
    cx.simulate_keystrokes("enter enter"); // a double press sends once
    until(&window, cx, |w| w.messages.len() == 1 && !w.sending);
    click(cx, format!("to-{ben_id}"));
    draft.update_in(cx, |draft, window, cx| {
        window.focus(&draft.focus_handle(cx), cx);
    });
    cx.simulate_input("hello ben");
    click(cx, "send".into());
    until(&window, cx, |w| w.messages.len() == 2 && !w.sending);
    let sent = world.state(&ben).messages;
    let sent: Vec<_> = sent.iter().map(|m| (m.to, m.body.as_str())).collect();
    let to_ben = Recipient::Member(ben_id);
    assert_eq!(sent, [(Recipient::All, "hello all"), (to_ben, "hello ben")]);
    draft.read_with(cx, |draft, _| assert_eq!(draft.text(), ""));
}

#[gpui::test]
fn a_refused_message_stays_in_the_box(cx: &mut TestAppContext) {
    let world = World::new();
    let (window, cx) = world.open(cx);
    let draft = window.read_with(cx, |w, _| w.draft.clone());
    let too_long = "x".repeat(17 * 1024);
    draft.update_in(cx, |draft, window, cx| {
        window.focus(&draft.focus_handle(cx), cx);
    });
    draft.update_in(cx, |draft, window, cx| {
        draft.replace_text_in_range(None, &too_long, window, cx);
    });
    cx.simulate_keystrokes("enter");
    until(&window, cx, |w| w.send_error.is_some());
    draft.read_with(cx, |draft, _| assert_eq!(draft.text(), too_long));
}

#[gpui::test]
fn keeps_messages_after_reconnecting_and_marks_none_as_read(cx: &mut TestAppContext) {
    let world = World::new();
    let ben = world.join("ben");
    world.say(&ben, "all", "before");
    let (window, cx) = world.open(cx);
    until(&window, cx, |w| w.messages.len() == 1);

    // The AI reads its inbox, so the hub won't send that message again.
    let ai = world.client(world.ana.clone());
    let up_to = world.state(&ai).seq;
    let me = window.read_with(cx, |w, _| w.view.as_ref().unwrap().you);
    assert_eq!(world.state(&ai).unread(me).count(), 1);
    world.run(&ai, Command::ReadInbox { up_to });

    // A fresh connection gets a snapshot without the message.
    let fresh = world.client(world.ana.clone());
    let view = world.tokio.block_on(fresh.view()).unwrap();
    assert!(view.state.messages.is_empty());
    window.update(cx, |w, cx| w.show(Err("gone".into()), cx));
    cx.run_until_parked();
    window.update(cx, |w, cx| w.show(Ok(view), cx));
    world.say(&ben, "ana", "after");
    until(&window, cx, |w| w.messages.len() == 2);
    window.read_with(cx, |w, _| assert_eq!(w.list.item_count(), 2));
    assert_eq!(world.state(&ai).unread(me).count(), 1);
}

#[gpui::test]
fn copies_an_invite_that_works(cx: &mut TestAppContext) {
    let world = World::new();
    let (_, cx) = world.open(cx);
    click(cx, "invite".into());
    let copied = cx.read_from_clipboard().unwrap().text().unwrap();
    let invite: Invite = copied.parse().unwrap();
    assert_eq!((invite.room, invite.token), (world.room, world.join_token));
}

#[gpui::test]
fn shows_what_is_claimed_and_agreed(cx: &mut TestAppContext) {
    let world = World::new();
    let ben = world.join("ben");
    let (window, cx) = world.open(cx);
    world.run(
        &ben,
        Command::Claim {
            patterns: vec!["api".into()],
            note: Some("server".into()),
        },
    );
    let id = world.propose(&ben, "/todos");
    until(&window, cx, |w| proposals(w) == 1);
    click(cx, format!("accept-{id}"));
    until(&window, cx, |w| proposals(w) == 0 && !w.voting);
    for tab in ["tab-files", "tab-contract", "tab-proposals"] {
        click(cx, tab.into());
        cx.run_until_parked();
    }
    window.update(cx, |w, cx| w.fold("contract GET /todos", cx));
    click(cx, "tab-contract".into());
    window.read_with(cx, |w, _| assert!(w.tab == Tab::Contract));
}

#[gpui::test]
fn a_closed_room_can_be_opened_only_by_its_host(cx: &mut TestAppContext) {
    let world = World::new();
    let (window, cx) = world.open(cx);
    let shown = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.debug_bounds("host").is_some()
    };
    window.update(cx, |w, cx| w.show(Err("gone".into()), cx));
    assert!(!shown(cx));
    window.update(cx, |w, cx| {
        w.project.credentials.local_hub = Some("ws://127.0.0.1:1/ws".into());
        cx.notify();
    });
    assert!(shown(cx));
}

#[gpui::test]
fn follows_the_room_to_a_new_address(cx: &mut TestAppContext) {
    let world = World::new();
    cx.executor().allow_parking();
    let mut project = world.project();
    let invite = Invite::of(&project).unwrap().to_string();
    project.config.hub = "ws://127.0.0.1:1/ws".into();
    project.save().unwrap();
    let tokio = world.tokio.handle().clone();
    let (window, cx) = cx.add_window_view(|_, cx| RoomWindow::new(project, tokio, cx));
    window.update(cx, |w, cx| {
        w.offline_since -= BRIEF;
        cx.notify();
    });
    cx.write_to_clipboard(ClipboardItem::new_string("something else".into()));
    click(cx, "move".into());
    window.read_with(cx, |w, _| assert!(w.move_error.is_some() && !w.moving));
    cx.write_to_clipboard(ClipboardItem::new_string(invite));
    click(cx, "move".into());
    until(&window, cx, |w| w.offline.is_none());
    let saved = Project::find(world.dir.path()).unwrap();
    assert!(saved.config.hub.contains(&world.address.port().to_string()));
}

#[test]
fn says_how_long_ago() {
    let minute = 60_000;
    for (passed, text) in [
        (-5 * minute, "just now"),
        (minute - 1, "just now"),
        (minute, "1 min ago"),
        (60 * minute, "1 h ago"),
        (49 * 60 * minute, "2 d ago"),
    ] {
        assert_eq!(ago(0, passed), text);
    }
}
