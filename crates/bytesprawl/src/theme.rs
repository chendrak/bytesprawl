//! Palette and the chart coloring schemes.

use crate::report::Report;
use sprawl_core::layout::Segment;
use sprawl_core::{Category, NodeKind, Tree};

/// An opaque sRGB colour, 8 bits per channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color32([u8; 3]);

impl Color32 {
    pub const fn from_rgb(r: u8, g: u8, b: u8) -> Self {
        Self([r, g, b])
    }
    pub const fn r(self) -> u8 {
        self.0[0]
    }
    pub const fn g(self) -> u8 {
        self.0[1]
    }
    pub const fn b(self) -> u8 {
        self.0[2]
    }

    /// Hue, saturation and value in linear light (0..1 each), encoded as sRGB.
    pub fn from_hsv(h: f32, s: f32, v: f32) -> Self {
        let h = (h.fract() + 1.0).fract();
        let s = s.clamp(0.0, 1.0);
        let f = h * 6.0 - (h * 6.0).floor();
        let (p, q, t) = (v * (1.0 - s), v * (1.0 - f * s), v * (1.0 - (1.0 - f) * s));
        let [r, g, b] = match (h * 6.0).floor() as i32 % 6 {
            0 => [v, t, p],
            1 => [q, v, p],
            2 => [p, v, t],
            3 => [p, q, v],
            4 => [t, p, v],
            _ => [v, p, q],
        };
        let enc = |l: f32| -> u8 {
            if l <= 0.0 {
                0
            } else if l <= 0.0031308 {
                (3294.6 * l + 0.5) as u8
            } else if l <= 1.0 {
                (269.025 * l.powf(1.0 / 2.4) - 14.025 + 0.5) as u8
            } else {
                255
            }
        };
        Self([enc(r), enc(g), enc(b)])
    }
}

pub const BG: Color32 = Color32::from_rgb(0x14, 0x16, 0x1f);
pub const PANEL: Color32 = Color32::from_rgb(0x1b, 0x1e, 0x2a);
pub const RAISED: Color32 = Color32::from_rgb(0x24, 0x28, 0x37);
pub const BORDER: Color32 = Color32::from_rgb(0x2f, 0x34, 0x46);
pub const TEXT: Color32 = Color32::from_rgb(0xe6, 0xe8, 0xef);
/// Secondary text: 6.3:1 on raised surfaces, readable at 12 px.
pub const MUTED: Color32 = Color32::from_rgb(0xa3, 0xa9, 0xbc);
pub const ACCENT: Color32 = Color32::from_rgb(0x4f, 0x8c, 0xff);
pub const DANGER: Color32 = Color32::from_rgb(0xf0, 0x5d, 0x6c);
pub const WARN: Color32 = Color32::from_rgb(0xf0, 0xb2, 0x4a);
pub const SUCCESS: Color32 = Color32::from_rgb(0x45, 0xc7, 0x8b);
pub const SMALLER: Color32 = Color32::from_rgb(0x5a, 0x5f, 0x72);
pub const HIDDEN: Color32 = Color32::from_rgb(0x3a, 0x3e, 0x4e);

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColorMode {
    /// Rainbow by position, like a color wheel: neighbors share hues.
    Folder,
    /// By file type, so "what kind of stuff" is visible at a glance.
    Kind,
    /// By last modification: stale data glows warm.
    Age,
    /// By change since the previous scan: growth glows warm, shrinking green.
    Changes,
}

impl ColorMode {
    pub const ALL: [ColorMode; 4] = [
        ColorMode::Folder,
        ColorMode::Kind,
        ColorMode::Age,
        ColorMode::Changes,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ColorMode::Folder => "Color: Folders",
            ColorMode::Kind => "Color: File types",
            ColorMode::Age => "Color: Age",
            ColorMode::Changes => "Color: Changes",
        }
    }
}

pub fn category_color(c: Category) -> Color32 {
    match c {
        Category::Video => Color32::from_rgb(0xe8, 0x6a, 0x92),
        Category::Audio => Color32::from_rgb(0xb3, 0x7f, 0xeb),
        Category::Image => Color32::from_rgb(0x5c, 0xc8, 0xd7),
        Category::Archive => Color32::from_rgb(0xf2, 0xa6, 0x4b),
        Category::Document => Color32::from_rgb(0x7f, 0xb8, 0x6a),
        Category::Code => Color32::from_rgb(0x6f, 0x8f, 0xf2),
        Category::App => Color32::from_rgb(0xe0, 0xd0, 0x5a),
        Category::Data => Color32::from_rgb(0xc9, 0x85, 0x5f),
        Category::Model => Color32::from_rgb(0x3f, 0xc1, 0xa5),
        Category::Game => Color32::from_rgb(0xf2, 0x7a, 0x55),
        Category::Other => Color32::from_rgb(0x8c, 0x92, 0xa6),
    }
}

