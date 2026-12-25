//! The sunburst and treemap, drawn with Rune's vector shapes and plain elements.
//!
//! Geometry comes from `sprawl_core::layout` (the same as the egui app). The view lays the
//! chart out at the size Rune gave the "chart" element last frame; handlers hit-test against
//! the same cached layout.

use crate::state::{App, ViewMode};
use crate::style::{self, rgb};
use sprawl_core::layout::{self, Arc, Rect as LRect, Segment, SunburstParams, Tile, TreemapParams};
use sprawl_core::{NodeId, NodeKind, format};
use bytesprawl::report::Report;
use bytesprawl::theme;
use rune::{
    Color, Cx, Drag, DragItem, DragOutcome, El, Phase, Shape, Transition, Tx, canvas, col, el, text,
};
use std::f32::consts::TAU;

const RINGS: u8 = 7;
const RING_DECAY: f32 = 0.9;
const FOLDER_HEADER: f32 = 24.0;
const TREEMAP_HEADER: f32 = 30.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct Rings {
    pub cx: f32,
    pub cy: f32,
    pub r0: f32,
    inner: [f32; RINGS as usize + 1],
}

impl Rings {
    fn new(w: f32, h: f32) -> Self {
        let radius = (w.min(h) * 0.5 - 10.0).max(40.0);
        let r0 = radius * 0.24;
        let base = (radius - r0) * (1.0 - RING_DECAY) / (1.0 - RING_DECAY.powi(RINGS as i32));
        let mut inner = [r0; RINGS as usize + 1];
        for i in 1..=RINGS as usize {
            inner[i] = inner[i - 1] + base * RING_DECAY.powi(i as i32 - 1);
        }
        Self {
            cx: w * 0.5,
            cy: h * 0.5,
            r0,
            inner,
        }
    }

    fn band(&self, depth: u8) -> (f32, f32) {
        (self.inner[depth as usize - 1], self.inner[depth as usize])
    }

    fn ring_at(&self, r: f32) -> Option<u8> {
        (1..=RINGS).find(|&d| {
            let (a, b) = self.band(d);
            r >= a && r < b
        })
    }

    fn point(&self, angle: f32, r: f32) -> [f32; 2] {
        [self.cx + angle.sin() * r, self.cy - angle.cos() * r]
    }

    /// The radius at fractional ring `x` (0 is the disc's edge, 1 the first ring's outer edge).
    fn radius_at(&self, x: f32) -> f32 {
        if x <= 0.0 {
            return self.r0 * (1.0 + x).max(0.0);
        }
        let k = (x.floor() as usize).min(RINGS as usize - 1);
        let frac = x - k as f32;
        let (a, b) = (self.inner[k], self.inner[k + 1]);
        a + (b - a) * frac
    }
}

/// Where `id` sits around the current folder, 0 to 1: the hue its segment and list dot get.
pub fn hue_of(report: &Report, id: NodeId) -> f32 {
    let total = report.tree.node(report.center).size.max(1) as f64;
    let lineage = report.tree.lineage(id);
    let Some(top) = lineage
        .iter()
        .position(|&a| a == report.center)
        .and_then(|i| lineage.get(i + 1).copied())
    else {
        return 0.0;
    };
    let mut before = 0u64;
    for &c in report.tree.children(report.center) {
        if c == top {
            break;
        }
        before += report.tree.node(c).size;
    }
    ((before as f64 + report.tree.node(top).size as f64 * 0.5) / total) as f32
}

/// The chart's layout for one report (`App::report_serial`), size, folder and tree generation.
/// Node ids mean nothing in another report, so the report is part of the key.
#[derive(Default)]
pub struct ChartCache {
    key: Option<(u64, u32, u32, NodeId, u64, bool)>,
    pub rings: Rings,
    pub arcs: Vec<Arc>,
    pub tiles: Vec<Tile>,
}

/// What's under a point of the chart.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    Segment(Segment),
    /// The center disc (sunburst) or header (treemap): goes up a level.
    Up,
    Nothing,
}

