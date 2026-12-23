//! Opens or joins a Truce room in a window, and lets a person take part in it.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod input;
mod room;
mod start;
mod ui;

use std::path::PathBuf;

use gpui::{
    App, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, actions, prelude::*, px,
    size,
};
use truce_mcp::project::{Project, ProjectError};

use crate::start::Start;

actions!(truce, [FocusNext, FocusPrevious]);

fn main() -> anyhow::Result<()> {
    let argument = std::env::args_os().nth(1).map(PathBuf::from);
    let named = argument.is_some();
    let dir = match argument {
        Some(dir) => std::path::absolute(dir)?,
        None => std::env::current_dir()?,
    };
    let project = Project::find(&dir);
    // Started from a menu, the current folder is an arbitrary one.
    let folder = (named || dir.join(".git").exists() || project.is_ok()).then_some(dir);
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

        let bounds = Bounds::centered(None, size(px(1240.), px(800.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(980.), px(560.))),
            titlebar: Some(TitlebarOptions {
                title: Some("Truce".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let error = match &project {
            Err(ProjectError::NotFound(_)) | Ok(_) => None,
            Err(error) => Some(error.to_string()),
        };
        cx.open_window(options, move |_, cx| {
            cx.new(|cx| {
                let mut start = Start::new(folder, error, tokio, cx);
                if let Ok(project) = project {
                    start.show_room(project, cx);
                }
                start
            })
        })
        .detach_and_log_err(cx);
        cx.activate(true);
    });
    Ok(())
}
