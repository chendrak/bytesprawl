//! Geometry for the two chart views: a radial sunburst and a squarified treemap.
//! Pure functions so they can be unit-tested and reused by any renderer.

use crate::tree::{NodeId, Tree};
use std::f32::consts::TAU;

/// One drawable piece of a chart: either a real node or the merged
/// "smaller items" remainder of a directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Segment {
    Node(NodeId),
    Smaller {
        parent: NodeId,
        count: u32,
        size: u64,
    },
}

impl Segment {
    pub fn node(self) -> Option<NodeId> {
        match self {
            Segment::Node(id) => Some(id),
            Segment::Smaller { .. } => None,
        }
    }

    pub fn size(self, tree: &Tree) -> u64 {
        match self {
            Segment::Node(id) => tree.node(id).size,
            Segment::Smaller { size, .. } => size,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arc {
    pub seg: Segment,
    /// Ring index, 1 = innermost ring around the center disc.
    pub depth: u8,
    /// Radians, clockwise from 12 o'clock.
    pub start: f32,
    pub end: f32,
}

impl Arc {
    pub fn mid(&self) -> f32 {
        (self.start + self.end) * 0.5
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SunburstParams {
    pub max_depth: u8,
    /// Children narrower than this many radians merge into a "smaller items" arc.
    pub min_sweep: f32,
}

impl Default for SunburstParams {
    fn default() -> Self {
        Self {
            max_depth: 7,
            min_sweep: 0.012,
        }
    }
}

/// Lays out the rings around `center`. Arcs are emitted parent-before-child.
pub fn sunburst(tree: &Tree, center: NodeId, params: SunburstParams) -> Vec<Arc> {
    let mut out = Vec::new();
    place_ring(tree, center, 1, 0.0, TAU, params, &mut out);
    out
}

fn place_ring(
    tree: &Tree,
    id: NodeId,
    depth: u8,
    start: f32,
    sweep: f32,
    p: SunburstParams,
    out: &mut Vec<Arc>,
) {
    let total = tree.node(id).size;
    if total == 0 || depth > p.max_depth {
        return;
    }
    let mut a = start;
    let kids = tree.children(id);
    for (i, &c) in kids.iter().enumerate() {
        let size = tree.node(c).size;
        let s = sweep * (size as f64 / total as f64) as f32;
        if s < p.min_sweep {
            let rest: u64 = kids[i..].iter().map(|&k| tree.node(k).size).sum();
            let rs = sweep * (rest as f64 / total as f64) as f32;
            if rest > 0 && rs > p.min_sweep * 0.25 {
                let seg = Segment::Smaller {
                    parent: id,
                    count: (kids.len() - i) as u32,
                    size: rest,
                };
                out.push(Arc {
                    seg,
                    depth,
                    start: a,
                    end: a + rs,
                });
            }
            break;
        }
        out.push(Arc {
            seg: Segment::Node(c),
            depth,
            start: a,
            end: a + s,
        });
        if tree.node(c).is_dir() {
            place_ring(tree, c, depth + 1, a, s, p, out);
        }
        a += s;
    }
}

/// Finds the arc under a point given in ring units: `ring` is the ring index
/// (1-based) and `angle` is radians clockwise from 12 o'clock in `0..TAU`.
pub fn sunburst_hit(arcs: &[Arc], ring: u8, angle: f32) -> Option<usize> {
    arcs.iter()
        .position(|a| a.depth == ring && angle >= a.start && angle < a.end)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }

    /// Shrinks to the part inside `r` (an empty rect at the nearest edge if none).
    fn clip_to(&mut self, r: Rect) {
        if self.w >= 0.0
            && self.h >= 0.0
            && self.x >= r.x
            && self.y >= r.y
            && self.x + self.w <= r.x + r.w
            && self.y + self.h <= r.y + r.h
        {
            return;
        }
        // max/min rather than clamp: they don't panic on NaN.
        let x0 = self.x.max(r.x).min(r.x + r.w);
        let y0 = self.y.max(r.y).min(r.y + r.h);
        let x1 = (self.x + self.w).min(r.x + r.w).max(x0);
        let y1 = (self.y + self.h).min(r.y + r.h).max(y0);
        *self = Rect::new(x0, y0, x1 - x0, y1 - y0);
    }

    fn inset(&self, left: f32, top: f32, right: f32, bottom: f32) -> Rect {
        Rect::new(
            self.x + left,
            self.y + top,
            (self.w - left - right).max(0.0),
            (self.h - top - bottom).max(0.0),
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    pub seg: Segment,
    pub rect: Rect,
    /// 1 = direct child of the chart root.
    pub depth: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct TreemapParams {
    pub max_depth: u8,
    /// Tiles smaller than this (in px²) merge into a "smaller items" tile.
    pub min_area: f32,
    /// Height reserved for a directory's label strip before nesting its children.
    pub header: f32,
    pub padding: f32,
}

impl Default for TreemapParams {
    fn default() -> Self {
        Self {
            max_depth: 3,
            min_area: 90.0,
            header: 16.0,
            padding: 2.0,
        }
    }
}

/// Squarified treemap of `center`'s descendants. Tiles are emitted parent-before-child.
pub fn treemap(tree: &Tree, center: NodeId, bounds: Rect, p: TreemapParams) -> Vec<Tile> {
    let mut out = Vec::new();
    place_tiles(tree, center, bounds, 1, p, &mut out);
    out
}

fn place_tiles(tree: &Tree, id: NodeId, r: Rect, depth: u8, p: TreemapParams, out: &mut Vec<Tile>) {
    let total = tree.node(id).size;
    if total == 0 || depth > p.max_depth || r.w < 2.0 || r.h < 2.0 {
        return;
    }
    let area = r.w * r.h;
    let kids = tree.children(id);
    let mut segs: Vec<(Segment, f64)> = Vec::new();
    for (i, &c) in kids.iter().enumerate() {
        let size = tree.node(c).size;
        if size == 0 {
            break;
        }
        if (size as f64 / total as f64) as f32 * area < p.min_area {
            let rest: u64 = kids[i..].iter().map(|&k| tree.node(k).size).sum();
            segs.push((
                Segment::Smaller {
                    parent: id,
                    count: (kids.len() - i) as u32,
                    size: rest,
                },
                rest as f64,
            ));
            break;
        }
        segs.push((Segment::Node(c), size as f64));
    }
    // Leave room for space that has no child (e.g. a directory's own entry size).
    let used: f64 = segs.iter().map(|s| s.1).sum();
    let mut sizes: Vec<f64> = segs.iter().map(|s| s.1).collect();
    if (total as f64) > used * 1.0001 {
        sizes.push(total as f64 - used);
    }
    let rects = squarify(&sizes, r);
    for (&(seg, _), rect) in segs.iter().zip(rects) {
        out.push(Tile { seg, rect, depth });
        if let Segment::Node(c) = seg
            && tree.node(c).is_dir()
            && rect.h > p.header + 2.0 * p.padding + 6.0
            && rect.w > 2.0 * p.padding + 6.0
        {
            let inner = rect.inset(p.padding, p.header, p.padding, p.padding);
            place_tiles(tree, c, inner, depth + 1, p, out);
        }
    }
}

/// Squarified layout (Bruls, Huizing & van Wijk) of `sizes`, which must be
/// sorted largest first. Returns one rect per size, in order.
pub fn squarify(sizes: &[f64], r: Rect) -> Vec<Rect> {
    let total: f64 = sizes.iter().sum();
    if total <= 0.0 || r.w <= 0.0 || r.h <= 0.0 {
        return vec![Rect::new(r.x, r.y, 0.0, 0.0); sizes.len()];
    }
    let scale = (r.w as f64 * r.h as f64) / total;
    let areas: Vec<f64> = sizes.iter().map(|s| s * scale).collect();
    let mut out = Vec::with_capacity(sizes.len());
    let (mut x, mut y, mut w, mut h) = (r.x as f64, r.y as f64, r.w as f64, r.h as f64);
    let mut i = 0;
    while i < areas.len() {
        let short = w.min(h).max(1e-9);
        let mut j = i + 1;
        let mut best = worst(&areas[i..j], short);
        while j < areas.len() {
            let candidate = worst(&areas[i..=j], short);
            if candidate > best {
                break;
            }
            best = candidate;
            j += 1;
        }
        let row = &areas[i..j];
        let row_sum: f64 = row.iter().sum();
        let thickness = row_sum / short;
        let mut offset = 0.0;
        for &a in row {
            let len = if thickness > 0.0 { a / thickness } else { 0.0 };
            if w >= h {
                out.push(Rect::new(
                    x as f32,
                    (y + offset) as f32,
                    thickness as f32,
                    len as f32,
                ));
            } else {
                out.push(Rect::new(
                    (x + offset) as f32,
                    y as f32,
                    len as f32,
                    thickness as f32,
                ));
            }
            offset += len;
        }
        if w >= h {
            x += thickness;
            w -= thickness;
        } else {
            y += thickness;
            h -= thickness;
        }
        i = j;
    }
    // Rounding can leave the last strip a hair thin, and a tiny piece laid in
    // it then pokes out past the edge; keep every piece inside `r`.
    for q in &mut out {
        q.clip_to(r);
    }
    out
}

#[cfg(kani)]
pub(crate) fn clip_for_proof(mut q: Rect, r: Rect) -> Rect {
    q.clip_to(r);
    q
}

fn worst(row: &[f64], short: f64) -> f64 {
    let sum: f64 = row.iter().sum();
    let (min, max) = row
        .iter()
        .fold((f64::MAX, 0.0f64), |(lo, hi), &a| (lo.min(a), hi.max(a)));
    let s2 = short * short;
    let sum2 = sum * sum;
    (s2 * max / sum2).max(sum2 / (s2 * min.max(1e-12)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::TreeBuilder;

    fn tree() -> Tree {
        let mut b = TreeBuilder::new("r", "/r", false);
        b.add_path("a/x.bin", 600, None);
        b.add_path("a/y.bin", 200, None);
        b.add_path("b.bin", 199, None);
        b.add_path("tiny.bin", 1, None);
        b.finish()
    }

    #[test]
    fn sunburst_covers_circle_and_merges_tiny() {
        let t = tree();
        let arcs = sunburst(
            &t,
            t.root(),
            SunburstParams {
                max_depth: 4,
                min_sweep: 0.02,
            },
        );
        let ring1: Vec<_> = arcs.iter().filter(|a| a.depth == 1).collect();
        assert_eq!(ring1.len(), 3);
        assert!(matches!(
            ring1[2].seg,
            Segment::Smaller {
                count: 1,
                size: 1,
                ..
            }
        ));
        assert!((ring1.last().unwrap().end - TAU).abs() < 1e-4);
        let a = t.children(t.root())[0];
        let hit = sunburst_hit(&arcs, 2, 0.1).unwrap();
        assert_eq!(t.node(arcs[hit].seg.node().unwrap()).parent, Some(a));
    }

    #[test]
    fn squarify_preserves_area() {
        let r = Rect::new(0.0, 0.0, 300.0, 200.0);
        let rects = squarify(&[6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0], r);
        let area: f32 = rects.iter().map(|r| r.w * r.h).sum();
        assert!((area - 60_000.0).abs() < 1.0);
        for q in &rects {
            assert!(q.x >= -0.01 && q.y >= -0.01 && q.x + q.w <= 300.01 && q.y + q.h <= 200.01);
        }
    }

    #[test]
    fn treemap_nests_directories() {
        let t = tree();
        let tiles = treemap(
            &t,
            t.root(),
            Rect::new(0.0, 0.0, 400.0, 300.0),
            TreemapParams::default(),
        );
        assert!(tiles.iter().any(|t| t.depth == 2));
    }
}
