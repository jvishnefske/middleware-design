//! Device tab: link address and lifecycle, the device's Hello and model
//! hash comparison, telemetry plots, event injection and the event log.
//!
//! Event buttons are drawn only for the events
//! [`AppState::offered_events`] returns for the machine's current state;
//! guarded events are marked, because the device evaluates guards and may
//! reject them. Every widget action becomes a [`Msg`].

use egui::{Color32, RichText, Ui};
use egui_plot::{Legend, Line, Plot, PlotPoints};
use middleware_link::protocol::AckStatus;
use web_core::events::EventStatus;
use web_core::state::{InjectRefusal, BOARD_URL, SIMULATOR_URL};
use web_core::telemetry::{ControlSample, PidSample};
use web_core::{AppState, Connection, HashMatch, MachineInfo, Msg};

/// Height of each telemetry plot.
const PLOT_HEIGHT: f32 = 220.0;
/// State changes listed per machine.
const STATE_HISTORY_SHOWN: usize = 12;

/// One-line connection and hash status for the top bar.
pub fn status_summary(ui: &mut Ui, state: &AppState) {
    match &state.connection {
        Connection::Disconnected => ui.weak("disconnected"),
        Connection::Connecting { url } => ui.label(format!("connecting to {}", url)),
        Connection::Connected { url, .. } => {
            ui.colored_label(Color32::LIGHT_GREEN, format!("connected to {}", url))
        }
        Connection::Failed { reason } => {
            ui.colored_label(Color32::LIGHT_RED, format!("link failed: {}", reason))
        }
    };
    if let HashMatch::Mismatch { .. } = state.hash_match() {
        ui.colored_label(Color32::LIGHT_RED, "model hash mismatch");
    }
}

/// Renders the tab and returns the messages its widgets produced.
pub fn show(ui: &mut Ui, state: &AppState) -> Vec<Msg> {
    let mut msgs = Vec::new();
    egui::ScrollArea::vertical()
        .id_salt("device_scroll")
        .show(ui, |ui| {
            connection_controls(ui, state, &mut msgs);
            ui.separator();
            hello_and_hash(ui, state);
            ui.separator();
            plots(ui, state);
            ui.separator();
            machines(ui, state, &mut msgs);
            ui.separator();
            event_log(ui, state);
        });
    msgs
}

/// Address field, presets and connect/disconnect buttons.
fn connection_controls(ui: &mut Ui, state: &AppState, msgs: &mut Vec<Msg>) {
    ui.horizontal(|ui| {
        ui.label("Address");
        let mut address = state.address.clone();
        let edit = ui.add(egui::TextEdit::singleline(&mut address).desired_width(260.0));
        if edit.changed() {
            msgs.push(Msg::AddressChanged(address));
        }
        if ui
            .button("Simulator")
            .on_hover_text(SIMULATOR_URL)
            .clicked()
        {
            msgs.push(Msg::AddressChanged(SIMULATOR_URL.to_string()));
        }
        if ui.button("Board").on_hover_text(BOARD_URL).clicked() {
            msgs.push(Msg::AddressChanged(BOARD_URL.to_string()));
        }
        ui.separator();
        if ui.button("Connect").clicked() {
            msgs.push(Msg::ConnectRequested(state.address.clone()));
        }
        if ui
            .add_enabled(
                state.connection.is_active(),
                egui::Button::new("Disconnect"),
            )
            .clicked()
        {
            msgs.push(Msg::DisconnectRequested);
        }
    });
    ui.horizontal(|ui| {
        status_summary(ui, state);
        ui.separator();
        let s = &state.stats;
        ui.label(format!(
            "frames {}  decode errors {}  unknown acks {}  unexpected {}",
            s.frames, s.decode_errors, s.unknown_acks, s.unexpected
        ));
        if let Some(e) = s.last_error {
            ui.colored_label(Color32::YELLOW, format!("last error: {:?}", e));
        }
        if let Some(uptime) = state.telemetry.last_heartbeat_ms {
            ui.label(format!("uptime {:.1} s", millis_to_seconds(uptime)));
        }
    });
}

