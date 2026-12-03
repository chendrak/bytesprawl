//! Draws the app icon: a small sunburst on a dark rounded square.
//!
//! cargo run -p bytesprawl --example make_icon --release -- crates/bytesprawl/assets/icon.png

use std::f32::consts::TAU;

const SIZE: u32 = 1024;
/// Subsamples per axis, for smooth edges.
const SS: u32 = 4;

/// Inner radius, outer radius, and segments as (share of the turn, hue);
/// a negative hue leaves a gap.
type Ring = (f32, f32, Vec<(f32, f32)>);

fn rings() -> Vec<Ring> {
    vec![
        (
            118.0,
            238.0,
            vec![
                (0.36, 0.58),
                (0.24, 0.78),
                (0.18, 0.93),
                (0.13, 0.08),
                (0.09, 0.40),
            ],
        ),
        (
            250.0,
            352.0,
            vec![
                (0.20, 0.55),
                (0.10, 0.62),
                (0.13, 0.76),
                (0.08, 0.82),
                (0.12, 0.92),
                (0.07, 0.04),
                (0.06, 0.10),
                (0.24, -1.0),
            ],
        ),
    ]
}

fn hsv(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h = h.rem_euclid(1.0) * 6.0;
    let c = v * s;
    let x = c * (1.0 - ((h % 2.0) - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

/// Color at a point of the canvas (center origin), or None outside the icon.
fn sample(x: f32, y: f32, rings: &[Ring]) -> Option<[f32; 3]> {
    // macOS-style body: 824 px rounded square with 185 px corners.
    let (half, corner) = (412.0, 185.0);
    let (qx, qy) = (x.abs() - (half - corner), y.abs() - (half - corner));
    let outside = qx.max(0.0).hypot(qy.max(0.0)) - corner;
    if outside > 0.0 {
        return None;
    }
    let bg = {
        let t = (y + half) / (2.0 * half);
        let top = [0.13, 0.145, 0.20];
        let bottom = [0.075, 0.082, 0.115];
        [0, 1, 2].map(|i| top[i] + (bottom[i] - top[i]) * t)
    };
    let r = x.hypot(y);
    // Angle clockwise from 12 o'clock, as a share of the turn.
    let turn = (x.atan2(-y) / TAU).rem_euclid(1.0);
    if r < 104.0 {
        return Some([0.20, 0.22, 0.30]);
    }
    for (inner, outer, segs) in rings {
        if r < *inner || r > *outer {
            continue;
        }
        let mut start = 0.0;
        for &(share, hue) in segs {
            let end = start + share;
            if turn >= start && turn < end {
                // 6 px gaps between segments.
                let gap = 3.0 / (TAU * r);
                if hue < 0.0 || turn < start + gap || turn > end - gap {
                    return Some(bg);
                }
                let shade = 0.82 + 0.18 * (outer - r) / (outer - inner);
                return Some(hsv(hue, 0.55, 0.92 * shade));
            }
            start = end;
        }
    }
    Some(bg)
}

fn main() {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "crates/bytesprawl/assets/icon.png".into());
    let rings = rings();
    let mut img = image::RgbaImage::new(SIZE, SIZE);
    for py in 0..SIZE {
        for px in 0..SIZE {
            let (mut acc, mut hits) = ([0.0f32; 3], 0);
            for sy in 0..SS {
                for sx in 0..SS {
                    let x = px as f32 + (sx as f32 + 0.5) / SS as f32 - SIZE as f32 / 2.0;
                    let y = py as f32 + (sy as f32 + 0.5) / SS as f32 - SIZE as f32 / 2.0;
                    if let Some(c) = sample(x, y, &rings) {
                        (0..3).for_each(|i| acc[i] += c[i]);
                        hits += 1;
                    }
                }
            }
            if hits > 0 {
                let a = hits as f32 / (SS * SS) as f32;
                let c = acc.map(|v| (v / hits as f32 * 255.0).round() as u8);
                img.put_pixel(
                    px,
                    py,
                    image::Rgba([c[0], c[1], c[2], (a * 255.0).round() as u8]),
                );
            }
        }
    }
    if let Some(dir) = std::path::Path::new(&out).parent() {
        std::fs::create_dir_all(dir).expect("create icon folder");
    }
    img.save(&out).expect("save icon");
    println!("wrote {out}");
}
