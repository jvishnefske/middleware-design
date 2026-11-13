//! Deterministic layered layout of a state machine diagram.
//!
//! [`layout`] places states in columns by breadth-first distance from the
//! initial state. The search visits transition rows in declaration order,
//! so within a column states appear in the order they were first reached;
//! states the initial state cannot reach go in one extra column after the
//! last, in diagram order ([`MachineInfo::states`]). Positions are integer
//! pixels on a fixed grid ([`COLUMN_STEP`], [`ROW_STEP`]). Nothing depends
//! on hashing, randomness or the clock, so equal input always gives an
//! equal [`Layout`].
//!
//! Each transition row becomes one [`LayoutEdge`] labelled
//! `Event [guard] / action`. Rows between the same pair of states (in
//! either direction) get increasing [`LayoutEdge::lane`] numbers so the
//! painter can bend them apart.
//!
//! # Traceability
//! - REQ-LNK-042: the layout is deterministic for a given model

use crate::catalog::{EventId, MachineInfo, StateId};

/// Node width in pixels.
pub const NODE_WIDTH: i32 = 140;
/// Node height in pixels.
pub const NODE_HEIGHT: i32 = 44;
/// Horizontal distance between column origins.
pub const COLUMN_STEP: i32 = 220;
/// Vertical distance between row origins.
pub const ROW_STEP: i32 = 110;

/// A placed state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutNode {
    /// The state.
    pub state: StateId,
    /// State name.
    pub name: String,
    /// Column (breadth-first depth; unreachable states use the last column).
    pub column: u16,
    /// Row within the column.
    pub row: u16,
    /// Left edge in pixels.
    pub x: i32,
    /// Top edge in pixels.
    pub y: i32,
    /// Whether this is the initial state.
    pub initial: bool,
    /// Whether the initial state can reach this state.
    pub reachable: bool,
}

/// Direction of an edge relative to the columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    /// From a state to itself.
    SelfLoop,
    /// Into a later column.
    Forward,
    /// Into the same or an earlier column.
    Backward,
}

/// A transition row between two placed nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayoutEdge {
    /// Index of the source node in [`Layout::nodes`].
    pub from: usize,
    /// Index of the target node in [`Layout::nodes`].
    pub to: usize,
    /// Triggering event.
    pub event: EventId,
    /// `Event`, then ` [guard]` and ` / action` when present.
    pub label: String,
    /// Whether the row has a guard.
    pub guarded: bool,
    /// Direction.
    pub kind: EdgeKind,
    /// Number of earlier edges between the same two nodes.
    pub lane: u16,
}

/// A placed diagram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// Nodes in placement order: column by column, row by row.
    pub nodes: Vec<LayoutNode>,
    /// Edges in transition declaration order.
    pub edges: Vec<LayoutEdge>,
    /// Width of the bounding box in pixels.
    pub width: i32,
    /// Height of the bounding box in pixels.
    pub height: i32,
}

impl Layout {
    /// Index of the node for `state`.
    pub fn node_of(&self, state: StateId) -> Option<usize> {
        self.nodes.iter().position(|n| n.state == state)
    }
}

/// Breadth-first column of every diagram state, `None` if unreachable.
fn columns(machine: &MachineInfo) -> Vec<(StateId, Option<u16>)> {
    let mut depth: Vec<(StateId, Option<u16>)> =
        machine.states.iter().map(|&s| (s, None)).collect();
    let get = |depth: &[(StateId, Option<u16>)], s: StateId| {
        depth.iter().find(|(id, _)| *id == s).and_then(|(_, d)| *d)
    };
    // Only states listed in `machine.states` are followed, and each is
    // given a depth before it is queued, so every listed state enters the
    // queue at most once. The initial state is queued first and never again.
    // The loop therefore ends after at most `states.len() + 1` iterations,
    // even for a hand-built `MachineInfo` whose edges name unlisted states.
    let mut queue: Vec<StateId> = vec![machine.initial];
    if let Some(slot) = depth.iter_mut().find(|(id, _)| *id == machine.initial) {
        slot.1 = Some(0);
    }
    let mut head = 0;
    while let Some(&current) = queue.get(head) {
        head = head.saturating_add(1);
        let d = get(&depth, current).unwrap_or(0);
        for edge in machine.edges.iter().filter(|e| e.from == current) {
            if edge.to == machine.initial {
                continue;
            }
            if let Some(slot) = depth.iter_mut().find(|(id, _)| *id == edge.to) {
                if slot.1.is_none() {
                    slot.1 = Some(d.saturating_add(1));
                    queue.push(edge.to);
                }
            }
        }
    }
    // Reorder: reachable states in discovery order, then the rest.
    let discovered = queue
        .iter()
        .filter_map(|s| depth.iter().find(|(id, _)| id == s).copied());
    let rest = depth.iter().filter(|(_, d)| d.is_none()).copied();
    discovered.chain(rest).collect()
}

