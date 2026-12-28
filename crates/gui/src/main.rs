//! janus-gui: desktop front end. Runs as the normal user; every privileged
//! step goes through `janus-helper` (via polkit), never through this process.

mod job;
mod model;
mod ui;

use gpui::{prelude::*, px, size, App, Bounds, WindowBounds, WindowOptions};
use gpui_platform::application;

fn main() {
    // Answered before anything needs a display, so that it works on a headless machine too.
    if std::env::args().any(|a| a == "--version") {
        println!("janus-gui {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    env_logger::init();
    application().run(|cx: &mut App| {
        let bounds = Bounds::centered(None, size(px(1180.), px(820.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |_, cx| cx.new(ui::JanusApp::new),
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
