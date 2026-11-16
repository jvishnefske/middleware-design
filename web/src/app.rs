//! The eframe application: the imperative shell around `web-core`.
//!
//! [`App`] holds the [`AppState`], the open [`Link`] (if any) and which tab
//! is shown. Each frame it
//!
//! 1. drains WebSocket events from the link and dropped files from egui,
//! 2. sends a [`Msg::Tick`] with egui's clock,
//! 3. renders the selected tab, which returns the messages its widgets
//!    produced, and
//! 4. passes every message to [`update`] and performs the effects.
//!
//! A [`Msg::Tick`] also runs the debounced model check, so while an edit is
//! pending the app asks egui to repaint when the check falls due.
//!
//! Effects that fail locally (the socket cannot be created) are reported
//! back to the reducer as [`Msg::Disconnected`]. The tabs only read the
//! state; they never change it.

mod device_tab;
mod fsm_tab;
mod model_tab;

use std::collections::VecDeque;
use std::time::Duration;

use web_core::{update, AppState, Effect, Msg};

use crate::ws::Link;

/// The example model bundled into the page.
pub const EXAMPLE_NAME: &str = "attitude_controller.yaml";
/// Text of [`EXAMPLE_NAME`].
pub const EXAMPLE_YAML: &str = include_str!("../../examples/attitude_controller.yaml");

/// Repaint interval while a link is open, so ticks expire pending events
/// and plots stay live even without incoming frames.
const LIVE_REPAINT: Duration = Duration::from_millis(200);

/// Messages processed per frame, including follow-ups from effects.
const MAX_MSGS_PER_FRAME: usize = 4096;

/// Which tab is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    /// Model editor, diagnostics, traces and generated code.
    Model,
    /// State machine diagrams.
    Fsm,
    /// Device link, telemetry and event injection.
    Device,
}

/// The shell.
pub struct App {
    state: AppState,
    link: Option<Link>,
    tab: Tab,
    ctx: egui::Context,
}

impl App {
    /// Creates the app with the example model loaded.
    pub fn new(ctx: &egui::Context) -> Self {
        let (state, _) = update(
            AppState::default(),
            Msg::ModelLoaded {
                name: EXAMPLE_NAME.to_string(),
                text: EXAMPLE_YAML.to_string(),
            },
        );
        Self {
            state,
            link: None,
            tab: Tab::Model,
            ctx: ctx.clone(),
        }
    }

    /// Runs `msgs` (and any follow-up messages) through the reducer and
    /// performs the effects.
    fn dispatch(&mut self, msgs: Vec<Msg>) {
        let mut queue: VecDeque<Msg> = msgs.into();
        let mut budget = MAX_MSGS_PER_FRAME;
        while let Some(msg) = queue.pop_front() {
            if budget == 0 {
                break;
            }
            budget = budget.saturating_sub(1);
            let state = std::mem::take(&mut self.state);
            let (state, effects) = update(state, msg);
            self.state = state;
            for effect in effects {
                if let Some(follow_up) = self.perform(effect) {
                    queue.push_back(follow_up);
                }
            }
        }
    }

    /// Performs one effect; returns a message if it failed locally.
    fn perform(&mut self, effect: Effect) -> Option<Msg> {
        match effect {
            Effect::Connect(url) => {
                if let Some(old) = self.link.take() {
                    old.close();
                }
                let ctx = self.ctx.clone();
                match Link::open(&url, move || ctx.request_repaint()) {
                    Ok(link) => {
                        self.link = Some(link);
                        None
                    }
                    Err(reason) => Some(Msg::Disconnected { reason }),
                }
            }
            Effect::Send(bytes) => match self.link.as_mut() {
                Some(link) => {
                    link.send(bytes);
                    None
                }
                None => Some(Msg::Disconnected {
                    reason: "send without an open socket".to_string(),
                }),
            },
            Effect::Disconnect => {
                if let Some(link) = self.link.take() {
                    link.close();
                }
                None
            }
        }
    }

    /// Messages for files dropped on the window this frame.
    fn dropped_files(ctx: &egui::Context) -> Vec<Msg> {
        ctx.input(|i| i.raw.dropped_files.clone())
            .into_iter()
            .filter_map(|file| {
                let text = match (&file.bytes, &file.path) {
                    (Some(bytes), _) => String::from_utf8(bytes.to_vec()).ok(),
                    (None, Some(path)) => read_path(path),
                    (None, None) => None,
                };
                let name = if file.name.is_empty() {
                    file.path
                        .as_ref()
                        .and_then(|p| p.file_name())
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    file.name.clone()
                };
                text.map(|text| Msg::ModelLoaded { name, text })
            })
            .collect()
    }
}

/// Reads a dropped file by path (native only; the browser supplies bytes).
#[cfg(not(target_arch = "wasm32"))]
fn read_path(path: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// The browser never supplies a readable path.
#[cfg(target_arch = "wasm32")]
fn read_path(_path: &std::path::Path) -> Option<String> {
    None
}

/// egui's clock in whole milliseconds.
fn now_ms(ctx: &egui::Context) -> u64 {
    let seconds = ctx.input(|i| i.time);
    let elapsed = Duration::try_from_secs_f64(seconds).unwrap_or_default();
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let mut msgs: Vec<Msg> = self.link.as_ref().map(Link::poll).unwrap_or_default();
        msgs.extend(Self::dropped_files(ctx));
        msgs.push(Msg::Tick {
            now_ms: now_ms(ctx),
        });
        self.dispatch(msgs);

        let mut ui_msgs: Vec<Msg> = Vec::new();
        egui::TopBottomPanel::top("tabs").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.heading("Middleware");
                ui.separator();
                ui.selectable_value(&mut self.tab, Tab::Model, "Model");
                ui.selectable_value(&mut self.tab, Tab::Fsm, "State machines");
                ui.selectable_value(&mut self.tab, Tab::Device, "Device");
                ui.separator();
                device_tab::status_summary(ui, &self.state);
            });
        });
        egui::CentralPanel::default().show(ctx, |ui| {
            ui_msgs = match self.tab {
                Tab::Model => model_tab::show(ui, &self.state),
                Tab::Fsm => fsm_tab::show(ui, &self.state),
                Tab::Device => device_tab::show(ui, &self.state),
            };
        });
        self.dispatch(ui_msgs);

        if self.state.connection.is_active() {
            ctx.request_repaint_after(LIVE_REPAINT);
        }
        if let Some(due) = self.state.model.check_due_in(self.state.now_ms) {
            ctx.request_repaint_after(Duration::from_millis(due));
        }
    }
}