/// Builds the edge label `Event [guard] / action`.
fn label(machine: &MachineInfo, edge: &crate::catalog::Edge) -> String {
    let mut text = machine
        .event_name(edge.event)
        .map_or_else(|| format!("#{}", edge.event.0), str::to_string);
    if let Some(g) = &edge.guard {
        text.push_str(&format!(" [{}]", g));
    }
    if let Some(a) = &edge.action {
        text.push_str(&format!(" / {}", a));
    }
    text
}

/// Lays out `machine`; see the module documentation for the rules.
///
/// # Traceability
/// - REQ-LNK-042: deterministic layout
pub fn layout(machine: &MachineInfo) -> Layout {
    let placed = columns(machine);
    let last_reachable = placed.iter().filter_map(|(_, d)| *d).max().unwrap_or(0);
    let unreachable_column = last_reachable.saturating_add(1);

    let mut rows_used: Vec<(u16, u16)> = Vec::new();
    let nodes: Vec<LayoutNode> = placed
        .iter()
        .map(|&(state, depth)| {
            let column = depth.unwrap_or(unreachable_column);
            let row = match rows_used.iter_mut().find(|(c, _)| *c == column) {
                Some(entry) => {
                    entry.1 = entry.1.saturating_add(1);
                    entry.1
                }
                None => {
                    rows_used.push((column, 0));
                    0
                }
            };
            LayoutNode {
                state,
                name: machine
                    .state_name(state)
                    .map_or_else(|| format!("#{}", state.0), str::to_string),
                column,
                row,
                x: COLUMN_STEP.saturating_mul(i32::from(column)),
                y: ROW_STEP.saturating_mul(i32::from(row)),
                initial: state == machine.initial,
                reachable: depth.is_some(),
            }
        })
        .collect();

    let mut pairs: Vec<(usize, usize)> = Vec::new();
    let edges: Vec<LayoutEdge> = machine
        .edges
        .iter()
        .filter_map(|edge| {
            let from = nodes.iter().position(|n| n.state == edge.from)?;
            let to = nodes.iter().position(|n| n.state == edge.to)?;
            let key = (from.min(to), from.max(to));
            let lane = pairs.iter().filter(|p| **p == key).count();
            pairs.push(key);
            let column = |i: usize| nodes.get(i).map_or(0, |n| n.column);
            let kind = if from == to {
                EdgeKind::SelfLoop
            } else if column(to) > column(from) {
                EdgeKind::Forward
            } else {
                EdgeKind::Backward
            };
            Some(LayoutEdge {
                from,
                to,
                event: edge.event,
                label: label(machine, edge),
                guarded: edge.guard.is_some(),
                kind,
                lane: u16::try_from(lane).unwrap_or(u16::MAX),
            })
        })
        .collect();

    let width = nodes
        .iter()
        .map(|n| n.x.saturating_add(NODE_WIDTH))
        .max()
        .unwrap_or(0);
    let height = nodes
        .iter()
        .map(|n| n.y.saturating_add(NODE_HEIGHT))
        .max()
        .unwrap_or(0);
    Layout {
        nodes,
        edges,
        width,
        height,
    }
}

#[cfg(test)]
// test code: a panic is a test failure, the intended reporting mechanism
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::indexing_slicing))]
mod tests {
    use super::*;
    use crate::catalog::catalog;

    const EXAMPLE: &str = include_str!("../../examples/attitude_controller.yaml");

    fn attitude() -> MachineInfo {
        let checked = middleware_model::check(EXAMPLE).unwrap();
        catalog(checked.model()).unwrap().remove(0)
    }

    /// Verifies: REQ-LNK-042
    #[test]
    fn same_input_gives_identical_layout() {
        let a = layout(&attitude());
        let b = layout(&attitude());
        assert_eq!(a, b);
    }

    /// Golden positions for the attitude controller.
    /// Verifies: REQ-LNK-042
    #[test]
    fn attitude_golden_positions() {
        let l = layout(&attitude());
        let placed: Vec<(&str, i32, i32)> = l
            .nodes
            .iter()
            .map(|n| (n.name.as_str(), n.x, n.y))
            .collect();
        assert_eq!(
            placed,
            vec![
                ("Initializing", 0, 0),
                ("Ready", 220, 0),
                ("Active", 440, 0),
                ("Shutdown", 440, 110),
                ("Fault", 660, 0),
            ]
        );
        assert!(l.nodes[0].initial);
        assert!(l.nodes.iter().all(|n| n.reachable));
        assert_eq!((l.width, l.height), (800, 154));
    }

    /// Verifies: REQ-LNK-042
    #[test]
    fn attitude_edges_have_labels_kinds_and_lanes() {
        let l = layout(&attitude());
        let edges: Vec<(&str, EdgeKind, u16)> = l
            .edges
            .iter()
            .map(|e| (e.label.as_str(), e.kind, e.lane))
            .collect();
        assert_eq!(
            edges,
            vec![
                ("Initialize", EdgeKind::Forward, 0),
                (
                    "Start [sensors_calibrated] / arm_actuators",
                    EdgeKind::Forward,
                    0
                ),
                ("Stop / disarm_actuators", EdgeKind::Backward, 1),
                ("FaultDetected", EdgeKind::Forward, 0),
                ("FaultCleared [fault_resolved]", EdgeKind::Backward, 0),
                ("ShutdownRequest", EdgeKind::Forward, 0),
                ("ShutdownRequest", EdgeKind::Backward, 0),
                ("ShutdownRequest", EdgeKind::Backward, 0),
            ]
        );
        assert!(l.edges[1].guarded);
        assert_eq!(l.node_of(StateId(3)), Some(4));
    }

