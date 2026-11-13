//! # middleware-web
//!
//! The eframe shell of the middleware web frontend. All state and every
//! rule for changing it live in `web-core`; this crate only
//!
//! - renders [`web_core::AppState`] ([`app`] and its tab modules),
//! - turns UI interactions, dropped files, WebSocket events ([`ws`]) and
//!   clock ticks into [`web_core::Msg`]s for [`web_core::update`], and
//! - performs the returned [`web_core::Effect`]s (open, send, close).
//!
//! The release target is `wasm32-unknown-unknown`, built by Trunk from
//! `index.html` into the canvas `the_canvas_id`. A native build opens a
//! desktop window with the same UI, for development.
mod app;
mod ws;

/// Native entry point: opens a desktop window.
#[cfg(not(target_arch = "wasm32"))]
fn main() -> eframe::Result {
    eframe::run_native(
        "Middleware Web",
        eframe::NativeOptions::default(),
        Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx)))),
    )
}

/// Browser entry point, run by the Trunk-generated loader: starts eframe on
/// the page's canvas.
#[cfg(target_arch = "wasm32")]
fn main() {
    use wasm_bindgen::JsCast;

    wasm_bindgen_futures::spawn_local(async {
        let document = web_sys::window().and_then(|w| w.document());
        let Some(document) = document else {
            return;
        };
        let canvas = document
            .get_element_by_id("the_canvas_id")
            .and_then(|e| e.dyn_into::<web_sys::HtmlCanvasElement>().ok());
        let Some(canvas) = canvas else {
            return;
        };
        let result = eframe::WebRunner::new()
            .start(
                canvas,
                eframe::WebOptions::default(),
                Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx)))),
            )
            .await;
        if let Some(loading) = document.get_element_by_id("loading") {
            match result {
                Ok(()) => loading.remove(),
                Err(e) => loading.set_inner_html(&format!("Failed to start: {:?}", e)),
            }
        }
    });
}
