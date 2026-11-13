//! # Firmware link isolation checks (REQ-LNK-032, REQ-LNK-033)
//!
//! The RP2040 firmware in `firmware/` is a separate cargo workspace that
//! builds only for `thumbv6m-none-eabi`, so its tasks cannot run on the host.
//! These tests give host-side evidence for how the link is separated from the
//! control task by reading the firmware sources and manifest. They are
//! line-based scans with these limits:
//!
//! - an item's body runs from the line that starts with its signature to the
//!   first following line that is exactly `}` (rustfmt layout, which
//!   `cargo fmt --check` in `firmware/` enforces);
//! - an attribute counts as applied to an item when it sits on one of the
//!   lines directly above the signature, among other attribute or doc-comment
//!   lines;
//! - comments are not parsed, so a forbidden call written in a `//` comment
//!   inside a scanned body also fails the test. That errs on the strict side.
//!
//! `cargo xtask firmware` and `cargo xtask firmware --features
//! event-injection` build both configurations; these scans show what each
//! configuration compiles in.

// Test code: a panic is a test failure, which is the intended reporting
// mechanism, and slices are taken at positions found just above.
#![cfg_attr(
    test,
    allow(clippy::expect_used, clippy::panic, clippy::indexing_slicing)
)]

use std::fs;
use std::path::PathBuf;

/// The cfg attribute that gates event injection.
const FEATURE_ON: &str = "#[cfg(feature = \"event-injection\")]";
/// The cfg attribute for builds without event injection.
const FEATURE_OFF: &str = "#[cfg(not(feature = \"event-injection\"))]";

/// Path of a file below `firmware/`.
fn firmware_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../firmware")
        .join(rel)
}

/// Contents of a file below `firmware/`.
fn read(rel: &str) -> String {
    let path = firmware_path(rel);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every `firmware/src/*.rs` file as (name, contents), sorted by name.
fn sources() -> Vec<(String, String)> {
    let dir = firmware_path("src");
    let mut files: Vec<(String, String)> = fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.expect("directory entry").path())
        .filter(|p| p.extension().is_some_and(|e| e == "rs"))
        .map(|p| {
            let name = p
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned();
            let text = fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            (name, text)
        })
        .collect();
    files.sort();
    files
}

/// An item located in a source file: its attribute lines and body lines.
struct Item<'a> {
    attrs: Vec<&'a str>,
    body: Vec<&'a str>,
}

/// Every item in `src` whose signature line starts with `signature` (after
/// leading whitespace), in file order.
fn items<'a>(src: &'a str, signature: &str) -> Vec<Item<'a>> {
    let lines: Vec<&str> = src.lines().collect();
    let mut found = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if !line.trim_start().starts_with(signature) {
            continue;
        }
        let attrs = lines[..i]
            .iter()
            .rev()
            .map(|l| l.trim())
            .take_while(|l| l.starts_with("#[") || l.starts_with("///"))
            .filter(|l| l.starts_with("#["))
            .collect();
        let body = lines[i..]
            .iter()
            .copied()
            .take_while(|l| *l != "}")
            .collect();
        found.push(Item { attrs, body });
    }
    found
}

/// The single item in `src` whose signature starts with `signature`.
fn item<'a>(src: &'a str, signature: &str) -> Item<'a> {
    let mut found = items(src, signature);
    assert_eq!(found.len(), 1, "expected exactly one `{signature}`");
    found.remove(0)
}

fn body_contains(item: &Item<'_>, needle: &str) -> bool {
    item.body.iter().any(|l| l.contains(needle))
}

/// The firmware manifest declares `event-injection` and leaves it out of the
/// default feature set.
///
/// Verifies: REQ-LNK-032
#[test]
fn event_injection_feature_is_off_by_default() {
    let manifest = read("Cargo.toml");
    let features: Vec<&str> = manifest
        .lines()
        .skip_while(|l| l.trim() != "[features]")
        .skip(1)
        .take_while(|l| !l.trim_start().starts_with('['))
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert!(
        features.contains(&"default = []"),
        "default features must be empty, got {features:?}"
    );
    assert!(
        features.contains(&"event-injection = []"),
        "event-injection feature must exist, got {features:?}"
    );
}

/// The only path that puts an event on the control task's queue is compiled
/// only with `event-injection`; without it the link answers `Disabled`.
///
/// Verifies: REQ-LNK-032
#[test]
fn event_queue_is_fed_only_with_event_injection() {
    let ipc = read("src/ipc.rs");
    let link = read("src/link.rs");

    // The single sender onto EVENTS is `submit_event`, and it is gated.
    for (name, text) in sources() {
        let senders = text.matches("EVENTS.try_send").count() + text.matches("EVENTS.send").count();
        let expected = usize::from(name == "ipc.rs");
        assert_eq!(senders, expected, "{name}: unexpected sends onto EVENTS");
    }
    let submit = item(&ipc, "pub fn submit_event");
    assert!(body_contains(&submit, "EVENTS.try_send"));
    assert!(
        submit.attrs.contains(&FEATURE_ON),
        "submit_event must be gated by {FEATURE_ON}"
    );

    // Every caller of submit_event is gated the same way.
    for (name, text) in sources() {
        for caller in items(&text, "pub fn route_inject")
            .into_iter()
            .chain(items(&text, "fn "))
            .filter(|it| {
                body_contains(it, "submit_event(") && !body_contains(it, "fn submit_event")
            })
        {
            assert!(
                caller.attrs.contains(&FEATURE_ON),
                "{name}: caller of submit_event is not gated: {:?}",
                caller.body.first()
            );
        }
    }

    // There is exactly one route_inject per configuration, and the default
    // one answers Disabled without touching the queue.
    let routes = items(&link, "pub fn route_inject");
    assert_eq!(routes.len(), 2, "one route_inject per configuration");
    let off = routes
        .iter()
        .find(|r| r.attrs.contains(&FEATURE_OFF))
        .expect("route_inject for builds without event-injection");
    assert!(body_contains(off, "AckStatus::Disabled"));
    assert!(!body_contains(off, "submit_event") && !body_contains(off, "EVENTS"));
    assert!(routes.iter().any(|r| r.attrs.contains(&FEATURE_ON)));
}

