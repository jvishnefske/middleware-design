//! State machine tab: paints each machine's diagram from
//! [`web_core::layout()`] and highlights the state the device last reported.
//!
//! Nodes are rounded rectangles at the layout's integer positions; the
//! initial state has a double border and unreachable states are dimmed.
//! Edges are quadratic Bézier curves between the node borders: forward
//! edges are straight unless they share a node pair with an earlier edge
//! (their [`LayoutEdge::lane`]), backward edges bow out by a quarter of
//! their length so they clear the nodes between, and self loops are drawn
//! as a loop above the node. Labels sit at the curve's midpoint; guarded
//! transitions are drawn in amber and their label shows the guard.
//! This module is drawing only: geometry inputs come from the layout.

use egui::epaint::{CubicBezierShape, QuadraticBezierShape};
use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, ScrollArea, Sense, Shape, Stroke,
    StrokeKind, Ui, Vec2,
};
use web_core::layout::{EdgeKind, LayoutEdge, LayoutNode, NODE_HEIGHT, NODE_WIDTH};
use web_core::{AppState, Layout, Msg, StateId};

/// Space around the diagram for curved edges and loops.
const MARGIN: Vec2 = Vec2::new(40.0, 140.0);
/// Extra bend per lane of parallel edges.
const LANE_BEND: f32 = 30.0;

/// Converts a layout coordinate to a screen offset, saturating at the
/// `i16` range (far beyond any real diagram).
fn px(v: i32) -> f32 {
    let clamped = v.clamp(i32::from(i16::MIN), i32::from(i16::MAX));
    i16::try_from(clamped).map(f32::from).unwrap_or(0.0)
}

/// Converts a lane number to pixels.
fn lanes(lane: u16) -> f32 {
    f32::from(lane) * LANE_BEND
}

/// Renders the tab. It produces no messages.
pub fn show(ui: &mut Ui, state: &AppState) -> Vec<Msg> {
    let Some(loaded) = state.model.loaded() else {
        ui.label("Load a valid model on the Model tab to see its state machines.");
        return Vec::new();
    };
    if loaded.machines().is_empty() {
        ui.label("The model has no state machines.");
        return Vec::new();
    }
    ScrollArea::both().id_salt("fsm_scroll").show(ui, |ui| {
        for (machine, layout) in loaded.machines().iter().zip(loaded.layouts()) {
            let reported = state.telemetry.state_of(machine.id);
            ui.horizontal(|ui| {
                ui.heading(&machine.name);
                ui.label(format!("(machine {})", machine.id.0));
                match reported.and_then(|s| machine.state_name(s)) {
                    Some(name) => ui.colored_label(Color32::LIGHT_GREEN, format!("live: {}", name)),
                    None => ui.weak("no telemetry"),
                };
            });
            diagram(ui, layout, reported);
            ui.add_space(16.0);
        }
    });
    Vec::new()
}

/// Screen rectangle of a node.
fn node_rect(origin: Pos2, node: &LayoutNode) -> Rect {
    Rect::from_min_size(
        origin + Vec2::new(px(node.x), px(node.y)),
        Vec2::new(px(NODE_WIDTH), px(NODE_HEIGHT)),
    )
}

/// Point where the ray from `rect`'s centre towards `toward` leaves it.
fn border_point(rect: Rect, toward: Pos2) -> Pos2 {
    let c = rect.center();
    let d = toward - c;
    let half = rect.size() / 2.0;
    let tx = if d.x.abs() > f32::EPSILON {
        half.x / d.x.abs()
    } else {
        f32::INFINITY
    };
    let ty = if d.y.abs() > f32::EPSILON {
        half.y / d.y.abs()
    } else {
        f32::INFINITY
    };
    let t = tx.min(ty).min(1.0);
    c + d * t
}