impl ChartCache {
    pub fn ensure(&mut self, serial: u64, report: &Report, view: ViewMode, w: f32, h: f32) {
        let key = (
            serial,
            w.round() as u32,
            h.round() as u32,
            report.center,
            report.generation,
            view == ViewMode::Sunburst,
        );
        if self.key == Some(key) {
            return;
        }
        self.key = Some(key);
        match view {
            ViewMode::Sunburst => {
                self.rings = Rings::new(w, h);
                self.arcs = layout::sunburst(
                    &report.tree,
                    report.center,
                    SunburstParams {
                        max_depth: RINGS,
                        min_sweep: 0.012,
                    },
                );
                self.tiles.clear();
            }
            ViewMode::Treemap => {
                let body = LRect::new(
                    0.0,
                    TREEMAP_HEADER + 4.0,
                    w,
                    (h - TREEMAP_HEADER - 4.0).max(10.0),
                );
                self.tiles = layout::treemap(
                    &report.tree,
                    report.center,
                    body,
                    TreemapParams {
                        max_depth: 3,
                        min_area: 110.0,
                        header: FOLDER_HEADER,
                        padding: 3.0,
                    },
                );
                self.arcs.clear();
            }
        }
    }

    pub fn hit(&self, view: ViewMode, x: f32, y: f32) -> Hit {
        match view {
            ViewMode::Sunburst => {
                let (dx, dy) = (x - self.rings.cx, y - self.rings.cy);
                let r = (dx * dx + dy * dy).sqrt();
                if r < self.rings.r0 {
                    return Hit::Up;
                }
                let angle = dx.atan2(-dy).rem_euclid(TAU);
                self.rings
                    .ring_at(r)
                    .and_then(|ring| layout::sunburst_hit(&self.arcs, ring, angle))
                    .map_or(Hit::Nothing, |i| Hit::Segment(self.arcs[i].seg))
            }
            ViewMode::Treemap => {
                if y < TREEMAP_HEADER {
                    return Hit::Up;
                }
                self.tiles
                    .iter()
                    .rposition(|t| t.rect.contains(x, y))
                    .map_or(Hit::Nothing, |i| Hit::Segment(self.tiles[i].seg))
            }
        }
    }
}

// ---------------------------------------------------------------- handlers

fn pointer_hit(s: &App, x: f32, y: f32) -> Hit {
    let Some(r) = &s.report else {
        return Hit::Nothing;
    };
    let [_, _, w, h] = s.chart_rect;
    let mut cache = s.chart.borrow_mut();
    cache.ensure(s.report_serial(), r, s.view, w, h);
    cache.hit(s.view, x, y)
}

fn on_move(s: &mut App, x: f32, y: f32) {
    s.pointer = Some((x, y));
    s.hovered = match pointer_hit(s, x, y) {
        Hit::Segment(seg) => Some(seg),
        _ => None,
    };
}

fn on_press(s: &mut App) {
    if s.drag_moved {
        return;
    }
    let Some((x, y)) = s.pointer else { return };
    match pointer_hit(s, x, y) {
        Hit::Up => s.nav(|r| r.up()),
        Hit::Segment(Segment::Node(id)) => s.open(id),
        _ => {}
    }
}

fn on_secondary(s: &mut App, e: rune::PointerEvent, tx: &mut Tx) {
    if let Hit::Segment(Segment::Node(id)) = pointer_hit(s, e.x, e.y) {
        crate::menus::context(s, id, e.window(), tx);
    }
}

/// The file a drag out of the window carries: the hovered segment, when it's on disk.
pub fn drag_item(s: &App, id: Option<NodeId>) -> Option<DragItem> {
    let r = s.report.as_ref()?;
    let id = id?;
    if !r.tree.on_disk || !r.tree.is_attached(id) || r.tree.node(id).kind == NodeKind::Hidden {
        return None;
    }
    Some(DragItem::new().file(r.tree.full_path(id)))
}

