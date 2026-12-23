//! The room: members, messages, proposals and claims, kept current.

use std::{
    collections::BTreeMap,
    sync::{Arc, LazyLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use gpui::{
    AnyElement, ClickEvent, Context, ElementId, Entity, Focusable, FollowMode, FontWeight, Image,
    ImageFormat, ListAlignment, ListState, Render, Role, SharedString, Stateful, Subscription,
    Window, div, img, list, prelude::*, px, rgb,
};
use tokio::runtime::Handle;
use truce_core::{
    Change, Command, Decision, Event, MemberId, Message, Proposal, Recipient, contract,
};
use truce_mcp::client::{ClientError, HubClient, Link, View};

use crate::input::{Submitted, TextInput};

// The palette from assets/BRAND.md. The last two are mixes of Ink and Paper.
pub const INK: u32 = 0x14182B;
pub const TEAL: u32 = 0x12A594;
pub const CORAL: u32 = 0xFF6B4A;
pub const PAPER: u32 = 0xFAF7F2;
pub const PANEL: u32 = 0x20253B;
pub const MUTED: u32 = 0x9A9BA6;

const MONOSPACE: &str = if cfg!(windows) {
    "Consolas"
} else if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "DejaVu Sans Mono"
};

static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    let png = include_bytes!("../../../assets/favicon.png").to_vec();
    Arc::new(Image::from_bytes(ImageFormat::Png, png))
});

pub struct RoomWindow {
    client: Arc<HubClient>,
    tokio: Handle,
    /// The last known room, which stays on screen while reconnecting.
    view: Option<View>,
    /// Why there is no connection, or `None` if there is one.
    offline: Option<String>,
    /// Every message seen since the window opened. The hub leaves out the ones
    /// already read when it reconnects, so `view` can lose them.
    messages: BTreeMap<u64, Message>,
    list: ListState,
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
    _subscriptions: [Subscription; 2],
}