/// Paints one machine.
fn diagram(ui: &mut Ui, layout: &Layout, live: Option<StateId>) {
    let size = Vec2::new(px(layout.width), px(layout.height)) + MARGIN * 2.0;
    let (response, painter) = ui.allocate_painter(size, Sense::hover());
    let origin = response.rect.min + MARGIN;
    let visuals = ui.visuals();
    let text_color = visuals.text_color();
    let edge_color = visuals.weak_text_color();
    let guarded_color = Color32::from_rgb(214, 160, 60);
    let label_bg = visuals.extreme_bg_color;

    for edge in &layout.edges {
        let (Some(from), Some(to)) = (layout.nodes.get(edge.from), layout.nodes.get(edge.to))
        else {
            continue;
        };
        let color = if edge.guarded {
            guarded_color
        } else {
            edge_color
        };
        let stroke = Stroke::new(1.5, color);
        let label_at = draw_edge(
            &painter,
            node_rect(origin, from),
            node_rect(origin, to),
            edge,
            stroke,
        );
        let galley = painter.layout_no_wrap(edge.label.clone(), FontId::proportional(11.0), color);
        let label_rect = Align2::CENTER_CENTER
            .anchor_size(label_at, galley.size())
            .expand(2.0);
        painter.rect_filled(label_rect, CornerRadius::same(3), label_bg);
        painter.galley(label_rect.min + Vec2::splat(2.0), galley, color);
    }

    for node in &layout.nodes {
        let rect = node_rect(origin, node);
        let is_live = live == Some(node.state);
        let fill = if is_live {
            Color32::from_rgb(40, 110, 60)
        } else if node.reachable {
            visuals.widgets.inactive.bg_fill
        } else {
            visuals.faint_bg_color
        };
        let border = if is_live {
            Stroke::new(2.5, Color32::LIGHT_GREEN)
        } else {
            Stroke::new(1.0, text_color)
        };
        painter.rect_filled(rect, CornerRadius::same(10), fill);
        painter.rect_stroke(rect, CornerRadius::same(10), border, StrokeKind::Inside);
        if node.initial {
            painter.rect_stroke(
                rect.expand(3.0),
                CornerRadius::same(12),
                Stroke::new(1.0, text_color),
                StrokeKind::Outside,
            );
        }
        let name_color = if node.reachable {
            text_color
        } else {
            edge_color
        };
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            &node.name,
            FontId::proportional(14.0),
            name_color,
        );
    }
}

/// Draws an arrowhead at `tip` pointing along `direction`.
fn arrowhead(painter: &egui::Painter, tip: Pos2, direction: Vec2, stroke: Stroke) {
    let dir = direction.normalized();
    let back = -dir * 9.0;
    let side = Vec2::new(-dir.y, dir.x) * 4.5;
    painter.add(Shape::convex_polygon(
        vec![tip, tip + back + side, tip + back - side],
        stroke.color,
        Stroke::NONE,
    ));
}

/// Draws one edge and returns where its label goes.
fn draw_edge(
    painter: &egui::Painter,
    from: Rect,
    to: Rect,
    edge: &LayoutEdge,
    stroke: Stroke,
) -> Pos2 {
    if edge.kind == EdgeKind::SelfLoop {
        let rise = 45.0 + lanes(edge.lane);
        let start = Pos2::new(from.center().x - 25.0, from.top());
        let end = Pos2::new(from.center().x + 25.0, from.top());
        let c1 = start + Vec2::new(-20.0, -rise);
        let c2 = end + Vec2::new(20.0, -rise);
        painter.add(CubicBezierShape::from_points_stroke(
            [start, c1, c2, end],
            false,
            Color32::TRANSPARENT,
            stroke,
        ));
        arrowhead(painter, end, end - c2, stroke);
        return Pos2::new(from.center().x, from.top() - rise * 0.75 - 6.0);
    }
    let start = border_point(from, to.center());
    let end = border_point(to, from.center());
    let chord = end - start;
    let normal = Vec2::new(-chord.y, chord.x).normalized();
    let bend = match edge.kind {
        EdgeKind::Backward => chord.length() * 0.25 + lanes(edge.lane),
        EdgeKind::Forward | EdgeKind::SelfLoop => lanes(edge.lane),
    };
    let control = start + chord * 0.5 + normal * bend;
    painter.add(QuadraticBezierShape::from_points_stroke(
        [start, control, end],
        false,
        Color32::TRANSPARENT,
        stroke,
    ));
    arrowhead(painter, end, end - control, stroke);
    // Midpoint of the quadratic curve.
    Pos2::new(
        0.25 * start.x + 0.5 * control.x + 0.25 * end.x,
        0.25 * start.y + 0.5 * control.y + 0.25 * end.y,
    )
}
