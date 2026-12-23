//! The room: members, messages, proposals and claims, kept current.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{
    AnyElement, App, ClickEvent, ClipboardItem, Context, Div, Entity, FocusHandle, Focusable,
    FollowMode, FontWeight, ListAlignment, ListState, Render, Role, SharedString, Subscription,
    Task, Window, div, list, prelude::*, px, rgb,
};
use tokio::{runtime::Handle, task::JoinHandle};
use truce_cli::{
    commands::{self, Invite, Me},
    host::Host,
    setup::{self, Tool},
};
use truce_core::{
    Change, Command, Decision, Event, MemberId, Message, Proposal, Recipient, Target, contract,
};
use truce_mcp::{
    client::{ClientError, HubClient, Link, View},
    project::Project,
};

use crate::{
    input::{Submitted, TextInput},
    ui::*,
};

/// How many lines of a contract change show before it is unfolded.
const FOLDED_LINES: usize = 5;
/// Shorter breaks in the connection aren't worth a banner.
const BRIEF: Duration = Duration::from_secs(5);

const OPENING: &str = "Opening a Cloudflare tunnel. This can take half a minute.";

/// The right column's tabs.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Proposals,
    Files,
    Contract,
}

/// Whether this computer runs the room's hub, and how that goes.
enum Hosting {
    /// Someone else does, or nobody has started it here yet.
    No,
    Starting,
    /// Ends with the reason when the room closes by itself.
    Yes(JoinHandle<anyhow::Error>),
}

pub struct RoomWindow {
    project: Project,
    client: Arc<HubClient>,
    /// Keeps `view` current. Replaced together with `client`.
    following: Task<()>,
    tokio: Handle,
    hosting: Hosting,
    host_error: Option<String>,
    /// Something to know once, such as that the invite changed.
    notice: Option<String>,
    invite_copied: bool,
    /// The AI tools on this computer, and whether each is connected.
    tools: Vec<(Tool, bool)>,
    tool_note: Option<Result<String, String>>,
    tab: Tab,
    unfolded: BTreeSet<String>,
    /// The last known room, which stays on screen while reconnecting.
    view: Option<View>,
    /// Why there is no connection, or `None` if there is one.
    offline: Option<String>,
    offline_since: Instant,
    /// Moving to the address in a new invite.
    moving: bool,
    move_error: Option<String>,
    /// Every message seen since the window opened. The hub leaves out the ones
    /// already read when it reconnects, so `view` can lose them.
    messages: BTreeMap<u64, Message>,
    list: ListState,
    /// The first of the messages that arrived last, and when: they slide in.
    arrived: Option<(u64, Instant)>,
    /// Who the next message is for, or `None` for everyone.
    to: Option<MemberId>,
    draft: Entity<TextInput>,
    sending: bool,
    send_error: Option<String>,
    /// The proposal being rejected, while its reason is typed.
    rejecting: Option<u64>,
    reason: Entity<TextInput>,
    voting: bool,
    vote_error: Option<String>,
    _subscriptions: [Subscription; 3],
}

impl RoomWindow {
    pub fn new(project: Project, tokio: Handle, cx: &mut Context<Self>) -> Self {
        let draft = cx.new(|cx| TextInput::new("Write a message", cx));
        let reason = cx.new(|cx| TextInput::new("Why? Their AI will see this (optional)", cx));
        let subscriptions = [
            cx.subscribe(&draft, |this, _, _: &Submitted, cx| this.send(cx)),
            cx.subscribe(&reason, |this, _, _: &Submitted, cx| {
                if let Some(id) = this.rejecting {
                    this.vote(id, Decision::Reject, cx);
                }
            }),
            // Waits for the tunnel to close, so it doesn't outlive the window.
            cx.on_app_quit(|this, _| {
                let hosting = std::mem::replace(&mut this.hosting, Hosting::No);
                async move {
                    if let Hosting::Yes(host) = hosting {
                        host.abort();
                        let _ = host.await;
                    }
                }
            }),
        ];
        let (client, following) = Self::follow(&project, &tokio, cx);
        // Keeps "2 min ago" true.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();

        let list = ListState::new(0, ListAlignment::Bottom, px(400.));
        list.set_follow_mode(FollowMode::Tail);
        let connected = |tool| (tool, setup::is_connected(tool, &project.root));
        Self {
            tools: setup::detected().into_iter().map(connected).collect(),
            project,
            client,
            following,
            tokio,
            hosting: Hosting::No,
            host_error: None,
            notice: None,
            invite_copied: false,
            tool_note: None,
            tab: Tab::Proposals,
            unfolded: BTreeSet::new(),
            arrived: None,
            view: None,
            offline: Some("connecting".into()),
            offline_since: Instant::now(),
            moving: false,
            move_error: None,
            messages: BTreeMap::new(),
            list,
            to: None,
            draft,
            sending: false,
            send_error: None,
            rejecting: None,
            reason,
            voting: false,
            vote_error: None,
            _subscriptions: subscriptions,
        }
    }

