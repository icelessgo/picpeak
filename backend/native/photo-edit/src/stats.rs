//! O(N) percentile and clipping stats matching `photoEditMath.toneStats`.

use std::cmp::Ordering;

use crate::math::{level_of, AUTO_CLIP_LEVEL};

#[derive(Clone, Copy, Debug)]
pub struct ToneStatsResult {
    pub p005: f64,
    pub p10: f64,
    pub p50: f64,
    pub p99: f64,
    pub p995: f64,
    pub clipped: f64,
}

#[inline]
fn percentile_index(q: f64, len: usize) -> usize {
    let last = len - 1;
    let raw = (q * last as f64).floor();
    if raw <= 0.0 {
        0
    } else if raw >= last as f64 {
        last
    } else {
        raw as usize
    }
}

/// Computes tone statistics in O(N) time using `select_nth_unstable_by`.
/// Matches `photoEditMath.toneStats(luminances, white)` identically.
pub fn tone_stats(luminances: &[f32], white: f64) -> ToneStatsResult {
    let len = luminances.len();
    if len == 0 {
        return ToneStatsResult {
            p005: f64::NAN,
            p10: f64::NAN,
            p50: f64::NAN,
            p99: f64::NAN,
            p995: f64::NAN,
            clipped: 0.0,
        };
    }

    let clip_threshold = AUTO_CLIP_LEVEL * white;
    let mut clipped: usize = 0;
    let mut levels = Vec::with_capacity(len);
    for &y in luminances {
        let yf = y as f64;
        if yf >= clip_threshold {
            clipped += 1;
        }
        levels.push(level_of(yf));
    }

    let cmp = |a: &f64, b: &f64| -> Ordering { a.total_cmp(b) };

    let i005 = percentile_index(0.005, len);
    let i10 = percentile_index(0.1, len);
    let i50 = percentile_index(0.5, len);
    let i99 = percentile_index(0.99, len);
    let i995 = percentile_index(0.995, len);

    // Partition from highest percentile down so each call operates on a strictly smaller prefix.
    let p995 = *levels.select_nth_unstable_by(i995, cmp).1;

    let p99 = if i99 == i995 {
        p995
    } else {
        *levels[..i995].select_nth_unstable_by(i99, cmp).1
    };

    let p50 = if i50 == i99 {
        p99
    } else {
        *levels[..i99].select_nth_unstable_by(i50, cmp).1
    };

    let p10 = if i10 == i50 {
        p50
    } else {
        *levels[..i50].select_nth_unstable_by(i10, cmp).1
    };

    let p005 = if i005 == i10 {
        p10
    } else {
        *levels[..i10].select_nth_unstable_by(i005, cmp).1
    };

    ToneStatsResult {
        p005,
        p10,
        p50,
        p99,
        p995,
        clipped: clipped as f64 / len as f64,
    }
}