/// A drag out that ended back over the collector (where the window doesn't take the drop
/// itself) still collects.
pub fn drag_out_ended(s: &mut App, id: Option<NodeId>, outcome: DragOutcome) {
    let [x, y, w, h] = s.collector_rect;
    let (mx, my) = s.mouse;
    if let (DragOutcome::Cancelled, Some(id)) = (outcome, id)
        && mx >= x
        && mx < x + w
        && my >= y
        && my < y + h
    {
        s.collect(id);
    }
}

/// Dragging a segment toward the collector.
fn on_drag(s: &mut App, d: &mut Drag) {
    match d.phase {
        Phase::Down => {
            s.drag_moved = false;
            s.press_id = match pointer_hit(s, d.x, d.y) {
                Hit::Segment(Segment::Node(id)) => Some(id),
                _ => None,
            };
        }
        Phase::Move => {
            if d.dx.abs() + d.dy.abs() > 6.0 {
                s.drag_moved = true;
            }
            if let (true, Some(id)) = (s.drag_moved, s.press_id) {
                s.drag_to(id, s.chart_rect[0] + d.x, s.chart_rect[1] + d.y, false);
            }
        }
        Phase::Up => {
            if let (true, Some(id)) = (s.drag_moved, s.press_id) {
                let (x, y) = (s.chart_rect[0] + d.x, s.chart_rect[1] + d.y);
                if d.cancelled() {
                    s.dragging = None;
                } else {
                    s.drag_to(id, x, y, true);
                }
            }
            s.press_id = None;
        }
    }
}

// ---------------------------------------------------------------- view

/// The chart area: whichever chart is chosen, filling the space it's given.
pub fn view(s: &App, cx: &mut Cx<App>) -> El {
    let report = s.report.as_ref().expect("report view");
    let mut area = el()
        .key("chart")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .on_layout(|s: &mut App, r| s.chart_rect = r)
        .on_pointer_move_local(|s: &mut App, e, _tx: &mut Tx| on_move(s, e.x, e.y))
        .on_hover_change(|s: &mut App, on, _tx: &mut Tx| {
            if !on {
                s.pointer = None;
                s.hovered = None;
            }
        })
        .on_press(on_press)
        .on_secondary_press_local(on_secondary)
        .on_drag(|s: &mut App, d, _tx: &mut Tx| on_drag(s, d));
    // On macOS a segment drags out as its file (to Finder, Mail, a terminal...); elsewhere
    // Rune ignores this and the drag above runs.
    if report.tree.on_disk {
        area = area
            .drag_out(|s: &App| drag_item(s, s.hovered.and_then(|h| h.node())))
            .on_drag_start(|s: &mut App, _tx: &mut Tx| {
                s.press_id = s.hovered.and_then(|h| h.node());
            })
            .on_drag_end(|s: &mut App, outcome, _tx: &mut Tx| {
                let id = s.press_id.take();
                drag_out_ended(s, id, outcome);
            });
    }
    // First frame: no size yet; the next one has it.
    let Some([w, h]) = cx.layout_size("chart") else {
        return area;
    };
    if w < 20.0 || h < 20.0 {
        return area;
    }
    let mut cache = s.chart.borrow_mut();
    cache.ensure(s.report_serial(), report, s.view, w, h);
    let now = s.now();
    let pointer_seg = s.pointer.and_then(|(x, y)| match cache.hit(s.view, x, y) {
        Hit::Segment(seg) => Some(seg),
        _ => None,
    });
    let over_up = s
        .pointer
        .is_some_and(|(x, y)| cache.hit(s.view, x, y) == Hit::Up);
    area = match s.view {
        ViewMode::Sunburst => sunburst(s, report, &cache, now, over_up, area),
        ViewMode::Treemap => treemap(s, report, &cache, now, over_up, w, area),
    };
    // A tooltip by the pointer, only for what's under it (not a list row's echo).
    if let (Some(seg), Some((x, y)), None, None) =
        (pointer_seg, s.pointer, s.dragging, s.zoom_progress())
    {
        area = area.child(tooltip(report, seg, now, x, y, w, h));
    }
    area
}