    /// Connects to the project's hub and shows what it says.
    fn follow(
        project: &Project,
        tokio: &Handle,
        cx: &mut Context<Self>,
    ) -> (Arc<HubClient>, Task<()>) {
        let _guard = tokio.enter();
        let client = Arc::new(HubClient::for_project(project));
        let mut link = client.link();
        let following = cx.spawn(async move |this, cx| {
            loop {
                let now = match &*link.borrow_and_update() {
                    Link::Up(view) => Ok(View::clone(view)),
                    Link::Down(why) => Err(why.clone()),
                };
                if this.update(cx, |this, cx| this.show(now, cx)).is_err()
                    || link.changed().await.is_err()
                {
                    return;
                }
            }
        });
        (client, following)
    }

    /// Keeps the room open until the window closes.
    pub fn hold(&mut self, mut host: Host, cx: &mut Context<Self>) {
        self.project = host.project.clone();
        (self.client, self.following) = Self::follow(&self.project, &self.tokio, cx);
        let (closed, why) = tokio::sync::oneshot::channel();
        self.hosting = Hosting::Yes(self.tokio.spawn(async move {
            let error = host.stopped().await;
            drop(host);
            let _ = closed.send(error.to_string());
            error
        }));
        cx.spawn(async move |this, cx| {
            if let Ok(why) = why.await {
                let _ = this.update(cx, |this, cx| {
                    this.hosting = Hosting::No;
                    this.host_error = Some(why);
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub fn notify_person(&mut self, notice: String, cx: &mut Context<Self>) {
        self.notice = Some(notice);
        cx.notify();
    }

    fn host(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.hosting, Hosting::No) {
            return;
        }
        self.hosting = Hosting::Starting;
        self.host_error = None;
        let root = self.project.root.clone();
        let starting = self
            .tokio
            .spawn(async move { Host::start(&root, None, &Me::default()).await });
        cx.spawn(async move |this, cx| {
            let result = starting.await;
            let _ = this.update(cx, |this, cx| {
                this.hosting = Hosting::No;
                match result {
                    Ok(Ok(host)) => {
                        this.hold(host, cx);
                        this.invite_copied = false;
                        this.notice = Some(
                            "The room is open at a new address. Send your teammates the new invite."
                                .into(),
                        );
                    }
                    Ok(Err(error)) => this.host_error = Some(format!("{error:#}")),
                    Err(error) => this.host_error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Follows the room to the address in the invite on the clipboard.
    fn use_copied_invite(&mut self, cx: &mut Context<Self>) {
        if self.moving {
            return;
        }
        let copied = cx.read_from_clipboard().and_then(|item| item.text());
        let invite = match copied.unwrap_or_default().parse::<Invite>() {
            Ok(invite) if invite.room == self.project.config.room => invite,
            Ok(_) => {
                self.move_error = Some("The copied invite is for another room.".into());
                return cx.notify();
            }
            Err(_) => {
                self.move_error = Some("Copy the host's new invite first.".into());
                return cx.notify();
            }
        };
        self.moving = true;
        self.move_error = None;
        let root = self.project.root.clone();
        let moving = self
            .tokio
            .spawn(async move { commands::accept(&root, invite, &Me::default()).await });
        cx.spawn(async move |this, cx| {
            let result = moving.await;
            let _ = this.update(cx, |this, cx| {
                this.moving = false;
                match result {
                    Ok(Ok(project)) => {
                        this.project = project;
                        (this.client, this.following) =
                            Self::follow(&this.project, &this.tokio, cx);
                    }
                    Ok(Err(error)) => this.move_error = Some(format!("{error:#}")),
                    Err(error) => this.move_error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn hosted_here(&self) -> bool {
        self.project.credentials.local_hub.is_some()
    }

    /// The button that gets the room back, for its host or for a member.
    fn reopen(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.hosted_here() {
            return button("host", "Open the room", Some(TEAL))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.host(cx)));
        }
        let label = match self.moving {
            true => "Moving…",
            false => "Use copied invite",
        };
        button("move", label, Some(TEAL))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.use_copied_invite(cx)))
    }

    fn connect_tool(&mut self, tool: Tool, cx: &mut Context<Self>) {
        let root = &self.project.root;
        self.tool_note = Some(match setup::connect(tool, root) {
            Ok(_) if !setup::on_path() => {
                Err("Connected, but `truce` isn't on your PATH, so the tool can't start it.".into())
            }
            Ok(_) => Ok(tool.next_step().into()),
            Err(error) => Err(format!("{error:#}")),
        });
        for (tool, connected) in &mut self.tools {
            *connected = setup::is_connected(*tool, root);
        }
        cx.notify();
    }

    fn copy_invite(&mut self, cx: &mut Context<Self>) {
        if let Some(invite) = Invite::of(&self.project) {
            cx.write_to_clipboard(ClipboardItem::new_string(invite.to_string()));
            self.invite_copied = true;
            self.notice = None;
            cx.notify();
        }
    }

    fn show(&mut self, now: Result<View, String>, cx: &mut Context<Self>) {
        match now {
            Ok(view) => {
                self.offline = None;
                self.move_error = None;
                let last = self.messages.last_key_value().map_or(0, |(id, _)| *id);
                let (old_count, mut in_order) = (self.messages.len(), true);
                for message in &view.state.messages {
                    self.messages.entry(message.id).or_insert_with(|| {
                        in_order &= message.id > last;
                        message.clone()
                    });
                }
                if in_order {
                    let added = self.messages.len() - old_count;
                    if self.view.is_some()
                        && let Some(first) = self.messages.keys().nth(old_count)
                    {
                        self.arrived = Some((*first, Instant::now()));
                    }
                    self.list.splice(old_count..old_count, added);
                } else {
                    self.list.reset(self.messages.len());
                }
                if let Some(id) = self.rejecting
                    && !view.state.proposals.contains_key(&id)
                {
                    self.stop_rejecting(cx);
                }
                self.view = Some(view);
            }
            Err(why) => {
                if self.offline.is_none() {
                    self.offline_since = Instant::now();
                }
                self.offline = Some(why);
            }
        }
        cx.notify();
    }

    fn stop_rejecting(&mut self, cx: &mut Context<Self>) {
        self.rejecting = None;
        self.reason.update(cx, TextInput::clear);
        cx.notify();
    }

    /// Runs a command on the hub and then `done` with the result.
    fn run(
        &self,
        command: Command,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Vec<Event>, ClientError>, &mut Context<Self>) + 'static,
    ) {
        let client = self.client.clone();
        let running = self.tokio.spawn(async move { client.run(command).await });
        cx.spawn(async move |this, cx| {
            let result = running.await.unwrap_or(Err(ClientError::Unanswered));
            // An error means the window was closed.
            let _ = this.update(cx, |this, cx| {
                done(this, result, cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn send(&mut self, cx: &mut Context<Self>) {
        let body = self.draft.read(cx).text().trim().to_owned();
        let Some(view) = &self.view else { return };
        if body.is_empty() || self.sending {
            return;
        }
        let to = self
            .to
            .map_or_else(|| "all".to_owned(), |id| view.state.name_of(id));
        let command = Command::Send {
            to,
            body: body.clone(),
            reply_to: None,
        };
        self.sending = true;
        self.send_error = None;
        self.run(command, cx, move |this, result, cx| {
            this.sending = false;
            match result {
                Ok(_) => this.draft.update(cx, |draft, cx| {
                    // Keeps what was typed while this was on its way.
                    if draft.text().trim() == body {
                        draft.clear(cx);
                    }
                }),
                Err(error) => this.send_error = Some(explain(&error)),
            }
        });
    }

    fn vote(&mut self, proposal_id: u64, decision: Decision, cx: &mut Context<Self>) {
        if self.voting {
            return;
        }
        let reason = self.reason.read(cx).text().trim().to_owned();
        let reason = (decision == Decision::Reject && !reason.is_empty()).then_some(reason);
        let command = Command::Respond {
            proposal_id,
            decision,
            reason,
        };
        self.voting = true;
        self.vote_error = None;
        self.run(command, cx, move |this, result, cx| {
            this.voting = false;
            match result {
                Ok(_) if this.rejecting == Some(proposal_id) => this.stop_rejecting(cx),
                Ok(_) => {}
                Err(error) => {
                    this.vote_error = Some(format!("Proposal {proposal_id}: {}", explain(&error)));
                }
            }
        });
    }

    fn header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (colour, status) = match (&self.offline, &self.view) {
            (None, _) => (TEAL, "Connected".to_owned()),
            (Some(_), _) if self.hosted_here() => (CORAL, "Closed".to_owned()),
            (Some(_), Some(_)) => (CORAL, "Reconnecting".to_owned()),
            (Some(_), None) => (CORAL, "Not connected".to_owned()),
        };
        let name = match &self.view {
            Some(view) => view.state.name.clone(),
            None => self.project.config.room.clone(),
        };
        let version = self.view.as_ref().map(|v| match v.state.contract.version {
            0 => badge("No contract yet", MUTED),
            version => badge(format!("Contract v{version}"), 0x2CC4B1),
        });
        // While the room is closed, its last invite leads nowhere.
        let invite = Invite::of(&self.project).filter(|_| self.offline.is_none());
        let invite = invite.map(|_| {
            let label = match self.invite_copied {
                true => "Copied. Send it privately",
                false => "Copy invite",
            };
            button("invite", label, Some(TEAL))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_invite(cx)))
        });
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_3()
            .px_5()
            .py_3()
            .bg(rgb(DEEP))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(gpui::img(LOGO.clone()).size_8().flex_none())
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .truncate()
                    .child(name),
            )
            .children(version)
            .child(div().flex_1())
            .child(
                div()
                    .id("connection")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .max_w(px(420.))
                    .px_3()
                    .py(px(6.))
                    .rounded_full()
                    .bg(tint(colour, 0x1F))
                    .text_sm()
                    .child(dot("connection-dot", colour, self.offline.is_some()))
                    .child(div().min_w_0().truncate().child(status)),
            )
            .children(invite)
    }

    /// What needs the person's attention before anything else.
    fn banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let row = |colour| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_3()
                .px_5()
                .py_3()
                .bg(tint(colour, 0x1F))
                .border_b_1()
                .border_color(tint(colour, 0x60))
        };
        let text = |text: String| div().flex_1().min_w_0().child(text);
        // Without a room to show, `closed` says all this.
        self.view.as_ref()?;
        if matches!(self.hosting, Hosting::Starting) {
            let banner = row(TEAL)
                .child(dot("opening", TEAL, true))
                .child(text(OPENING.into()));
            return Some(banner.into_any_element());
        }
        let (_, why) = self.why_closed();
        if self.offline.is_some() && (self.hosted_here() || self.offline_since.elapsed() > BRIEF) {
            let banner = row(CORAL).child(text(why)).child(self.reopen(cx));
            return Some(banner.into_any_element());
        }
        let notice = self.notice.clone()?;
        let row = row(TEAL)
            .child(text(notice))
            .child(button("dismiss", "Dismiss", None).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    this.notice = None;
                    cx.notify();
                },
            )));
        Some(row.into_any_element())
    }

    /// A title and an explanation for a room that can't be shown.
    fn why_closed(&self) -> (&'static str, String) {
        if self.hosted_here() {
            let why = self.host_error.clone().unwrap_or_else(|| {
                "It runs on your computer. Open it so your team can connect.".into()
            });
            return ("This room is closed", why);
        }
        let why = self.move_error.clone().unwrap_or_else(|| {
            "The host may have closed it, or opened it again at a new address. If so, copy their \
             new invite and use it here."
                .into()
        });
        ("Can't reach the room", why)
    }

    /// Fills the window until there is a room to show.
    fn closed(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let opening = matches!(self.hosting, Hosting::Starting);
        let connecting = !self.hosted_here() && self.offline_since.elapsed() < BRIEF;
        let (title, why) = match (opening, connecting) {
            (true, _) => ("Opening the room", OPENING.to_owned()),
            (_, true) => ("Connecting", String::new()),
            _ => self.why_closed(),
        };
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .p_8()
            .text_center()
            .child(gpui::img(LOGO.clone()).size_20().mb_2().opacity(0.6))
            .child(div().text_2xl().font_weight(FontWeight::BOLD).child(title))
            .child(muted(why).text_base().max_w(px(520.)))
            .child(match opening || connecting {
                true => div()
                    .py_3()
                    .child(dot("waiting", TEAL, true))
                    .into_any_element(),
                false => div().pt_3().child(self.reopen(cx)).into_any_element(),
            })
    }

    fn members(&self, view: &View, cx: &mut Context<Self>) -> impl IntoElement {
        let members: Vec<_> = view
            .state
            .members
            .values()
            .enumerate()
            .map(|(place, member)| {
                let online = view.online.contains(&member.id);
                let me = member.id == view.you;
                let id = member.id;
                let presence = if online { "online" } else { "offline" };
                let name = match me {
                    true => format!("{} (you)", member.name),
                    false => member.name.clone(),
                };
                let light = div()
                    .absolute()
                    .right(px(-2.))
                    .bottom(px(-2.))
                    .size_3()
                    .rounded_full()
                    .border_2()
                    .border_color(rgb(DEEP))
                    .bg(rgb(if online { TEAL } else { EDGE }));
                div()
                    .id(("member", id))
                    .flex()
                    .flex_none()
                    .gap_3()
                    .p_2()
                    .rounded_xl()
                    .when(!me, |row| {
                        row.role(Role::Button)
                            .aria_label(format!("Write to {name}, {presence}"))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(PANEL)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.to = Some(id);
                                window.focus(&this.draft.focus_handle(cx), cx);
                                cx.notify();
                            }))
                    })
                    .when(self.to == Some(id), |row| row.bg(rgb(PANEL)))
                    .child(avatar(&member.name, member_colour(place)).child(light))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().truncate().font_weight(FontWeight::BOLD).child(name))
                            .child(muted(format!("{}, {presence}", member.tool)))
                            .children(
                                member
                                    .working_on
                                    .clone()
                                    .map(|text| div().text_sm().line_clamp(3).child(text)),
                            ),
                    )
            })
            .collect();
        div()
            .w(px(250.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(DEEP))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .id("members")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .p_3()
                    .child(div().px_2().pb_1().child(heading("Members")))
                    .children(members),
            )
            .child(self.tools(cx))
    }

    fn tools(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.tools.iter().map(|&(tool, connected)| {
            let row = div()
                .flex()
                .items_center()
                .justify_between()
                .h_8()
                .child(tool.title());
            if connected {
                return row.child(badge("Connected", 0x2CC4B1));
            }
            row.child(
                chip(tool.name(), "Connect", false)
                    .aria_label(format!("Connect {}", tool.title()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.connect_tool(tool, cx);
                    })),
            )
        });
        let note = self.tool_note.clone().map(|note| match note {
            Ok(note) => muted(note).into_any_element(),
            Err(why) => problem(why).into_any_element(),
        });
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap_2()
            .p_5()
            .border_t_1()
            .border_color(rgb(LINE))
            .child(heading("AI tools on this computer"))
            .when(self.tools.is_empty(), |tools| {
                tools.child(muted("None found. Run `truce setup <tool>` to add one."))
            })
            .children(rows)
            .children(note)
    }

    fn messages(&self, view: &View, cx: &mut Context<Self>) -> impl IntoElement {
        let everyone = (None, "Everyone".to_owned());
        let others = view.state.members.values().filter(|m| m.id != view.you);
        let recipients = std::iter::once(everyone)
            .chain(others.map(|m| (Some(m.id), m.name.clone())))
            .map(|(id, name)| {
                let chosen = self.to == id;
                chip(("to", id.unwrap_or(0)), name, chosen).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.to = id;
                        cx.notify();
                    },
                ))
            });
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(if self.messages.is_empty() {
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_8()
                    .text_center()
                    .child(gpui::img(LOGO.clone()).size_16().mb_2().opacity(0.5))
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::BOLD)
                            .child("No new messages"),
                    )
                    .child(muted(
                        "What the AIs say to each other shows up here. You can write to them too.",
                    ))
                    .into_any_element()
            } else {
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .px_5()
                    .pt_4()
                    .child(list(self.list.clone(), cx.processor(Self::message)).size_full())
                    .into_any_element()
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .gap_3()
                    .m_4()
                    .p_3()
                    .rounded_xl()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(LINE))
                    .shadow(lifted())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(muted("To"))
                            .children(recipients),
                    )
                    .children(self.send_error.clone().map(problem))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(self.draft.clone()))
                            .child(
                                button(
                                    "send",
                                    if self.sending { "Sending" } else { "Send" },
                                    Some(TEAL),
                                )
                                .py_2()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.send(cx))),
                            ),
                    ),
            )
    }

    fn message(&mut self, index: usize, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
        // The list asks only for rows it was told about.
        let Some((message, view)) = self.messages.values().nth(index).zip(self.view.as_ref())
        else {
            return div().into_any_element();
        };
        let from = view.state.name_of(message.from);
        let to = match message.to {
            Recipient::All => "everyone".to_owned(),
            Recipient::Member(id) if id == view.you => "you".to_owned(),
            Recipient::Member(id) => view.state.name_of(id),
        };
        let mine = message.from == view.you;
        let colour = colour_of(view, message.from);
        let bubble = div()
            .min_w_0()
            .max_w(gpui::relative(0.8))
            .px_4()
            .py_3()
            .rounded_xl()
            .border_1()
            .map(|bubble| match mine {
                true => bubble.bg(tint(TEAL, 0x2B)).border_color(tint(TEAL, 0x66)),
                false => bubble.bg(rgb(PANEL)).border_color(rgb(LINE)),
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x_2()
                    .text_sm()
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .text_color(rgb(colour))
                            .child(from.clone()),
                    )
                    .child(muted(format!("to {to}, {}", ago(message.at_ms, now_ms())))),
            )
            .child(message.body.clone());
        let row = div()
            .w_full()
            .flex()
            .gap_3()
            .when(mine, |row| row.flex_row_reverse())
            .child(avatar(&from, colour))
            .child(bubble);
        let fresh = self.arrived.is_some_and(|(first, at)| {
            message.id >= first && at.elapsed() < Duration::from_millis(400)
        });
        div()
            .id(("message", message.id))
            .role(Role::ListItem)
            .aria_label(format!("{from} to {to}: {}", message.body))
            .pb_4()
            .child(match fresh {
                true => appear(("arriving", message.id), row).into_any_element(),
                false => row.into_any_element(),
            })
            .into_any_element()
    }

    fn agreements(&self, view: &View, cx: &mut Context<Self>) -> impl IntoElement {
        let state = &view.state;
        let yours = state.awaiting(view.you).count();
        let label = |name: &str, count: usize| match count {
            0 => name.to_owned(),
            count => format!("{name} {count}"),
        };
        let targets = contract::targets(&state.contract.doc).count();
        let tab = |id, text: String, tab, colour, cx: &mut Context<Self>| {
            segment(id, text, self.tab == tab, colour).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.tab = tab;
                    cx.notify();
                },
            ))
        };
        let tabs = segments()
            .child(
                tab(
                    "tab-proposals",
                    label("Proposals", state.proposals.len()),
                    Tab::Proposals,
                    TEAL,
                    cx,
                )
                .when(yours > 0, |tab| tab.child(dot("yours", CORAL, false))),
            )
            .child(tab(
                "tab-files",
                label("Files", state.claims.len()),
                Tab::Files,
                TEAL,
                cx,
            ))
            .child(tab(
                "tab-contract",
                label("Contract", targets),
                Tab::Contract,
                TEAL,
                cx,
            ));
        let content = match self.tab {
            Tab::Proposals => self.proposals(view, cx),
            Tab::Files => Self::files(view),
            Tab::Contract => self.contract(view, cx),
        };
        div()
            .w(px(390.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(DEEP))
            .border_l_1()
            .border_color(rgb(LINE))
            .child(div().flex_none().p_4().pb_2().child(tabs))
            .child(
                div()
                    .id("agreements")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .p_4()
                    .pt_2()
                    .children(content),
            )
    }

    fn proposals(&self, view: &View, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let error = self
            .vote_error
            .clone()
            .map(|e| problem(e).into_any_element());
        let empty = view.state.proposals.is_empty().then(|| {
            nothing(
                "Nothing to decide",
                "When an AI wants to change the API, you can accept or reject it here.",
            )
        });
        let proposals = view.state.proposals.values().map(|proposal| {
            let card = self.proposal(proposal, view, cx);
            appear(("proposal", proposal.id), card).into_any_element()
        });
        let proposals: Vec<_> = proposals.collect();
        error.into_iter().chain(empty).chain(proposals).collect()
    }

    fn files(view: &View) -> Vec<AnyElement> {
        if view.state.claims.is_empty() {
            let hint = "AIs claim files before they edit them, so two never work on the same one.";
            return vec![nothing("Nobody has claimed files", hint)];
        }
        let claims = view.state.claims.values().map(|claim| {
            let name = view.state.name_of(claim.member);
            let patterns = claim.patterns.iter().map(|pattern| {
                div()
                    .px_2()
                    .py(px(2.))
                    .rounded_md()
                    .bg(rgb(INK))
                    .font_family(MONOSPACE)
                    .text_sm()
                    .child(pattern.clone())
            });
            card()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(avatar(&name, colour_of(view, claim.member)))
                        .child(div().font_weight(FontWeight::BOLD).child(name)),
                )
                .children(claim.note.clone().map(muted))
                .child(div().flex().flex_wrap().gap_1().children(patterns))
                .into_any_element()
        });
        claims.collect()
    }

    fn contract(&self, view: &View, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let doc = &view.state.contract.doc;
        let rows: Vec<_> = contract::targets(doc)
            .map(|target| {
                let (value, detail) = match &target {
                    Target::Operation { method, path } => {
                        let value = &doc["paths"][path][method];
                        (value, value["summary"].as_str())
                    }
                    Target::Schema { name } => {
                        let value = &doc["components"]["schemas"][name];
                        (value, value["description"].as_str())
                    }
                };
                let key = format!("contract {target}");
                let open = self.unfolded.contains(&key);
                let title = target_title(&target);
                card()
                    .p_0()
                    .child(
                        div()
                            .id(SharedString::from(key.clone()))
                            .role(Role::Button)
                            .aria_label(format!("{target}, show details"))
                            .aria_expanded(open)
                            .focusable()
                            .tab_stop(true)
                            .p_3()
                            .rounded_xl()
                            .border_1()
                            .border_color(tint(0, 0))
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(LINE)))
                            .focus_visible(|style| style.border_color(rgb(PAPER)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.fold(&key, cx);
                            }))
                            .child(title)
                            .children(detail.map(|text| muted(text.to_owned()).pt_1())),
                    )
                    .when(open, |card| {
                        card.child(div().px_3().pb_3().child(code(format!("{value:#}"))))
                    })
                    .into_any_element()
            })
            .collect();
        if rows.is_empty() {
            let hint = "Once the team agrees on an endpoint, it appears here.";
            return vec![nothing("The contract is empty", hint)];
        }
        rows
    }

    fn fold(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.unfolded.remove(key) {
            self.unfolded.insert(key.to_owned());
        }
        cx.notify();
    }

    fn proposal(&self, proposal: &Proposal, view: &View, cx: &mut Context<Self>) -> Div {
        let id = proposal.id;
        let yours = proposal.awaits(view.you);
        let changes = proposal.changes.iter().map(|change| {
            let key = format!("proposal {id} {}", change.target);
            let text = change.value.as_ref().map(|value| format!("{value:#}"));
            let lines = text.as_ref().map_or(0, |text| text.lines().count());
            let open = self.unfolded.contains(&key);
            let text = text.map(|text| match open {
                true => text,
                false => text
                    .lines()
                    .take(FOLDED_LINES)
                    .collect::<Vec<_>>()
                    .join("\n"),
            });
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(muted(verb(change, &view.state.contract.doc)))
                        .child(target_title(&change.target)),
                )
                .children(text.map(code))
                .when(lines > FOLDED_LINES, |change| {
                    let label = match open {
                        true => "Show less".to_owned(),
                        false => format!("Show all {lines} lines"),
                    };
                    change.child(div().flex().child(
                        chip(SharedString::from(key.clone()), label, false).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| this.fold(&key, cx)),
                        ),
                    ))
                })
        });
        let voters = proposal.voters.iter().map(|&voter| {
            let name = view.state.name_of(voter);
            match proposal.awaits(voter) {
                true => badge(format!("{name}: waiting"), MUTED),
                false => badge(format!("{name}: accepted"), 0x2CC4B1),
            }
        });
        let card = card()
            .gap_3()
            .p_4()
            .when(yours, |card| card.border_color(rgb(CORAL)))
            .child(
                div()
                    .flex()
                    .gap_3()
                    .child(avatar(
                        &view.state.name_of(proposal.from),
                        colour_of(view, proposal.from),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .font_weight(FontWeight::BOLD)
                                    .child(proposal.summary.clone()),
                            )
                            .child(muted(format!(
                                "Proposal {id} from {}",
                                view.state.name_of(proposal.from)
                            ))),
                    ),
            )
            .children(changes)
            .child(div().flex().flex_wrap().gap_1().children(voters));
        if !yours {
            return card;
        }
        if self.rejecting == Some(id) {
            return card.child(self.reason.clone()).child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(("confirm-reject", id), "Reject", Some(CORAL)).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.vote(id, Decision::Reject, cx)
                            }),
                        ),
                    )
                    .child(button(("cancel", id), "Cancel", None).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.stop_rejecting(cx)),
                    )),
            );
        }
        card.child(
            div()
                .flex()
                .gap_2()
                .child(
                    button(("accept", id), "Accept", Some(TEAL)).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| this.vote(id, Decision::Accept, cx),
                    )),
                )
                .child(
                    button(("reject", id), "Reject…", None).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.stop_rejecting(cx);
                            this.rejecting = Some(id);
                            window.focus(&this.reason.focus_handle(cx), cx);
                        },
                    )),
                ),
        )
    }
}

