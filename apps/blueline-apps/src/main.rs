mod ota;
mod power;
mod ui;

use std::path::Path;

use gpui::{
    App, Bounds, Focusable, TitlebarOptions, WindowBackgroundAppearance, WindowBounds,
    WindowOptions, prelude::*, px, size,
};
use gpui_platform::application;

#[derive(Clone, Copy, PartialEq, Eq)]
enum AppMode {
    Power,
    Ota,
}

fn detect_mode() -> AppMode {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--ota") {
        return AppMode::Ota;
    }
    if args.iter().any(|a| a == "--power") {
        return AppMode::Power;
    }
    if let Some(arg0) = args.first()
        && let Some(name) = Path::new(arg0).file_name().and_then(|s| s.to_str())
        && name.contains("ota")
    {
        return AppMode::Ota;
    }
    AppMode::Power
}

fn main() {
    unsafe {
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }

    let mode = detect_mode();

    application()
        .with_assets(denial_look_gpui::Assets)
        .run(move |cx: &mut App| {
            denial_look_gpui::zoom_app(denial_look::Surface::Window);

            let (title, app_id) = match mode {
                AppMode::Power => ("电源与旁路", "org.blueline.power"),
                AppMode::Ota => ("系统更新", "org.blueline.ota"),
            };

            let bounds = Bounds::centered(None, size(px(412.), px(820.)), cx);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                titlebar: Some(TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                app_id: Some(app_id.into()),
                ..Default::default()
            };

            match mode {
                AppMode::Power => {
                    let open = cx.open_window(options, |window, cx| {
                        cx.new(|cx| power::PowerView::new(window, cx))
                    });
                    cx.spawn(async move |cx| {
                        if let Ok(window) = open.await {
                            let _ = window.update(cx, |view, window, cx| {
                                window.focus(&view.focus_handle(cx), cx);
                            });
                        }
                    })
                    .detach();
                }
                AppMode::Ota => {
                    let open = cx.open_window(options, |window, cx| {
                        cx.new(|cx| ota::OtaView::new(window, cx))
                    });
                    cx.spawn(async move |cx| {
                        if let Ok(window) = open.await {
                            let _ = window.update(cx, |view, window, cx| {
                                window.focus(&view.focus_handle(cx), cx);
                            });
                        }
                    })
                    .detach();
                }
            }

            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.activate(true);
        });
}