/// Fill of a segment after the type filter, collector and hover tints.
fn tint(
    s: &App,
    report: &Report,
    seg: Segment,
    angle: f32,
    depth: u8,
    now: i64,
    (hovered, lit_path): (Option<Segment>, &[NodeId]),
) -> Color {
    let mut c = theme::segment_color(report, seg, s.color, angle, depth, now);
    let owner = match seg {
        Segment::Node(id) => id,
        Segment::Smaller { parent, .. } => parent,
    };
    if s.is_collected(owner) {
        c = theme::dim(c, 0.6);
    }
    if report.only_type.is_some() && !seg.node().is_some_and(|id| report.type_lit(id)) {
        c = theme::dim(c, 0.78);
    }
    // A hovered cleanup idea or duplicate card lights up its items; the rest dims.
    if report.spotlit(owner) == Some(false) {
        c = theme::dim(c, 0.7);
    }
    if Some(seg) == hovered {
        c = theme::lighten(c, 0.35);
    } else if seg.node().is_some_and(|id| lit_path.contains(&id)) {
        c = theme::lighten(c, 0.15);
    }
    rgb(c)
}

fn annulus(rings: &Rings, a0: f32, a1: f32, r_in: f32, r_out: f32) -> Vec<[f32; 2]> {
    let steps = (((a1 - a0) / 0.035).ceil() as usize).max(1);
    let mut pts = Vec::with_capacity(steps * 2 + 2);
    for i in 0..=steps {
        pts.push(rings.point(a0 + (a1 - a0) * i as f32 / steps as f32, r_out));
    }
    for i in (0..=steps).rev() {
        pts.push(rings.point(a0 + (a1 - a0) * i as f32 / steps as f32, r_in));
    }
    pts
}

fn lit_path(report: &Report, hovered: Option<Segment>) -> Vec<NodeId> {
    match hovered {
        Some(Segment::Node(id)) if report.tree.is_attached(id) => report.tree.lineage(id),
        Some(Segment::Smaller { parent, .. }) => report.tree.lineage(parent),
        _ => Vec::new(),
    }
}