/// Age buckets in days and their colors, fresh to stale.
pub const AGE_STOPS: [(i64, Color32, &str); 5] = [
    (30, Color32::from_rgb(0x4f, 0xc3, 0xd9), "< 1 month"),
    (180, Color32::from_rgb(0x67, 0xc9, 0x8a), "< 6 months"),
    (365, Color32::from_rgb(0xd8, 0xcf, 0x5a), "< 1 year"),
    (365 * 3, Color32::from_rgb(0xf0, 0x92, 0x4a), "< 3 years"),
    (i64::MAX, Color32::from_rgb(0xe8, 0x55, 0x5f), "3+ years"),
];

pub fn age_color(modified: Option<i64>, now: i64) -> Color32 {
    let Some(m) = modified else { return SMALLER };
    let days = (now - m) / 86_400;
    AGE_STOPS
        .iter()
        .find(|(limit, _, _)| days < *limit)
        .map_or(SMALLER, |s| s.1)
}

/// Fill color of a chart segment. `angle` is the segment's mid-angle as a
/// fraction of a full turn (used for the folder rainbow) and `depth` its ring.
pub fn segment_color(
    report: &Report,
    seg: Segment,
    mode: ColorMode,
    angle: f32,
    depth: u8,
    now: i64,
) -> Color32 {
    let tree = &report.tree;
    let id = match seg {
        Segment::Smaller { .. } => return SMALLER,
        Segment::Node(id) => id,
    };
    let node = tree.node(id);
    if node.kind == NodeKind::Hidden {
        return HIDDEN;
    }
    match mode {
        ColorMode::Folder => {
            let d = depth.saturating_sub(1) as f32;
            let (sat, val) = if node.is_dir() {
                (0.62 - d * 0.045, 0.78 + d * 0.025)
            } else {
                (0.28, 0.72)
            };
            Color32::from_hsv(angle.rem_euclid(1.0), sat.max(0.2), val.min(0.97))
        }
        ColorMode::Kind => match node.kind {
            NodeKind::File(c) => category_color(c),
            _ => dominant_category_color(tree, id),
        },
        ColorMode::Age => age_color(node.modified, now),
        ColorMode::Changes => change_color(report, id),
    }
}

/// Change colors: (color, label) for the legend, in order.
pub const CHANGE_STOPS: [(Color32, &str); 4] = [
    (Color32::from_rgb(0xf2, 0x5f, 0x5c), "new"),
    (Color32::from_rgb(0xf0, 0xa2, 0x4a), "grew"),
    (Color32::from_rgb(0x45, 0xc7, 0x8b), "shrank"),
    (Color32::from_rgb(0x3d, 0x42, 0x55), "unchanged"),
];

fn change_color(report: &Report, id: sprawl_core::NodeId) -> Color32 {
    let [new, grew, shrank, same] = CHANGE_STOPS.map(|s| s.0);
    let after = report.tree.node(id).size;
    let (target, share) = match report.size_before(id) {
        None => return same,
        Some(None) => return new,
        Some(Some(before)) if before == after => return same,
        Some(Some(before)) if after > before => (grew, (after - before) as f32 / after as f32),
        Some(Some(before)) => (shrank, (before - after) as f32 / before.max(1) as f32),
    };
    // Even a small change shows; a big one in proportion to the item is full color.
    lerp(SMALLER, target, (0.35 + 0.65 * share.sqrt()).min(1.0))
}

fn lerp(a: Color32, b: Color32, t: f32) -> Color32 {
    let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

/// Directories in "file type" mode take a muted version of the color of the
/// category that fills them most, so the structure stays readable.
fn dominant_category_color(tree: &Tree, id: sprawl_core::NodeId) -> Color32 {
    // Walking a whole subtree per segment would be slow on big disks; sampling the
    // largest children is enough to pick a hue.
    let mut totals = [0u64; Category::ALL.len()];
    let mut stack = vec![(id, 0u8)];
    let mut visited = 0;
    while let Some((n, d)) = stack.pop() {
        visited += 1;
        if visited > 400 {
            break;
        }
        let node = tree.node(n);
        match node.kind {
            NodeKind::File(c) => totals[c as usize] += node.size,
            NodeKind::Dir if d < 4 => {
                stack.extend(tree.children(n).iter().take(12).map(|&c| (c, d + 1)))
            }
            _ => {}
        }
    }
    let best = Category::ALL
        .iter()
        .copied()
        .max_by_key(|&c| totals[c as usize])
        .unwrap_or(Category::Other);
    let c = category_color(best);
    Color32::from_rgb(
        ((c.r() as u16 + 2 * 0x4a) / 3) as u8,
        ((c.g() as u16 + 2 * 0x4e) / 3) as u8,
        ((c.b() as u16 + 2 * 0x62) / 3) as u8,
    )
}

pub fn lighten(c: Color32, t: f32) -> Color32 {
    let mix = |a: u8| (a as f32 + (255.0 - a as f32) * t) as u8;
    Color32::from_rgb(mix(c.r()), mix(c.g()), mix(c.b()))
}

pub fn dim(c: Color32, t: f32) -> Color32 {
    let mix = |a: u8, b: u8| (a as f32 * (1.0 - t) + b as f32 * t) as u8;
    Color32::from_rgb(mix(c.r(), BG.r()), mix(c.g(), BG.g()), mix(c.b(), BG.b()))
}
