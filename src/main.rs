#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod app;
mod git;

use gpui::{App, Bounds, WindowBounds, WindowOptions, prelude::*, px, size};
use gpui_component::{Root, Theme, ThemeMode};
use gpui_platform::application;

fn main() {
    let start_dir = std::env::args().nth(1);
    application().with_assets(gpui_kit_assets::AllAssets).run(move |cx: &mut App| {
        gpui_component::init(cx);
        let dark = app::load_theme_dark();
        Theme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
        let bounds = Bounds::centered(None, size(px(1180.), px(760.)), cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions { title: Some("Git Easy".into()), ..Default::default() }),
                ..Default::default()
            },
            move |window, cx| {
                let view = cx.new(|cx| app::GitEasy::new(start_dir.clone(), dark, window, cx));
                cx.new(|cx| Root::new(view, window, cx))
            },
        )
        .detach_and_log_err(cx);
        cx.activate(true);
    });
}
