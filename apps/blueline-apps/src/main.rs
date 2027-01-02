mod client;
mod manager;
mod ota;
mod ui;

use std::path::Path;

use gpui::{
    App, Bounds, Focusable, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, prelude::*, px, size,
};
use gpui_platform::application;
use manager::{PixelManagerView, Tab};

fn detect_initial_tab() -> Tab {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--ota") {
        return Tab::Ota;
    }
    if args.iter().any(|a| a == "--nfc") {
        return Tab::Nfc;
    }
    if args.iter().any(|a| a == "--peripherals") {
        return Tab::Peripherals;
    }
    if args.iter().any(|a| a == "--chips") {
        return Tab::Chips;
    }
    if args.iter().any(|a| a == "--power") {
        return Tab::Power;
    }
    if let Some(arg0) = args.first()
        && let Some(name) = Path::new(arg0).file_name().and_then(|s| s.to_str())
        && name.contains("ota")
    {
        return Tab::Ota;
    }
    Tab::Power
}

fn main() {
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }

    let initial_tab = detect_initial_tab();

    application()
        .with_assets(denial_look_gpui::Assets)
        .run(move |cx: &mut App| {
            denial_look_gpui::zoom_app(denial_look::Surface::Window);

            let bounds = Bounds::centered(None, size(px(412.), px(820.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                titlebar: Some(TitlebarOptions {
                    title: Some("Pixel Manager".into()),
                    ..Default::default()
                }),
                app_id: Some("org.blueline.manager".into()),
                ..Default::default()
            };

            let open = cx.open_window(options, move |window, cx| {
                cx.new(|cx| PixelManagerView::new(initial_tab, window, cx))
            });
            cx.spawn(async move |cx| {
                if let Ok(window) = open.await {
                    let _ = window.update(cx, |view, window, cx| {
                        window.focus(&view.focus_handle(cx), cx);
                    });
                }
            })
            .detach();

            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.activate(true);
        });
}
