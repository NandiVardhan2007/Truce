//! The first screen: host a room for a project, or join a teammate's.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, ClickEvent, Context, Entity, Focusable, FontWeight, PathPromptOptions,
    Render, Role, Subscription, Window, div, ease_out_quint, img, prelude::*, px, rgb,
};
use tokio::runtime::Handle;
use truce_cli::{
    commands::{self, Me},
    host::Host,
    setup::{self, Tool},
};
use truce_mcp::project::Project;

use crate::{
    input::{Submitted, TextInput},
    room::RoomWindow,
    ui::*,
};

/// The window's content: this screen, and then the room.
pub struct Start {
    tokio: Handle,
    room: Option<Entity<RoomWindow>>,
    joining: bool,
    folder: Option<PathBuf>,
    name: Entity<TextInput>,
    invite: Entity<TextInput>,
    /// The AI tools on this computer, and whether to connect each.
    tools: Vec<(Tool, bool)>,
    busy: bool,
    error: Option<String>,
    /// Move the focus on the next frame. Without a focus, the Tab key is dead.
    refocus: bool,
    _subscriptions: [Subscription; 2],
}

/// An opened room, and what to tell the person about it.
struct Opened {
    project: Project,
    host: Option<Host>,
    notice: Option<String>,
}

impl Start {
    pub fn new(
        folder: Option<PathBuf>,
        error: Option<String>,
        tokio: Handle,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| TextInput::new("Your name in the room, such as frontend", cx));
        let invite = cx.new(|cx| TextInput::new("Paste the invite: truce join …", cx));
        let subscriptions = [
            cx.subscribe(&name, |this, _, _: &Submitted, cx| this.open(cx)),
            cx.subscribe(&invite, |this, _, _: &Submitted, cx| this.open(cx)),
        ];
        Self {
            tokio,
            room: None,
            joining: false,
            folder,
            name,
            invite,
            tools: setup::detected().into_iter().map(|t| (t, true)).collect(),
            busy: false,
            error,
            refocus: true,
            _subscriptions: subscriptions,
        }
    }

    pub fn show_room(&mut self, project: Project, cx: &mut Context<Self>) -> Entity<RoomWindow> {
        let tokio = self.tokio.clone();
        let room = cx.new(|cx| RoomWindow::new(project, tokio, cx));
        self.room = Some(room.clone());
        self.refocus = true;
        cx.notify();
        room
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(folders))) = chosen.await else {
                return;
            };
            let Some(folder) = folders.into_iter().next() else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                this.error = None;
                // A project that is already in a room needs no form.
                if let Ok(project) = Project::find(&folder) {
                    this.show_room(project, cx);
                }
                this.folder = Some(folder);
                cx.notify();
            });
        })
        .detach();
    }

    fn open(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(folder) = self.folder.clone() else {
            self.error = Some("Choose your project's folder first.".into());
            return cx.notify();
        };
        let invite = match self.joining.then(|| self.invite.read(cx).text().parse()) {
            None => None,
            Some(Ok(invite)) => Some(invite),
            Some(Err(error)) => {
                self.error = Some(sentence(&error));
                return cx.notify();
            }
        };
        let name = self.name.read(cx).text().trim().to_owned();
        let tools: Vec<_> = self.tools.iter().filter(|t| t.1).map(|t| t.0).collect();
        let me = Me {
            member: (!name.is_empty()).then_some(name),
            tool: tools.first().copied(),
        };
        self.busy = true;
        self.error = None;
        let opening = self
            .tokio
            .spawn(async move { open(&folder, invite, me, &tools).await });
        cx.spawn(async move |this, cx| {
            let result = opening.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(Ok(opened)) => {
                        let room = this.show_room(opened.project, cx);
                        room.update(cx, |room, cx| {
                            if let Some(host) = opened.host {
                                room.hold(host, cx);
                            }
                            if let Some(notice) = opened.notice {
                                room.notify_person(notice, cx);
                            }
                        });
                    }
                    Ok(Err(error)) => this.error = Some(sentence(&error)),
                    Err(error) => this.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn welcome(&self) -> impl IntoElement {
        // The logo's two sides meet, as the teammates will.
        let half = |id, image: &std::sync::Arc<gpui::Image>, from: f32| {
            let meet = Animation::new(Duration::from_millis(1100)).with_easing(ease_out_quint());
            img(image.clone())
                .absolute()
                .top_0()
                .size_full()
                .with_animation(id, meet, move |half, now| {
                    half.left(px(from * (1. - now))).opacity(now)
                })
        };
        let step = |number: &'static str, text: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(avatar(number, 0x2CC4B1))
                .child(div().flex_1().min_w_0().child(text))
        };
        div()
            .w(px(440.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap_6()
            .p_10()
            .bg(rgb(DEEP))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .relative()
                    .size(px(132.))
                    .ml(px(-10.))
                    .child(half("left", &LOGO_LEFT, -70.))
                    .child(half("right", &LOGO_RIGHT, 70.)),
            )
            .child(
                div()
                    .text_size(px(34.))
                    .line_height(px(42.))
                    .font_weight(FontWeight::BOLD)
                    .child("Your AIs agree before your code collides."),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(step("1", "One person hosts the room on their computer."))
                    .child(step(
                        "2",
                        "Teammates paste the invite, each with their own AI.",
                    ))
                    .child(step("3", "The AIs agree on the API and claim their files.")),
            )
    }

    fn form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = |id, text, joining, cx: &mut Context<Self>| {
            segment(id, text, self.joining == joining, TEAL).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    if !this.busy {
                        this.joining = joining;
                        this.error = None;
                        cx.notify();
                    }
                },
            ))
        };
        let folder = match &self.folder {
            Some(folder) => folder.display().to_string(),
            None => "No folder chosen".into(),
        };
        let tools = self.tools.iter().enumerate();
        let tools = tools.map(|(index, &(tool, on))| {
            chip(tool.name(), tool.title(), on)
                .role(Role::CheckBox)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.tools[index].1 = !on;
                    cx.notify();
                }))
        });
        let tools: Vec<_> = tools.collect();
        let (go, about) = match self.joining {
            false => (
                "Open the room",
                "Runs on this computer. Teammates reach it through a free Cloudflare tunnel, and \
                 only people with your invite can enter.",
            ),
            true => (
                "Join the room",
                "Use your own clone of the project. Your AI keeps running on this computer.",
            ),
        };
        let go = match (self.busy, self.joining) {
            (true, false) => "Opening a tunnel. This can take half a minute…",
            (true, true) => "Joining…",
            (false, _) => go,
        };
        div()
            .w_full()
            .max_w(px(500.))
            // As tall as the longer form, so the tabs stay under the pointer.
            .min_h(px(600.))
            .flex()
            .flex_col()
            .gap_5()
            .p_8()
            .rounded_2xl()
            .bg(rgb(PANEL))
            .border_1()
            .border_color(rgb(LINE))
            .shadow(lifted())
            .child(
                segments()
                    .child(mode("mode-host", "Host a room", false, cx))
                    .child(mode("mode-join", "Join a room", true, cx)),
            )
            .child(
                field("Project folder").child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                // The end of a path says which project it is.
                                .text_ellipsis_start()
                                .text_color(rgb(match self.folder {
                                    Some(_) => PAPER,
                                    None => MUTED,
                                }))
                                .child(folder),
                        )
                        .child(button("folder", "Choose…", None).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.choose_folder(cx)),
                        )),
                ),
            )
            .when(self.joining, |form| {
                form.child(field("Invite").child(self.invite.clone()))
            })
            .child(field("Name").child(self.name.clone()))
            .child(
                field("AI tools to connect")
                    .when(self.tools.is_empty(), |field| {
                        field.child(muted("None found on this computer. You can add one later."))
                    })
                    .child(div().flex().flex_wrap().gap_2().children(tools)),
            )
            .children(self.error.clone().map(problem))
            .child(
                button("open", go, Some(TEAL))
                    .py_3()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .when(self.busy, |button| {
                        button.child(dot("opening", INK, true)).opacity(0.8)
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open(cx))),
            )
            .child(muted(about))
    }
}

