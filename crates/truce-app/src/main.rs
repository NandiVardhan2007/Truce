//! Shows a Truce room in a window, and lets a person vote and send messages.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod input;
mod room;

use std::{path::PathBuf, sync::Arc};

use gpui::{
    App, Bounds, Context, KeyBinding, Render, SharedString, TitlebarOptions, Window, WindowBounds,
    WindowOptions, actions, div, prelude::*, px, rgb, size,
};
use truce_mcp::{client::HubClient, project::Project};

use crate::room::{INK, PAPER, RoomWindow};

actions!(truce, [FocusNext, FocusPrevious]);

/// Shown instead of the room when the project can't be loaded.
struct Problem(SharedString);

impl Render for Problem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p_8()
            .flex()
            .flex_col()
            .justify_center()
            .gap_2()
            .bg(rgb(INK))
            .text_color(rgb(PAPER))
            .child(div().text_xl().child("Truce can't open a room here"))
            .child(self.0.clone())
            .child("Start truce-app in your project folder, or run: truce-app <folder>")
    }
}

fn main() -> anyhow::Result<()> {
    let dir = match std::env::args_os().nth(1) {
        Some(dir) => std::path::absolute(PathBuf::from(dir))?,
        None => std::env::current_dir()?,
    };
    let project = Project::find(&dir);
    // GPUI has its own executor, but the hub connection needs Tokio's.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()?;
    let tokio = runtime.handle().clone();

    gpui_platform::application().run(move |cx: &mut App| {
        input::bind_keys(cx);
        cx.bind_keys([
            KeyBinding::new("tab", FocusNext, None),
            KeyBinding::new("shift-tab", FocusPrevious, None),
        ]);
        cx.on_window_closed(|cx, _| cx.quit()).detach();

        let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(860.), px(480.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Truce".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        match project {
            Ok(Project {
                config,
                credentials,
                ..
            }) => {
                let _guard = tokio.enter();
                let client = HubClient::start(config.hub, config.room, credentials.member_token);
                let tokio = tokio.clone();
                cx.open_window(options, move |_, cx| {
                    cx.new(|cx| RoomWindow::new(Arc::new(client), tokio, cx))
                })
                .detach_and_log_err(cx);
            }
            Err(error) => cx
                .open_window(options, move |_, cx| {
                    cx.new(|_| Problem(error.to_string().into()))
                })
                .detach_and_log_err(cx),
        }
        cx.activate(true);
    });
    Ok(())
}
