//! Proofs checked with Kani (`cargo kani -p sprawl-core`). A proof covers
//! every value of its inputs, not a sample.
//!
//! Only the treemap clip is here. Proofs of tree edits (remove and shrink
//! keep sizes summed and children sorted) and of the sunburst's first ring
//! were tried, and CBMC ran out of memory (15 GB) on each, even with six
//! nodes, sizes below 16 and std's sort swapped for an insertion sort. The
//! property tests in `tests/invariants.rs` cover those instead.

use crate::layout::{self, Rect};

/// Any finite rectangle clipped to a positive one starts inside it and has
/// no negative size. Its far edge, `x + w`, is inside only up to rounding:
/// Kani finds inputs where `x0 + (x1 - x0)` lands an ulp past `x1` (at chart
/// sizes an ulp is ~10^-4 px), so that half isn't asserted here.
#[kani::proof]
#[kani::solver(cadical)]
fn clipped_rects_stay_inside() {
    let f = || {
        let v: f32 = kani::any();
        kani::assume(v.is_finite() && v.abs() < 1e6);
        v
    };
    let r = Rect::new(f(), f(), f().abs(), f().abs());
    let q = layout::clip_for_proof(Rect::new(f(), f(), f(), f()), r);
    assert!(q.w >= 0.0 && q.h >= 0.0);
    assert!(q.x >= r.x && q.y >= r.y);
    assert!(q.x <= r.x + r.w && q.y <= r.y + r.h);
}