    /// Unreachable states go in one extra column; self loops are marked.
    /// Verifies: REQ-LNK-042
    #[test]
    fn unreachable_states_and_self_loops() {
        let yaml = "version: \"1.0\"\nnamespace: t\ntypes:\n  enums:\n    - name: S\n      repr: u8\n      variants: [A, B, C, D]\n    - name: E\n      repr: u8\n      variants: [Go, Stay]\nstate_machines:\n  - name: M\n    state_type: S\n    initial_state: A\n    events: E\n    states:\n      - name: A\n      - name: B\n      - name: C\n      - name: D\n    transitions:\n      - from: A\n        event: Stay\n        to: A\n      - from: A\n        event: Go\n        to: B\n      - from: C\n        event: Go\n        to: D\n";
        let model = middleware_model::parser::parse_model(yaml).unwrap();
        let m = catalog(&model).unwrap().remove(0);
        let l = layout(&m);
        let placed: Vec<(&str, u16, u16, bool)> = l
            .nodes
            .iter()
            .map(|n| (n.name.as_str(), n.column, n.row, n.reachable))
            .collect();
        assert_eq!(
            placed,
            vec![
                ("A", 0, 0, true),
                ("B", 1, 0, true),
                ("C", 2, 0, false),
                ("D", 2, 1, false),
            ]
        );
        assert_eq!(l.edges[0].kind, EdgeKind::SelfLoop);
        assert_eq!(l.edges[2].kind, EdgeKind::Backward);
    }

    /// A hand-built [`MachineInfo`] whose diagram list omits the initial
    /// state and a transition target still lays out deterministically: only
    /// listed states are placed, and rows touching an unlisted state are
    /// dropped.
    /// Verifies: REQ-LNK-042
    #[test]
    fn states_missing_from_the_diagram_list_are_not_placed() {
        let edge = |from: u16, to: u16| crate::catalog::Edge {
            from: StateId(from),
            event: EventId(0),
            to: StateId(to),
            guard: None,
            action: None,
        };
        let m = MachineInfo {
            id: crate::catalog::MachineId(0),
            name: "M".to_string(),
            state_names: vec!["A".to_string(), "B".to_string(), "C".to_string()],
            event_names: vec!["E".to_string()],
            states: vec![StateId(1)],
            initial: StateId(0),
            edges: vec![edge(0, 0), edge(0, 2)],
        };
        let l = layout(&m);
        assert_eq!(l, layout(&m));
        let placed: Vec<(&str, u16, bool, bool)> = l
            .nodes
            .iter()
            .map(|n| (n.name.as_str(), n.column, n.initial, n.reachable))
            .collect();
        assert_eq!(placed, vec![("B", 1, false, false)]);
        assert!(l.edges.is_empty());
        assert_eq!(l.node_of(StateId(0)), None);
    }

    /// A hand-built machine whose edges form a cycle among states missing
    /// from the diagram list still lays out in bounded time.
    /// Verifies: REQ-LNK-042
    #[test]
    fn cycle_among_unlisted_states_terminates() {
        let edge = |from: u16, to: u16| crate::catalog::Edge {
            from: StateId(from),
            event: EventId(0),
            to: StateId(to),
            guard: None,
            action: None,
        };
        let m = MachineInfo {
            id: crate::catalog::MachineId(0),
            name: "M".to_string(),
            state_names: vec!["A".to_string(), "B".to_string()],
            event_names: vec!["E".to_string()],
            states: vec![StateId(0), StateId(1)],
            initial: StateId(0),
            edges: vec![edge(0, 2), edge(2, 2), edge(2, 3), edge(3, 2), edge(0, 1)],
        };
        let l = layout(&m);
        let placed: Vec<(&str, u16)> = l
            .nodes
            .iter()
            .map(|n| (n.name.as_str(), n.column))
            .collect();
        assert_eq!(placed, vec![("A", 0), ("B", 1)]);
    }

    /// Ids with no variant name are labelled `#<id>`.
    /// Verifies: REQ-LNK-042
    #[test]
    fn unnamed_states_and_events_are_labelled_by_id() {
        let m = MachineInfo {
            id: crate::catalog::MachineId(0),
            name: "M".to_string(),
            state_names: vec!["A".to_string()],
            event_names: Vec::new(),
            states: vec![StateId(0), StateId(7)],
            initial: StateId(0),
            edges: vec![crate::catalog::Edge {
                from: StateId(0),
                event: EventId(9),
                to: StateId(7),
                guard: None,
                action: Some("act".to_string()),
            }],
        };
        let l = layout(&m);
        let names: Vec<&str> = l.nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["A", "#7"]);
        assert_eq!(l.edges.len(), 1);
        assert_eq!(l.edges[0].label, "#9 / act");
        assert_eq!(l.edges[0].kind, EdgeKind::Forward);
    }
}
