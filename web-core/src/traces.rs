//! Requirement traceability tables derived from a model.
//!
//! [`trace_rows`] lists every model element that carries a `traces` field
//! (enums, structs, messages, components, math blocks and state machines),
//! in that order and in declaration order within each kind.
//! [`requirement_rows`] lists the model's requirements in declaration order,
//! each with the elements that trace to it; a requirement nothing traces to
//! has an empty list, and a trace naming an undeclared requirement is not
//! listed under any requirement (see [`dangling_traces`]).

use middleware_model::Model;

/// Kind of a traced model element.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ElementKind {
    /// `types.enums` entry.
    Enum,
    /// `types.structs` entry.
    Struct,
    /// `messages` entry.
    Message,
    /// `components` entry.
    Component,
    /// `math_blocks` entry.
    MathBlock,
    /// `state_machines` entry.
    StateMachine,
}

impl ElementKind {
    /// Lower-case display name.
    pub fn label(self) -> &'static str {
        match self {
            ElementKind::Enum => "enum",
            ElementKind::Struct => "struct",
            ElementKind::Message => "message",
            ElementKind::Component => "component",
            ElementKind::MathBlock => "math block",
            ElementKind::StateMachine => "state machine",
        }
    }
}

/// One traced element.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceRow {
    /// Element kind.
    pub kind: ElementKind,
    /// Element name.
    pub name: String,
    /// Requirement ids from its `traces` field.
    pub traces: Vec<String>,
}

/// One requirement with the elements tracing to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequirementRow {
    /// Requirement id.
    pub id: String,
    /// Description.
    pub description: String,
    /// Level.
    pub level: String,
    /// Elements whose `traces` name this id, in [`trace_rows`] order.
    pub traced_by: Vec<(ElementKind, String)>,
}

/// Every element with its `traces`, in the order described above.
pub fn trace_rows(model: &Model) -> Vec<TraceRow> {
    let row = |kind: ElementKind, name: &str, traces: &[String]| TraceRow {
        kind,
        name: name.to_string(),
        traces: traces.to_vec(),
    };
    let t = &model.types;
    t.enums
        .iter()
        .map(|e| row(ElementKind::Enum, &e.name, &e.traces))
        .chain(
            t.structs
                .iter()
                .map(|s| row(ElementKind::Struct, &s.name, &s.traces)),
        )
        .chain(
            model
                .messages
                .iter()
                .map(|m| row(ElementKind::Message, &m.name, &m.traces)),
        )
        .chain(
            model
                .components
                .iter()
                .map(|c| row(ElementKind::Component, &c.name, &c.traces)),
        )
        .chain(
            model
                .math_blocks
                .iter()
                .map(|b| row(ElementKind::MathBlock, &b.name, &b.traces)),
        )
        .chain(
            model
                .state_machines
                .iter()
                .map(|f| row(ElementKind::StateMachine, &f.name, &f.traces)),
        )
        .collect()
}

/// Requirements with the elements tracing to each.
pub fn requirement_rows(model: &Model) -> Vec<RequirementRow> {
    let rows = trace_rows(model);
    model
        .requirements
        .iter()
        .map(|r| RequirementRow {
            id: r.id.clone(),
            description: r.description.clone(),
            level: r.level.clone(),
            traced_by: rows
                .iter()
                .filter(|row| row.traces.contains(&r.id))
                .map(|row| (row.kind, row.name.clone()))
                .collect(),
        })
        .collect()
}

/// Trace ids that name no declared requirement, each with its element.
pub fn dangling_traces(model: &Model) -> Vec<(ElementKind, String, String)> {
    trace_rows(model)
        .into_iter()
        .flat_map(|row| {
            row.traces
                .into_iter()
                .map(move |id| (row.kind, row.name.clone(), id))
        })
        .filter(|(_, _, id)| !model.requirements.iter().any(|r| &r.id == id))
        .collect()
}

#[cfg(test)]
// test code: a panic is a test failure, the intended reporting mechanism
#[cfg_attr(test, allow(clippy::unwrap_used, clippy::indexing_slicing))]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../examples/attitude_controller.yaml");

    #[test]
    fn attitude_traces() {
        let checked = middleware_model::check(EXAMPLE).unwrap();
        let rows = trace_rows(checked.model());
        assert_eq!(rows.len(), 3 + 2 + 3 + 1 + 4 + 1);
        assert_eq!(rows[0].kind, ElementKind::Enum);
        assert_eq!(rows[0].name, "ControlMode");
        assert_eq!(rows.last().map(|r| r.kind), Some(ElementKind::StateMachine));

        let reqs = requirement_rows(checked.model());
        let ids: Vec<&str> = reqs.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["REQ-ATT-001", "REQ-ATT-002", "REQ-ATT-003", "REQ-ATT-004"]
        );
        assert_eq!(
            reqs[2].traced_by,
            vec![
                (ElementKind::MathBlock, "pitch_pid".to_string()),
                (ElementKind::MathBlock, "roll_pid".to_string()),
                (ElementKind::MathBlock, "yaw_pid".to_string()),
            ]
        );
        assert_eq!(
            reqs[3].traced_by,
            vec![(ElementKind::Message, "TelemetryData".to_string())]
        );
        assert!(dangling_traces(checked.model()).is_empty());
    }

    #[test]
    fn undeclared_trace_ids_are_dangling() {
        let yaml = "version: \"1.0\"\nnamespace: t\ntypes:\n  enums:\n    - name: S\n      repr: u8\n      traces: [REQ-X]\n      variants: [A]\n";
        let model = middleware_model::parser::parse_model(yaml).unwrap();
        assert_eq!(
            dangling_traces(&model),
            vec![(ElementKind::Enum, "S".to_string(), "REQ-X".to_string())]
        );
        assert!(requirement_rows(&model).is_empty());
        assert_eq!(ElementKind::MathBlock.label(), "math block");
    }

    #[test]
    fn every_element_kind_has_a_label() {
        let labels: Vec<&str> = [
            ElementKind::Enum,
            ElementKind::Struct,
            ElementKind::Message,
            ElementKind::Component,
            ElementKind::MathBlock,
            ElementKind::StateMachine,
        ]
        .into_iter()
        .map(ElementKind::label)
        .collect();
        assert_eq!(
            labels,
            [
                "enum",
                "struct",
                "message",
                "component",
                "math block",
                "state machine"
            ]
        );
    }
}