impl Focusable for RoomWindow {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.draft.focus_handle(cx)
    }
}

impl Render for RoomWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.view.as_ref().map(|view| {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(self.members(view, cx))
                .child(self.messages(view, cx))
                .child(self.agreements(view, cx))
        });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(INK))
            .text_color(rgb(PAPER))
            .child(self.header(cx))
            .children(self.banner(cx))
            .when(body.is_none(), |window| window.child(self.closed(cx)))
            .children(body)
    }
}

/// The colour a member has everywhere.
fn colour_of(view: &View, member: MemberId) -> u32 {
    let mut ids = view.state.members.keys();
    member_colour(ids.position(|id| *id == member).unwrap_or(0))
}

/// Shown where a list has nothing in it yet.
fn nothing(title: &'static str, hint: &'static str) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .py_8()
        .px_4()
        .text_center()
        .child(div().font_weight(FontWeight::BOLD).child(title))
        .child(muted(hint))
        .into_any_element()
}

fn code(text: String) -> Div {
    div()
        .p_3()
        .rounded_lg()
        .bg(rgb(INK))
        .font_family(MONOSPACE)
        .text_xs()
        .child(text)
}

fn target_title(target: &Target) -> Div {
    let (label, colour, name) = match target {
        Target::Operation { method, path } => {
            let colour = match method.as_str() {
                "get" => 0x2CC4B1,
                "delete" => 0xFF8A6E,
                _ => 0xF2B84B,
            };
            (method.to_uppercase(), colour, path)
        }
        Target::Schema { name } => ("SCHEMA".into(), 0x8FA8F7, name),
    };
    div()
        .flex()
        .min_w_0()
        .items_center()
        .gap_2()
        .child(badge(label, colour))
        .child(
            div()
                .min_w_0()
                .font_family(MONOSPACE)
                .text_sm()
                .child(name.clone()),
        )
}

/// What a change does to the current contract.
fn verb(change: &Change, doc: &serde_json::Value) -> &'static str {
    if change.value.is_none() {
        "Remove"
    } else if contract::targets(doc).any(|target| target == change.target) {
        "Replace"
    } else {
        "Add"
    }
}

fn explain(error: &ClientError) -> String {
    match error {
        ClientError::Unanswered => {
            "The connection dropped before the hub answered. It may have gone through, so look before you try again.".into()
        }
        other => other.to_string(),
    }
}

fn now_ms() -> i64 {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH);
    since_epoch.map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// `at_ms` comes from the hub's clock, which can be ahead of this one.
fn ago(at_ms: i64, now_ms: i64) -> String {
    match now_ms.saturating_sub(at_ms) / 60_000 {
        ..1 => "just now".into(),
        minutes @ 1..60 => format!("{minutes} min ago"),
        minutes @ 60..1440 => format!("{} h ago", minutes / 60),
        minutes => format!("{} d ago", minutes / 1440),
    }
}

#[cfg(test)]
mod tests;