impl Render for Start {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.refocus) {
            let first = match &self.room {
                Some(room) => room.focus_handle(cx),
                None => self.name.focus_handle(cx),
            };
            window.focus(&first, cx);
        }
        let screen = div()
            .id("window")
            .on_action(|_: &crate::FocusNext, window, cx| window.focus_next(cx))
            .on_action(|_: &crate::FocusPrevious, window, cx| window.focus_prev(cx))
            .size_full();
        if let Some(room) = &self.room {
            return screen.child(room.clone());
        }
        screen
            .flex()
            .bg(rgb(INK))
            .text_color(rgb(PAPER))
            .child(self.welcome())
            .child(
                div()
                    .id("form")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .items_center()
                    .p_8()
                    // Auto margins centre it, but let it scroll when it doesn't fit.
                    .child(
                        div()
                            .my_auto()
                            .w_full()
                            .flex()
                            .justify_center()
                            .child(self.form(cx)),
                    ),
            )
    }
}

fn field(label: &'static str) -> gpui::Div {
    div().flex().flex_col().gap_2().child(heading(label))
}

/// Hosts or joins, and connects the chosen tools.
async fn open(
    folder: &Path,
    invite: Option<commands::Invite>,
    me: Me,
    tools: &[Tool],
) -> anyhow::Result<Opened> {
    let root = commands::project_root(folder).await;
    let (project, host) = match invite {
        Some(invite) => (commands::accept(&root, invite, &me).await?, None),
        None => {
            let host = Host::start(&root, None, &me).await?;
            (host.project.clone(), Some(host))
        }
    };
    // The room is open by now, so a tool that can't be set up is only a notice.
    let mut notices = Vec::new();
    for tool in tools {
        notices.push(match setup::connect(*tool, &root) {
            Ok(_) => tool.next_step().to_owned(),
            Err(error) => format!("{}: {error:#}.", tool.title()),
        });
    }
    if !tools.is_empty() && !setup::on_path() {
        notices.push("`truce` isn't on your PATH, so AI tools can't start it yet.".into());
    }
    Ok(Opened {
        project,
        host,
        notice: (!notices.is_empty()).then(|| notices.join(" ")),
    })
}