fn sunburst(s: &App, report: &Report, cache: &ChartCache, now: i64, over_up: bool, area: El) -> El {
    let rings = &cache.rings;
    if let Some((z, t)) = s.zoom_progress()
        && let Some(frame) = zoom_frame(s, report, rings, z, t, now)
    {
        return area.child(frame);
    }
    // The rings change only with the folder, size, colours, type filter or collector, so a hover
    // reuses them (`memo`) and draws its highlight in a small layer on top.
    let version = (
        (rings.cx.to_bits(), rings.cy.to_bits()),
        (s.report_serial(), report.center),
        report.generation,
        s.color as u8,
        report.only_type,
        s.collector.items.clone(),
        now / 3600,
        // The previous scan (Changes colours) and a hovered cleanup card's spotlight.
        (report.previous_scanned_at(), s.spot_key),
    );
    let base = rune::memo("rings", version, || {
        let mut shape = Shape::new();
        for arc in &cache.arcs {
            let (r_in, r_out) = rings.band(arc.depth);
            let color = tint(
                s,
                report,
                arc.seg,
                arc.mid() / TAU,
                arc.depth,
                now,
                (None, &[]),
            );
            // A hairline gap between neighbours, sized at the outer edge.
            let gap = (0.7 / r_out).min((arc.end - arc.start) * 0.25);
            let (a0, a1) = (arc.start + gap, arc.end - gap);
            if a1 <= a0 {
                continue;
            }
            shape = shape.fill(annulus(rings, a0, a1, r_in + 0.6, r_out - 0.6), color);
        }
        canvas(shape)
            .key("rings")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
    });
    // Hover: the hovered arc lit and outlined, the folders above it lit a little.
    let path = lit_path(report, s.hovered);
    let mut glow = Shape::new();
    for arc in &cache.arcs {
        let hovered = Some(arc.seg) == s.hovered;
        if !hovered && !arc.seg.node().is_some_and(|id| path.contains(&id)) {
            continue;
        }
        let (r_in, r_out) = rings.band(arc.depth);
        let gap = (0.7 / r_out).min((arc.end - arc.start) * 0.25);
        if arc.end - gap > arc.start + gap {
            let lift = Color::WHITE.alpha(if hovered { 0.35 } else { 0.15 });
            glow = glow.fill(
                annulus(
                    rings,
                    arc.start + gap,
                    arc.end - gap,
                    r_in + 0.6,
                    r_out - 0.6,
                ),
                lift,
            );
        }
        if hovered {
            let mut ring = annulus(rings, arc.start, arc.end, r_in, r_out);
            ring.push(ring[0]);
            glow = glow.stroke(ring, 1.5, Color::WHITE);
        }
    }
    let area = area.child(base).child(
        canvas(glow)
            .key("glow")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .inert(),
    );
    // The center disc names the folder, or what's hovered.
    let (title, size, sub) = match s.hovered {
        Some(seg) => caption(report, seg),
        None => {
            let n = report.tree.node(report.center);
            (n.name.to_string(), n.size, format::counted(n.files, "file"))
        }
    };
    let sub = sub.split(" · ").next().unwrap_or_default().to_string();
    let r = rings.r0 - 2.0;
    let can_up = report.tree.node(report.center).parent.is_some();
    let disc_fill = if over_up {
        theme::lighten(theme::RAISED, 0.08)
    } else {
        theme::RAISED
    };
    let mut disc = col()
        .key("center")
        .absolute(rings.cx - r, rings.cy - r)
        .size(r * 2.0, r * 2.0)
        .radius(r)
        .fill(rgb(disc_fill))
        .center()
        .gap(2.0)
        .px(6.0)
        .children(fitted(&title, r).map(|font| {
            text(title.clone())
                .key("center-title")
                .font(font)
                .color(style::muted())
                .truncate()
        }))
        .child(
            text(format::bytes(size))
                .key("center-size")
                .font(size_font(&format::bytes(size), rings.r0, r))
                .color(style::text()),
        )
        .children(fitted(&sub, r).map(|font| {
            text(sub.clone())
                .key("center-sub")
                .font(font)
                .color(style::muted())
                .truncate()
        }));
    if over_up && can_up {
        disc = disc.child(
            text("↑ up")
                .key("center-up")
                .font(style::SMALL)
                .color(style::accent()),
        );
    }
    area.child(disc)
}

/// The centre disc's small text: shrunk (down to 9 pt) to fit the disc of radius `r` before it
/// has to be cut short.
pub(crate) fn fitted(t: &str, r: f32) -> Option<rune::TextStyle> {
    // The text lines sit off the disc's middle; about 1.6 r of chord is free there.
    let room = r * 1.6 - 12.0;
    let w = rune::text::measure(t, &[], style::SMALL, None).0;
    if w <= room {
        return Some(style::SMALL);
    }
    let size = style::SMALL.size * room / w;
    // Too small to read: leave the line out (the sidebar shows it) rather than cut it.
    (size >= 9.0).then(|| rune::TextStyle::new(size, 400.0))
}

/// The centre disc's size figure: scaled with the rings, and shrunk to stay inside the disc.
pub(crate) fn size_font(t: &str, r0: f32, r: f32) -> rune::TextStyle {
    let size = (r0 * 0.28).clamp(14.0, 26.0);
    let style = rune::TextStyle::new(size, 500.0);
    let room = r * 1.7 - 12.0;
    let w = rune::text::measure(t, &[], style, None).0;
    if w <= room {
        style
    } else {
        rune::TextStyle::new((size * room / w).max(10.0), 500.0)
    }
}