/// The device's Hello and the hash banner.
fn hello_and_hash(ui: &mut Ui, state: &AppState) {
    match state.hello() {
        Some(h) => {
            ui.label(format!(
                "Device: firmware {}.{}.{}, {} state machine{}, model hash 0x{:016x}",
                h.fw_version.major,
                h.fw_version.minor,
                h.fw_version.patch,
                h.machine_count,
                if h.machine_count == 1 { "" } else { "s" },
                h.model_hash
            ));
        }
        None => {
            ui.weak("No Hello from a device yet.");
        }
    }
    match state.hash_match() {
        HashMatch::NoModel => {
            ui.weak("No valid model loaded: hash not compared.");
        }
        HashMatch::NoDevice => {
            ui.weak("Waiting for the device's Hello to compare model hashes.");
        }
        HashMatch::Match => {
            ui.colored_label(
                Color32::LIGHT_GREEN,
                "Device model matches the loaded model.",
            );
        }
        HashMatch::Mismatch { device, model } => {
            egui::Frame::new()
                .fill(Color32::from_rgb(110, 20, 20))
                .inner_margin(8.0)
                .corner_radius(4.0)
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "MODEL MISMATCH: device runs 0x{:016x}, loaded model is 0x{:016x}. \
                             State and event names may not match the device.",
                            device, model
                        ))
                        .color(Color32::WHITE)
                        .strong(),
                    );
                });
        }
    }
}

/// Milliseconds as seconds for display.
fn millis_to_seconds(ms: u64) -> f64 {
    // Precision loss past 2^32 ms (49 days) is irrelevant for display.
    u32::try_from(ms).map_or(f64::from(u32::MAX), f64::from) / 1000.0
}

/// Plot x value: seconds since the first sample of the series.
fn seconds_since(first: u64, ts: u64) -> f64 {
    millis_to_seconds(ts.saturating_sub(first))
}

/// One series of control samples.
fn control_line(
    samples: &[ControlSample],
    name: &str,
    pick: fn(&ControlSample) -> f32,
) -> Line<'static> {
    let first = samples.first().map_or(0, |s| s.timestamp_ms);
    let points: PlotPoints<'static> = samples
        .iter()
        .map(|s| [seconds_since(first, s.timestamp_ms), f64::from(pick(s))])
        .collect();
    Line::new(name.to_string(), points)
}

/// One series of PID samples.
fn pid_line(samples: &[PidSample], name: &str, pick: fn(&PidSample) -> f32) -> Line<'static> {
    let first = samples.first().map_or(0, |s| s.timestamp_ms);
    let points: PlotPoints<'static> = samples
        .iter()
        .map(|s| [seconds_since(first, s.timestamp_ms), f64::from(pick(s))])
        .collect();
    Line::new(name.to_string(), points)
}

/// Control and PID plots.
fn plots(ui: &mut Ui, state: &AppState) {
    let control: Vec<ControlSample> = state.telemetry.control.iter().copied().collect();
    let pid: Vec<PidSample> = state.telemetry.pid.iter().copied().collect();
    ui.heading("Control loop");
    Plot::new("control_plot")
        .height(PLOT_HEIGHT)
        .legend(Legend::default())
        .x_axis_label("s")
        .show(ui, |p| {
            p.line(control_line(&control, "setpoint", |s| s.setpoint));
            p.line(control_line(&control, "measurement", |s| s.measurement));
            p.line(control_line(&control, "output", |s| s.output));
        });
    let saturated = pid.last().is_some_and(|p| p.saturated);
    ui.horizontal(|ui| {
        ui.heading("PID terms");
        if saturated {
            ui.colored_label(Color32::YELLOW, "saturated");
        }
    });
    Plot::new("pid_plot")
        .height(PLOT_HEIGHT)
        .legend(Legend::default())
        .x_axis_label("s")
        .show(ui, |p| {
            p.line(pid_line(&pid, "P", |s| s.p_term));
            p.line(pid_line(&pid, "I", |s| s.i_term));
            p.line(pid_line(&pid, "D", |s| s.d_term));
        });
}

/// Current state, recent state changes and event buttons per machine.
fn machines(ui: &mut Ui, state: &AppState, msgs: &mut Vec<Msg>) {
    ui.heading("State machines");
    let Some(loaded) = state.model.loaded() else {
        ui.weak("Load a valid model to name states and inject events.");
        return;
    };
    let connected = matches!(state.connection, Connection::Connected { .. });
    for machine in loaded.machines() {
        machine_panel(ui, state, machine, connected, msgs);
    }
    if let Some(refusal) = state.last_refusal {
        ui.colored_label(Color32::YELLOW, refusal_text(refusal, state));
    }
}