/// An error and its causes, with a capital letter.
fn sentence(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    let mut chars = text.chars();
    let first = chars.next().into_iter().flat_map(char::to_uppercase);
    first.chain(chars).collect()
}

#[cfg(test)]
mod tests {
    use gpui::{Modifiers, TestAppContext};

    use super::*;

    #[gpui::test]
    fn asks_for_what_is_missing(cx: &mut TestAppContext) {
        let tokio = tokio::runtime::Runtime::new().unwrap();
        let handle = tokio.handle().clone();
        let (start, cx) = cx.add_window_view(|_, cx| {
            let mut start = Start::new(None, None, handle, cx);
            start.tools = Tool::ALL.map(|tool| (tool, true)).to_vec();
            start
        });
        let mut click = |id| {
            cx.run_until_parked();
            let bounds = cx.debug_bounds(id).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::default());
            cx.run_until_parked();
            start.read_with(cx, |start, _| start.error.clone())
        };
        assert!(click("open").unwrap().contains("folder"));
        assert_eq!(click("mode-join"), None);
        click("codex");
        start.update(cx, |start, _| start.folder = Some(".".into()));
        let mut click = |id| {
            let bounds = cx.debug_bounds(id).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::default());
            start.read_with(cx, |start, _| start.error.clone())
        };
        assert!(click("open").unwrap().contains("isn't an invite"));
        start.read_with(cx, |start, _| {
            assert!(!start.busy && start.room.is_none());
            assert!(!start.tools[1].1 && start.tools[0].1);
        });
    }

    #[gpui::test]
    fn works_without_a_mouse(cx: &mut TestAppContext) {
        let tokio = tokio::runtime::Runtime::new().unwrap();
        let handle = tokio.handle().clone();
        cx.update(|cx| {
            crate::input::bind_keys(cx);
            cx.bind_keys([gpui::KeyBinding::new("tab", crate::FocusNext, None)]);
        });
        let (start, cx) = cx.add_window_view(|_, cx| {
            let mut start = Start::new(None, None, handle, cx);
            start.tools = vec![(Tool::Codex, true)];
            start
        });
        cx.run_until_parked();
        cx.simulate_input("ana");
        cx.simulate_keystrokes("tab tab enter");
        // A button acts when the key is released.
        cx.simulate_event(gpui::KeyUpEvent {
            keystroke: gpui::Keystroke::parse("enter").unwrap(),
        });
        start.read_with(cx, |start, cx| {
            assert_eq!(start.name.read(cx).text(), "ana");
            assert!(start.error.as_ref().unwrap().contains("folder"));
        });
    }
}