/// One frame of a zoom: the subtree under `inner` widens to the full circle and its rings
/// slide inward while everything else fades out (or the reverse, going up). As the egui app's.
fn zoom_frame(
    s: &App,
    report: &Report,
    rings: &Rings,
    z: crate::state::Zoom,
    t: f32,
    now: i64,
) -> Option<El> {
    let tree = &report.tree;
    if !tree.is_attached(z.inner) || !tree.is_attached(z.outer) {
        return None;
    }
    let d = (tree.depth(z.inner) - tree.depth(z.outer)) as f32;
    let eased = t * t * (3.0 - 2.0 * t);
    let k = if z.zoom_in { eased } else { 1.0 - eased };
    let arcs = layout::sunburst(
        tree,
        z.outer,
        SunburstParams {
            max_depth: RINGS + d as u8,
            min_sweep: 0.004,
        },
    );
    let target = arcs.iter().find(|a| a.seg == Segment::Node(z.inner))?;
    let (ia0, ia1) = (target.start, target.end);
    let in_sub = |seg: Segment| match seg {
        Segment::Node(id) => id == z.inner || tree.is_ancestor(z.inner, id),
        Segment::Smaller { parent, .. } => parent == z.inner || tree.is_ancestor(z.inner, parent),
    };
    let mut shape = Shape::new();
    for arc in &arcs {
        let sub = in_sub(arc.seg);
        let widen = |a: f32| {
            if sub {
                a + ((a - ia0) / (ia1 - ia0) * TAU - a) * k
            } else {
                a
            }
        };
        let ring = if sub {
            arc.depth as f32 - d * k
        } else {
            arc.depth as f32
        };
        if ring - 1.0 >= RINGS as f32 {
            continue;
        }
        let (a0, a1) = (widen(arc.start), widen(arc.end));
        let depth = ring.round().max(1.0) as u8;
        let mut color = tint(
            s,
            report,
            arc.seg,
            (a0 + a1) * 0.5 / TAU,
            depth,
            now,
            (None, &[]),
        );
        if !sub {
            color = color.alpha(1.0 - k);
        }
        let (r_in, r_out) = (rings.radius_at(ring - 1.0), rings.radius_at(ring));
        if r_out - r_in < 0.5 || color.a <= 0.0 {
            continue;
        }
        let gap = (0.7 / r_out).min((a1 - a0) * 0.25);
        let (g0, g1) = (a0 + gap, a1 - gap);
        if g1 <= g0 {
            continue;
        }
        shape = shape.fill(
            annulus(rings, g0, g1, r_in + 0.6, (r_out - 0.6).max(r_in + 0.6)),
            color,
        );
    }
    // The disc names the folder it's leaving, then the one it's reaching.
    let label = if k < 0.5 { z.outer } else { z.inner };
    let n = tree.node(label);
    let r = rings.r0 - 2.0;
    Some(
        el().key("zoom")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .inert()
            .child(
                canvas(shape)
                    .key("zoom-rings")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full(),
            )
            .child(
                col()
                    .key("center")
                    .absolute(rings.cx - r, rings.cy - r)
                    .size(r * 2.0, r * 2.0)
                    .radius(r)
                    .fill(rgb(theme::RAISED))
                    .center()
                    .gap(2.0)
                    .px(10.0)
                    .child(
                        text(n.name.to_string())
                            .key("center-title")
                            .font(style::SMALL)
                            .color(style::muted())
                            .truncate(),
                    )
                    .child(
                        text(format::bytes(n.size))
                            .key("center-size")
                            .font(rune::TextStyle::new(
                                (rings.r0 * 0.28).clamp(14.0, 26.0),
                                500.0,
                            ))
                            .color(style::text()),
                    ),
            ),
    )
}