impl RoomWindow {
    pub fn new(client: Arc<HubClient>, tokio: Handle, cx: &mut Context<Self>) -> Self {
        let draft = cx.new(|cx| TextInput::new("Write a message", cx));
        let reason = cx.new(|cx| TextInput::new("Why? Their AI will see this (optional)", cx));
        let subscriptions = [
            cx.subscribe(&draft, |this, _, _: &Submitted, cx| this.send(cx)),
            cx.subscribe(&reason, |this, _, _: &Submitted, cx| {
                if let Some(id) = this.rejecting {
                    this.vote(id, Decision::Reject, cx);
                }
            }),
        ];

        let mut link = client.link();
        cx.spawn(async move |this, cx| {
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
        })
        .detach();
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
        Self {
            client,
            tokio,
            view: None,
            offline: Some("connecting".into()),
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

    fn show(&mut self, now: Result<View, String>, cx: &mut Context<Self>) {
        match now {
            Ok(view) => {
                self.offline = None;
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
            Err(why) => self.offline = Some(why),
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

    fn header(&self) -> impl IntoElement {
        let (dot, status) = match (&self.offline, &self.view) {
            (None, _) => (TEAL, "Connected".to_owned()),
            (Some(why), Some(_)) => (CORAL, format!("Reconnecting: {why}")),
            (Some(why), None) => (CORAL, format!("Not connected: {why}")),
        };
        let room = self.view.as_ref().map(|view| {
            let version = match view.state.contract.version {
                0 => "No contract yet".to_owned(),
                version => format!("Contract version {version}"),
            };
            (view.state.name.clone(), version)
        });
        div()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(rgb(PANEL))
            .child(img(LOGO.clone()).size_8().flex_none())
            .when_some(room, |header, (name, version)| {
                header
                    .child(div().text_xl().font_weight(FontWeight::BOLD).child(name))
                    .child(div().text_color(rgb(MUTED)).child(version))
            })
            .child(div().flex_1())
            .child(div().size_2().flex_none().rounded_full().bg(rgb(dot)))
            .child(
                div()
                    .id("connection")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .max_w(px(480.))
                    .truncate()
                    .child(status),
            )
    }

    fn members(view: &View) -> impl IntoElement {
        let members = view.state.members.values().map(|member| {
            let online = view.online.contains(&member.id);
            let you = if member.id == view.you { " (you)" } else { "" };
            let presence = if online { "online" } else { "offline" };
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().size_2().flex_none().rounded_full().bg(rgb(if online {
                            TEAL
                        } else {
                            MUTED
                        })))
                        .child(
                            div()
                                .min_w_0()
                                .font_weight(FontWeight::BOLD)
                                .child(format!("{}{you}", member.name)),
                        ),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(MUTED))
                        .child(format!("{}, {presence}", member.tool)),
                )
                .children(
                    member
                        .working_on
                        .clone()
                        .map(|text| div().text_sm().child(text)),
                )
        });
        column("members", px(220.))
            .child(heading("Members"))
            .children(members)
    }

    fn messages(&self, view: &View, cx: &mut Context<Self>) -> impl IntoElement {
        let everyone = (None, "Everyone".to_owned());
        let others = view.state.members.values().filter(|m| m.id != view.you);
        let recipients = std::iter::once(everyone)
            .chain(others.map(|m| (Some(m.id), m.name.clone())))
            .map(|(id, name)| {
                let chosen = self.to == id;
                button(("to", id.unwrap_or(0)), name, chosen.then_some(TEAL))
                    .aria_selected(chosen)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.to = id;
                        cx.notify();
                    }))
            });
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .border_x_1()
            .border_color(rgb(PANEL))
            .child(heading("Messages"))
            .child(if self.messages.is_empty() {
                div()
                    .flex_1()
                    .text_color(rgb(MUTED))
                    .child("Nothing new. Messages show up here as they arrive.")
                    .into_any_element()
            } else {
                list(self.list.clone(), cx.processor(Self::message))
                    .flex_1()
                    .into_any_element()
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().text_color(rgb(MUTED)).child("To"))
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
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.send(cx))),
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
        div()
            .id(("message", message.id))
            .role(Role::ListItem)
            .aria_label(format!("{from} to {to}: {}", message.body))
            .pb_3()
            .child(
                div()
                    .p_3()
                    .rounded_md()
                    .bg(rgb(PANEL))
                    .border_l_2()
                    .border_color(rgb(if mine { TEAL } else { CORAL }))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .text_sm()
                            .child(div().font_weight(FontWeight::BOLD).child(from))
                            .child(
                                div()
                                    .text_color(rgb(MUTED))
                                    .child(format!("to {to}, {}", ago(message.at_ms, now_ms()))),
                            ),
                    )
                    .child(message.body.clone()),
            )
            .into_any_element()
    }

    fn agreements(&self, view: &View, cx: &mut Context<Self>) -> impl IntoElement {
        let proposals: Vec<_> = view
            .state
            .proposals
            .values()
            .map(|proposal| self.proposal(proposal, view, cx))
            .collect();
        let claims = view.state.claims.values().map(|claim| {
            div()
                .p_3()
                .rounded_md()
                .bg(rgb(PANEL))
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .child(view.state.name_of(claim.member)),
                )
                .children(claim.patterns.iter().map(|pattern| {
                    div()
                        .font_family(MONOSPACE)
                        .text_sm()
                        .child(pattern.clone())
                }))
                .children(
                    claim
                        .note
                        .clone()
                        .map(|note| div().text_sm().text_color(rgb(MUTED)).child(note)),
                )
        });
        column("agreements", px(380.))
            .child(heading("Open proposals"))
            .children(self.vote_error.clone().map(problem))
            .when(proposals.is_empty(), |column| {
                column.child(div().text_color(rgb(MUTED)).child("Nothing to decide"))
            })
            .children(proposals)
            .child(heading("Claimed files"))
            .when(view.state.claims.is_empty(), |column| {
                column.child(
                    div()
                        .text_color(rgb(MUTED))
                        .child("Nobody has claimed files"),
                )
            })
            .children(claims)
    }

    fn proposal(
        &self,
        proposal: &Proposal,
        view: &View,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = proposal.id;
        let yours = proposal.awaits(view.you);
        let changes = proposal.changes.iter().map(|change| {
            let title = format!(
                "{} {}",
                verb(change, &view.state.contract.doc),
                change.target
            );
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_sm().font_weight(FontWeight::BOLD).child(title))
                .children(change.value.as_ref().map(|value| {
                    div()
                        .p_2()
                        .rounded_md()
                        .bg(rgb(INK))
                        .font_family(MONOSPACE)
                        .text_xs()
                        .child(format!("{value:#}"))
                }))
        });
        let waiting: Vec<_> = proposal
            .voters
            .iter()
            .filter(|voter| proposal.awaits(**voter))
            .map(|voter| view.state.name_of(*voter))
            .collect();
        let card = div()
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(rgb(PANEL))
            .border_l_2()
            .border_color(rgb(if yours { CORAL } else { MUTED }))
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .child(proposal.summary.clone()),
            )
            .child(div().text_sm().text_color(rgb(MUTED)).child(format!(
                "Proposal {id} from {}. Waiting for {}.",
                view.state.name_of(proposal.from),
                waiting.join(", ")
            )))
            .children(changes);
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

impl Render for RoomWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.view.as_ref().map(|view| {
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .child(Self::members(view))
                .child(self.messages(view, cx))
                .child(self.agreements(view, cx))
        });
        div()
            .id("room")
            .on_action(|_: &crate::FocusNext, window, cx| window.focus_next(cx))
            .on_action(|_: &crate::FocusPrevious, window, cx| window.focus_prev(cx))
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(INK))
            .text_color(rgb(PAPER))
            .child(self.header())
            .children(body)
    }
}

fn column(id: &'static str, width: gpui::Pixels) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .w(width)
        .flex_none()
        .h_full()
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
}

fn heading(text: &'static str) -> impl IntoElement {
    div()
        .id(text)
        .role(Role::Heading)
        .aria_label(text)
        .flex_none()
        .text_sm()
        .font_weight(FontWeight::BOLD)
        .text_color(rgb(MUTED))
        .child(text)
}

fn problem(text: String) -> impl IntoElement {
    div()
        .id("problem")
        .role(Role::Alert)
        .aria_label(text.clone())
        .text_sm()
        .text_color(rgb(CORAL))
        .child(text)
}

/// A button filled with `colour`, or only outlined.
fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    colour: Option<u32>,
) -> Stateful<gpui::Div> {
    let (id, label) = (id.into(), label.into());
    let selector = id.to_string();
    div()
        .id(id)
        .debug_selector(move || selector)
        .role(Role::Button)
        .aria_label(label.clone())
        .focusable()
        .tab_stop(true)
        .flex_none()
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(colour.unwrap_or(MUTED)))
        .when_some(colour, |button, colour| {
            button.bg(rgb(colour)).text_color(rgb(INK))
        })
        .cursor_pointer()
        .hover(|style| style.opacity(0.85))
        .focus_visible(|style| style.border_color(rgb(PAPER)))
        .child(label)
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