/// The link and control exchange data only through statically allocated
/// channels whose capacity is a compile-time constant.
///
/// Verifies: REQ-LNK-033
#[test]
fn channels_are_static_and_bounded() {
    let ipc = read("src/ipc.rs");
    let statics: Vec<&str> = ipc
        .lines()
        .filter(|l| l.starts_with("pub static "))
        .collect();
    assert_eq!(statics.len(), 3, "TELEMETRY, ACKS and EVENTS: {statics:?}");
    for (name, capacity) in [
        ("TELEMETRY", "TELEMETRY_CAPACITY"),
        ("ACKS", "ACK_CAPACITY"),
        ("EVENTS", "EVENT_CAPACITY"),
    ] {
        let decl = statics
            .iter()
            .find(|l| l.starts_with(&format!("pub static {name}:")))
            .unwrap_or_else(|| panic!("no static {name}"));
        assert!(
            decl.contains("Channel<CriticalSectionRawMutex,") && decl.contains(capacity),
            "{name} must be a CriticalSectionRawMutex Channel bounded by {capacity}: {decl}"
        );
        assert!(
            ipc.lines()
                .any(|l| l.starts_with(&format!("pub const {capacity}: usize = "))),
            "{capacity} must be a usize const"
        );
    }
    // No other cross-task sharing primitive in the firmware.
    for (name, text) in sources() {
        for forbidden in [
            "Mutex<",
            "RefCell",
            "Signal<",
            "PubSubChannel",
            "static mut",
        ] {
            let hits = text
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .filter(|l| l.contains(forbidden) && !l.contains("CriticalSectionRawMutex"))
                .count();
            assert_eq!(hits, 0, "{name}: unexpected `{forbidden}`");
        }
    }
}

/// The control task never waits on the link: its only await is the tick
/// timer, and it reaches the channels only through non-blocking calls.
///
/// Verifies: REQ-LNK-033
#[test]
fn control_task_never_waits_on_the_link() {
    let control = read("src/control.rs");
    let task = item(&control, "pub async fn control_task");
    let awaits: Vec<&str> = task
        .body
        .iter()
        .copied()
        .filter(|l| l.contains(".await"))
        .collect();
    assert_eq!(
        awaits,
        ["        ticker.next().await;"],
        "only the tick may await"
    );
    for forbidden in [".receive()", ".send(", ".lock("] {
        assert!(
            !body_contains(&task, forbidden),
            "control_task must not call `{forbidden}`"
        );
    }
    assert!(body_contains(&task, "EVENTS.try_receive()"));

    let ipc = read("src/ipc.rs");
    let publish = item(&ipc, "fn publish_drop_oldest");
    assert!(body_contains(&publish, ".try_send("));
    assert!(!body_contains(&publish, ".await") && !body_contains(&publish, ".send("));
}

/// The control task runs alone on core 1; the USB, network, DHCP and
/// WebSocket tasks run on the core 0 executor.
///
/// Verifies: REQ-LNK-033
#[test]
fn control_runs_alone_on_core1() {
    let main = read("src/main.rs");
    let entry = item(&main, "async fn main");
    let core1_start = entry
        .body
        .iter()
        .position(|l| l.contains("spawn_core1("))
        .expect("control is started with spawn_core1");
    let core1_len = entry.body[core1_start..]
        .iter()
        .position(|l| l.trim() == "});")
        .expect("end of the core 1 closure");
    let core1 = &entry.body[core1_start..=core1_start + core1_len];
    let core1_spawns: Vec<&&str> = core1.iter().filter(|l| l.contains(".spawn(")).collect();
    assert_eq!(
        core1_spawns.len(),
        1,
        "core 1 spawns one task: {core1_spawns:?}"
    );
    assert!(core1_spawns[0].contains("control::control_task()"));

    let core0_spawns: Vec<&str> = entry.body[core1_start + core1_len + 1..]
        .iter()
        .copied()
        .filter(|l| l.contains("spawner.spawn("))
        .collect();
    for task in ["usb_task", "ncm_task", "net_task", "dhcp_task", "ws_task"] {
        assert!(
            core0_spawns.iter().any(|l| l.contains(task)),
            "{task} must be spawned on core 0"
        );
    }
    assert!(
        !core0_spawns.iter().any(|l| l.contains("control_task")),
        "control_task must not run on core 0"
    );
}