fn treemap(
    s: &App,
    report: &Report,
    cache: &ChartCache,
    now: i64,
    over_up: bool,
    w: f32,
    mut area: El,
) -> El {
    let n = report.tree.node(report.center);
    let up = if n.parent.is_some() {
        "   ↑ click to go up"
    } else {
        ""
    };
    area = area.child(
        el().key("tm-header")
            .absolute(0.0, 0.0)
            .size(w, TREEMAP_HEADER)
            .radius(6.0)
            .px(10.0)
            .center_y()
            .fill(rgb(if over_up {
                theme::lighten(theme::RAISED, 0.08)
            } else {
                theme::RAISED
            }))
            .child(
                text(format!("{} — {}{up}", n.name, format::bytes(n.size)))
                    .key("tm-title")
                    .font(style::BODY)
                    .color(style::text())
                    .truncate(),
            ),
    );

    // Hue by position among the center's children, as the egui treemap does.
    let total = n.size.max(1) as f64;
    // The top-level tiles are the center's largest children, in order: only those need a
    // hue (a folder of 100k files would otherwise hash every child on every frame).
    let shown = cache
        .tiles
        .iter()
        .filter(|t| t.depth == 1 && matches!(t.seg, Segment::Node(_)))
        .count();
    let mut root_frac = std::collections::HashMap::with_capacity(shown);
    let mut acc = 0.0;
    for &c in report.tree.children(report.center).iter().take(shown) {
        let sz = report.tree.node(c).size as f64;
        root_frac.insert(c, ((acc + sz * 0.5) / total) as f32);
        acc += sz;
    }
    let frac_of = |mut id: NodeId| loop {
        if let Some(&f) = root_frac.get(&id) {
            return f;
        }
        match report.tree.node(id).parent {
            Some(p) => id = p,
            None => return 0.0,
        }
    };
    let expanded: std::collections::HashSet<NodeId> = cache
        .tiles
        .iter()
        .filter_map(|t| match t.seg {
            Segment::Node(id) => report.tree.node(id).parent,
            Segment::Smaller { parent, .. } => Some(parent),
        })
        .collect();
    let path = lit_path(report, s.hovered);
    for t in &cache.tiles {
        let inset = if t.depth == 1 { 1.5 } else { 0.5 };
        let (x, y, tw, th) = (
            t.rect.x + inset,
            t.rect.y + inset,
            t.rect.w - inset * 2.0,
            t.rect.h - inset * 2.0,
        );
        if tw < 1.0 || th < 1.0 {
            continue;
        }
        let owner = match t.seg {
            Segment::Node(id) => id,
            Segment::Smaller { parent, .. } => parent,
        };
        let color = tint(
            s,
            report,
            t.seg,
            frac_of(owner),
            t.depth,
            now,
            (s.hovered, &path),
        );
        let is_dir = t.seg.node().is_some_and(|id| report.tree.node(id).is_dir());
        let (name, size, _) = caption(report, t.seg);
        // Keyed by what it shows, so a tile that's still there after opening a folder grows
        // into its new place instead of popping.
        let tile_key = match t.seg {
            Segment::Node(id) => format!("tile-{id}"),
            Segment::Smaller { parent, .. } => format!("tile-more-{parent}"),
        };
        let mut tile = el()
            .key(tile_key)
            .transition(Transition::opacity())
            .absolute(x, y)
            .size(tw, th)
            .radius(3.0)
            .clip_rounded(3.0);
        if Some(t.seg) == s.hovered {
            tile = tile.border(2.0, Color::WHITE);
        }
        if is_dir && t.seg.node().is_some_and(|id| expanded.contains(&id)) {
            // A folder whose children are drawn inside it: a darker body under a label strip.
            let body = color.mix(style::bg(), 0.5);
            let mut head = rune::row()
                .key("head")
                .w_full()
                .h(FOLDER_HEADER.min(th))
                .px(7.0)
                .gap(8.0)
                .center_y()
                .corners([3.0, 3.0, 0.0, 0.0])
                .fill(body.mix(style::bg(), 0.2));
            // Labels only where they fit; a cut-off "…" says nothing.
            if tw > 48.0 {
                head = head.child(
                    text(name)
                        .key("name")
                        .font(style::SMALL)
                        .color(style::text())
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            }
            if tw > 130.0 {
                head = head.child(
                    text(format::bytes(size))
                        .key("size")
                        .font(style::SMALL)
                        .color(style::muted()),
                );
            }
            tile = tile.fill(body).child(head);
        } else {
            // A cushion: lighter at the top, darker at the bottom.
            tile = tile.gradient(color.mix(Color::WHITE, 0.18), color.mix(style::bg(), 0.25));
            if tw > 80.0 && th > 24.0 {
                let ink = if color.luminance() > 0.25 {
                    rgb(theme::Color32::from_rgb(0x12, 0x14, 0x1c))
                } else {
                    Color::WHITE
                };
                let mut label = col().key("label").w_full().px(6.0).pt(5.0).gap(2.0).child(
                    text(name)
                        .key("name")
                        .font(style::SMALL)
                        .color(ink)
                        .truncate(),
                );
                if th > 44.0 {
                    label = label.child(
                        text(format::bytes(size))
                            .key("size")
                            .font(style::SMALL)
                            .color(ink.alpha(0.75)),
                    );
                }
                tile = tile.child(label);
            }
        }
        area = area.child(tile);
    }
    area
}

pub fn caption(report: &Report, seg: Segment) -> (String, u64, String) {
    match seg {
        Segment::Node(id) => {
            let n = report.tree.node(id);
            let parent = n.parent.map(|p| report.tree.node(p).size).unwrap_or(n.size);
            let sub = if n.is_dir() {
                format!(
                    "{} · {} of parent",
                    format::counted(n.files, "file"),
                    format::percent(n.size, parent)
                )
            } else {
                format!("{} of parent", format::percent(n.size, parent))
            };
            (n.name.to_string(), n.size, sub)
        }
        Segment::Smaller { count, size, .. } => (
            format!("{count} smaller items"),
            size,
            "too small to draw".into(),
        ),
    }
}

fn tooltip(report: &Report, seg: Segment, now: i64, x: f32, y: f32, w: f32, h: f32) -> El {
    const TW: f32 = 300.0;
    let (name, size, sub) = caption(report, seg);
    let mut card = col()
        .key("tooltip")
        .w(TW)
        .padding(10.0)
        .gap(3.0)
        .radius(8.0)
        .fill(style::raised())
        .border(1.0, style::border())
        .shadow(4.0, 16.0, Color::BLACK.alpha(0.4))
        .inert()
        .child(
            text(name)
                .key("name")
                .font(style::STRONG)
                .color(style::text())
                .truncate(),
        )
        .child(
            text(format::bytes(size))
                .key("size")
                .font(style::LARGE)
                .color(style::text()),
        )
        .child(
            text(sub)
                .key("sub")
                .font(style::SMALL)
                .color(style::muted()),
        );
    match seg {
        Segment::Node(id) if report.tree.node(id).kind == NodeKind::Hidden => {
            card = card.child(
                text("Used space the scan couldn't see: system data, other users' files, snapshots, or folders without permission.")
                    .key("why")
                    .font(style::SMALL)
                    .color(style::muted())
                    .wrap(),
            );
        }
        Segment::Node(id) => {
            let n = report.tree.node(id);
            if let Some(m) = n.modified {
                card = card.child(
                    text(format!("Modified {}", format::age(m, now)))
                        .key("age")
                        .font(style::SMALL)
                        .color(style::muted()),
                );
            }
            card = card.child(
                text(report.tree.full_path(id))
                    .key("path")
                    .font(style::SMALL)
                    .color(style::muted())
                    .truncate_middle(),
            );
            let hint = if n.is_dir() {
                "Click to open · drag to the collector"
            } else {
                "Drag to the collector to remove"
            };
            card = card.child(
                text(hint)
                    .key("hint")
                    .font(style::SMALL)
                    .color(style::accent()),
            );
        }
        Segment::Smaller { .. } => {
            card = card.child(
                text("Open the folder to see them in the list")
                    .key("hint")
                    .font(style::SMALL)
                    .color(style::accent()),
            );
        }
    }
    // Beside the pointer, flipped to stay inside the chart.
    let left = if x + 16.0 + TW > w {
        (x - 16.0 - TW).max(0.0)
    } else {
        x + 16.0
    };
    let top = if y + 170.0 > h {
        (y - 170.0).max(0.0)
    } else {
        y + 12.0
    };
    card.absolute(left, top).instant_changes()
}
