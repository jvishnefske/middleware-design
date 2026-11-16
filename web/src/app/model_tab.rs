//! Model tab: load and edit the YAML, show diagnostics, requirements,
//! traces and the generated Rust source.
//!
//! The editor shows `AppState::model.text`; an edit becomes
//! [`Msg::ModelTextChanged`], a click on "Load example" becomes
//! [`Msg::ModelLoaded`] with the bundled example. Dropped files are handled
//! by the app for every tab. While an edit waits for its debounced check
//! ([`ModelStatus::Pending`]) the tab shows "checking…"; the app schedules
//! the [`Msg::Tick`] that runs the check.

use egui::{Color32, RichText, ScrollArea, TextEdit, Ui};
use middleware_model::Stage;
use web_core::state::ModelStatus;
use web_core::traces::{dangling_traces, requirement_rows, trace_rows};
use web_core::{AppState, Msg};

use super::{EXAMPLE_NAME, EXAMPLE_YAML};

/// Shown while an edit waits for its debounced check.
const CHECKING: &str = "checking…";

/// Display name of a check stage.
fn stage_label(stage: Stage) -> &'static str {
    match stage {
        Stage::Schema => "schema",
        Stage::Parse => "parse",
        Stage::Semantic => "semantic",
        Stage::Generate => "generate",
    }
}

/// Renders the tab and returns the messages its widgets produced.
pub fn show(ui: &mut Ui, state: &AppState) -> Vec<Msg> {
    let mut msgs = Vec::new();
    ui.horizontal(|ui| {
        if ui.button("Load example").clicked() {
            msgs.push(Msg::ModelLoaded {
                name: EXAMPLE_NAME.to_string(),
                text: EXAMPLE_YAML.to_string(),
            });
        }
        ui.label("or drop a .yaml model file on the window, or edit below.");
        ui.separator();
        let name = if state.model.name.is_empty() {
            "(unnamed)"
        } else {
            state.model.name.as_str()
        };
        ui.monospace(name);
        match &state.model.status {
            ModelStatus::Empty => ui.label("no model"),
            ModelStatus::Pending { .. } => ui.label(CHECKING),
            ModelStatus::Invalid(d) => ui.colored_label(
                Color32::LIGHT_RED,
                format!(
                    "{} diagnostic{}",
                    d.len(),
                    if d.len() == 1 { "" } else { "s" }
                ),
            ),
            ModelStatus::Loaded(m) => ui.colored_label(
                Color32::LIGHT_GREEN,
                format!("valid, hash 0x{:016x}", m.checked().hash()),
            ),
        };
    });
    ui.separator();

    egui::SidePanel::left("model_editor")
        .resizable(true)
        .default_width(ui.available_width() * 0.45)
        .show_inside(ui, |ui| {
            ScrollArea::both().id_salt("editor_scroll").show(ui, |ui| {
                let mut text = state.model.text.clone();
                let response = ui.add(
                    TextEdit::multiline(&mut text)
                        .code_editor()
                        .desired_width(f32::INFINITY)
                        .desired_rows(40),
                );
                if response.changed() {
                    msgs.push(Msg::ModelTextChanged(text));
                }
            });
        });

    egui::CentralPanel::default().show_inside(ui, |ui| {
        ScrollArea::vertical()
            .id_salt("model_details")
            .show(ui, |ui| {
                details(ui, state);
            });
    });
    msgs
}

/// Diagnostics or the loaded model's tables and source.
fn details(ui: &mut Ui, state: &AppState) {
    match &state.model.status {
        ModelStatus::Empty => {
            ui.label("Load or paste a model to check it.");
        }
        ModelStatus::Pending { .. } => {
            ui.label(CHECKING);
        }
        ModelStatus::Invalid(diagnostics) => {
            ui.heading("Diagnostics");
            egui::Grid::new("diagnostics")
                .striped(true)
                .num_columns(3)
                .show(ui, |ui| {
                    ui.strong("stage");
                    ui.strong("pointer");
                    ui.strong("message");
                    ui.end_row();
                    for d in diagnostics {
                        ui.label(stage_label(d.stage));
                        ui.monospace(match d.pointer.as_deref() {
                            Some("") => "/",
                            Some(p) => p,
                            None => "-",
                        });
                        ui.label(RichText::new(&d.message).color(Color32::LIGHT_RED));
                        ui.end_row();
                    }
                });
        }
        ModelStatus::Loaded(loaded) => {
            let model = loaded.checked().model();
            ui.heading("Requirements");
            egui::Grid::new("requirements")
                .striped(true)
                .num_columns(4)
                .show(ui, |ui| {
                    ui.strong("id");
                    ui.strong("level");
                    ui.strong("description");
                    ui.strong("traced by");
                    ui.end_row();
                    for r in requirement_rows(model) {
                        ui.monospace(&r.id);
                        ui.label(&r.level);
                        ui.label(&r.description);
                        if r.traced_by.is_empty() {
                            ui.colored_label(Color32::YELLOW, "nothing");
                        } else {
                            let names: Vec<String> = r
                                .traced_by
                                .iter()
                                .map(|(k, n)| format!("{} {}", k.label(), n))
                                .collect();
                            ui.label(names.join(", "));
                        }
                        ui.end_row();
                    }
                });
            ui.add_space(12.0);
            ui.heading("Traces");
            egui::Grid::new("traces")
                .striped(true)
                .num_columns(3)
                .show(ui, |ui| {
                    ui.strong("kind");
                    ui.strong("element");
                    ui.strong("traces");
                    ui.end_row();
                    for row in trace_rows(model) {
                        ui.label(row.kind.label());
                        ui.monospace(&row.name);
                        ui.monospace(row.traces.join(", "));
                        ui.end_row();
                    }
                });
            for (kind, name, id) in dangling_traces(model) {
                ui.colored_label(
                    Color32::YELLOW,
                    format!(
                        "{} {} traces undeclared requirement {}",
                        kind.label(),
                        name,
                        id
                    ),
                );
            }
            ui.add_space(12.0);
            egui::CollapsingHeader::new("Generated Rust")
                .default_open(true)
                .show(ui, |ui| match loaded.source() {
                    Ok(source) => {
                        let mut view = source;
                        ScrollArea::both()
                            .id_salt("generated_source")
                            .max_height(600.0)
                            .show(ui, |ui| {
                                ui.add(
                                    TextEdit::multiline(&mut view)
                                        .code_editor()
                                        .desired_width(f32::INFINITY),
                                );
                            });
                    }
                    Err(e) => {
                        ui.colored_label(Color32::LIGHT_RED, e);
                    }
                });
        }
    }
}
