//! MDHearts: Hearts for Windows, macOS, Linux and the web.

// Hide the console window on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod anim;
mod app;
mod assets;
mod draw;
mod input;
mod layout;
mod overlays;
mod panels;
mod platform;
mod sound;
mod style;
mod table;
mod thinker;

use app::HeartsApp;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> eframe::Result {
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_title("MDHearts")
        .with_inner_size([1180.0, 800.0])
        .with_min_inner_size([640.0, 480.0])
        .with_app_id("mdhearts");
    if let Some(icon) = assets::window_icon() {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "MDHearts",
        options,
        Box::new(|cc| Ok(Box::new(HeartsApp::new(cc)))),
    )
}

#[cfg(target_arch = "wasm32")]
fn main() {
    use wasm_bindgen::JsCast;

    // The same binary runs inside the bot web worker (see worker.js), where there is no
    // window: serve bot jobs there instead of starting the UI.
    if js_sys::global().dyn_into::<web_sys::Window>().is_err() {
        thinker::run_worker();
        return;
    }
    console_error_panic_hook::set_once();
    let _ = eframe::WebLogger::init(log::LevelFilter::Info);
    wasm_bindgen_futures::spawn_local(async {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .expect("a document");
        let canvas = document
            .get_element_by_id("mdhearts_canvas")
            .expect("index.html has a canvas with id mdhearts_canvas")
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .expect("mdhearts_canvas is a canvas");
        let result = eframe::WebRunner::new()
            .start(
                canvas,
                eframe::WebOptions::default(),
                Box::new(|cc| Ok(Box::new(HeartsApp::new(cc)))),
            )
            .await;
        if let Some(loading) = document.get_element_by_id("loading") {
            match result {
                Ok(()) => loading.remove(),
                Err(e) => {
                    loading.set_inner_html(
                        "<p>MDHearts could not start. Your browser needs WebGL 2.</p>",
                    );
                    log::error!("failed to start: {e:?}");
                }
            }
        }
    });
}
