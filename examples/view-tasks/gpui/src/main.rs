//! A native GPUI client for an Autumn app that speaks autumn-view's wire
//! format.
//!
//! The client knows no app. It asks the server for a screen as JSON, draws
//! whatever `View` comes back, posts the action a button carries, and applies
//! the outcome: it replaces the regions the server names and follows a
//! navigate effect. Colors and sizes come from autumn-ui's token
//! table, which also writes the web's `tokens.css`.
//!
//! ```text
//! view-tasks-gpui --url http://127.0.0.1:3000/
//! view-tasks-gpui --json-file screen.json
//! ```

#![forbid(unsafe_code)]

mod app;
mod apply;
mod args;
mod ask;
mod columns;
mod controls;
mod edit;
mod field;
mod net;
mod render;
mod table;
mod theme;

use std::process::ExitCode;

use gpui::{
    App, AppContext, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};

use crate::app::{Client, FocusNext, FocusPrev, Source};
use crate::args::Command;
use crate::net::Origin;
use crate::theme::Theme;

fn main() -> ExitCode {
    let (source, scheme) = match args::parse(std::env::args().skip(1)) {
        Ok(Command::Help) => {
            print!("{}", args::USAGE);
            return ExitCode::SUCCESS;
        }
        Ok(Command::Run { source, scheme }) => (source, scheme),
        Err(err) => {
            eprintln!("view-tasks-gpui: {err}");
            return ExitCode::from(2);
        }
    };
    // Check the URL before a window opens, so a typo fails at once.
    let (source, path) = match source {
        args::Source::Server(url) => match Origin::split(&url) {
            Ok((origin, path)) => (Source::remote(origin), path),
            Err(err) => {
                eprintln!("view-tasks-gpui: {err}");
                return ExitCode::from(2);
            }
        },
        args::Source::File(file) => (Source::File(file), "/".to_owned()),
    };
    let theme = Theme::load(scheme);
    // With no display server GPUI starts headless: the window lays out but
    // nothing draws, and the process waits forever. Say so instead.
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    if gpui::guess_compositor() == "headless" {
        eprintln!(
            "view-tasks-gpui: no display: set WAYLAND_DISPLAY or DISPLAY, or run under xvfb-run"
        );
        return ExitCode::FAILURE;
    }

    gpui_platform::application().run(move |cx: &mut App| {
        let mut theme = theme;
        // `--font-family` names CSS families; draw with the first one this
        // machine has, as a browser would.
        let installed = cx.text_system().all_font_names();
        let pick = |families| theme::pick_font(families, &installed, theme::fontconfig_family);
        theme.font = pick(theme.font_families);
        theme.mono = pick(theme.mono_families);
        cx.bind_keys([
            KeyBinding::new("tab", FocusNext, None),
            KeyBinding::new("shift-tab", FocusPrev, None),
        ]);
        cx.bind_keys(field::key_bindings());
        let bounds = Bounds::centered(None, size(px(880.0), px(760.0)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("view-tasks".into()),
                ..TitlebarOptions::default()
            }),
            ..WindowOptions::default()
        };
        let opening = cx.open_window(options, move |window, cx| {
            cx.new(|cx| Client::new(source, path, theme, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(err) = opening.await {
                eprintln!("view-tasks-gpui: could not open a window: {err:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
    ExitCode::SUCCESS
}