/// Explains a refused injection.
fn refusal_text(refusal: InjectRefusal, state: &AppState) -> String {
    match refusal {
        InjectRefusal::NotConnected => "Not sent: no open link.".to_string(),
        InjectRefusal::NoModel => "Not sent: no valid model loaded.".to_string(),
        InjectRefusal::UnknownMachine => "Not sent: unknown state machine.".to_string(),
        InjectRefusal::UnknownEvent => "Not sent: unknown event.".to_string(),
        InjectRefusal::NotEnabled { machine, state: s } => {
            let name = state
                .model
                .loaded()
                .and_then(|m| m.machine(machine))
                .and_then(|m| m.state_name(s))
                .map_or_else(|| format!("#{}", s.0), str::to_string);
            format!("Not sent: event has no transition from {}.", name)
        }
        InjectRefusal::Encode(e) => format!("Not sent: encoding failed ({:?}).", e),
    }
}

/// One machine's panel.
fn machine_panel(
    ui: &mut Ui,
    state: &AppState,
    machine: &MachineInfo,
    connected: bool,
    msgs: &mut Vec<Msg>,
) {
    let current = state.current_state(machine);
    let reported = state.telemetry.current.get(&machine.id);
    let current_name = machine
        .state_name(current)
        .map_or_else(|| format!("#{}", current.0), str::to_string);
    ui.horizontal(|ui| {
        ui.strong(&machine.name);
        match reported {
            Some(r) => ui.label(format!(
                "in {} for {:.1} s",
                current_name,
                millis_to_seconds(r.state_duration_ms)
            )),
            None => ui.weak(format!(
                "no telemetry (assuming initial state {})",
                current_name
            )),
        };
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Inject:");
        let offered = state.offered_events(machine);
        if offered.is_empty() {
            ui.weak("no events leave this state");
        }
        for e in offered {
            let name = machine
                .event_name(e.event)
                .map_or_else(|| format!("#{}", e.event.0), str::to_string);
            let text = if e.guarded {
                format!("{} (guarded)", name)
            } else {
                name
            };
            let button = ui.add_enabled(connected, egui::Button::new(text));
            let button = if e.guarded {
                button.on_hover_text(
                    "Every transition for this event has a guard; the device may reject it.",
                )
            } else {
                button
            };
            if button.clicked() {
                msgs.push(Msg::InjectRequested {
                    machine: machine.id,
                    event: e.event,
                });
            }
        }
    });
    let history: Vec<String> = state
        .telemetry
        .state_changes
        .iter()
        .rev()
        .filter(|s| s.machine == machine.id)
        .take(STATE_HISTORY_SHOWN)
        .map(|s| {
            machine
                .state_name(s.state)
                .map_or_else(|| format!("#{}", s.state.0), str::to_string)
        })
        .collect();
    if !history.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.weak("recent (newest first):");
            ui.label(history.join(" ← "));
        });
    }
    ui.add_space(6.0);
}

/// Display text and colour of an event status.
fn status_text(status: EventStatus) -> (&'static str, Color32) {
    match status {
        EventStatus::Pending => ("pending", Color32::LIGHT_BLUE),
        EventStatus::Acked(AckStatus::Accepted) => ("accepted", Color32::LIGHT_GREEN),
        EventStatus::Acked(AckStatus::RejectedByFsm) => ("rejected by FSM", Color32::YELLOW),
        EventStatus::Acked(AckStatus::OutOfRange) => ("out of range", Color32::LIGHT_RED),
        EventStatus::Acked(AckStatus::Disabled) => ("injection disabled", Color32::LIGHT_RED),
        EventStatus::TimedOut => ("timed out", Color32::LIGHT_RED),
        EventStatus::Abandoned => ("abandoned", Color32::GRAY),
    }
}

/// Injected events, newest first.
fn event_log(ui: &mut Ui, state: &AppState) {
    ui.heading(format!(
        "Injected events ({} pending)",
        state.events.pending()
    ));
    if state.events.is_empty() {
        ui.weak("None yet.");
        return;
    }
    let loaded = state.model.loaded();
    egui::Grid::new("event_log")
        .striped(true)
        .num_columns(5)
        .show(ui, |ui| {
            ui.strong("seq");
            ui.strong("machine");
            ui.strong("event");
            ui.strong("status");
            ui.strong("age");
            ui.end_row();
            for r in state.events.iter().rev() {
                let machine = loaded.and_then(|m| m.machine(r.machine));
                ui.monospace(r.seq.to_string());
                ui.label(machine.map_or_else(|| format!("#{}", r.machine.0), |m| m.name.clone()));
                ui.label(
                    machine
                        .and_then(|m| m.event_name(r.event))
                        .map_or_else(|| format!("#{}", r.event.0), str::to_string),
                );
                let (text, color) = status_text(r.status);
                ui.colored_label(color, text);
                ui.label(format!(
                    "{:.1} s",
                    millis_to_seconds(state.now_ms.saturating_sub(r.sent_ms))
                ));
                ui.end_row();
            }
        });
}
