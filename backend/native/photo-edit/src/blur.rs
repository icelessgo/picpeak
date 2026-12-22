//! Exact 3-pass integer box blur matching `photoEditMath.blurPlane`.
//!
//! Uses `i64` sliding sums and ECMA-262 `Math.round` semantics (`js_round`).
//! Horizontal and vertical passes run in parallel via `rayon` with zero `unsafe`
//! and zero false sharing.

use rayon::prelude::*;

use crate::math::js_round;

/// Exact match to `photoEditMath.boxesForGauss(sigma)`.
pub fn boxes_for_gauss(sigma: f64) -> [usize; 3] {
    let n = 3.0_f64;
    let ideal = ((12.0 * sigma * sigma / n) + 1.0).sqrt();
    let mut wl = ideal.floor() as isize;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wl = wl.max(1);
    let wu = wl + 2;
    let wl_f = wl as f64;
    let m = js_round(
        (12.0 * sigma * sigma - n * wl_f * wl_f - 4.0 * n * wl_f - 3.0 * n) / (-4.0 * wl_f - 4.0),
    ) as isize;
    [
        if 0 < m { wl as usize } else { wu as usize },
        if 1 < m { wl as usize } else { wu as usize },
        if 2 < m { wl as usize } else { wu as usize },
    ]
}

/// Parallel horizontal box pass: each row is contiguous and completely independent.
fn box_pass_horizontal(src: &[i16], dst: &mut [i16], width: usize, radius: usize) {
    let span = (2 * radius + 1) as f64;
    let last = (width - 1) as isize;
    let r = radius as isize;

    dst.par_chunks_exact_mut(width)
        .zip(src.par_chunks_exact(width))
        .for_each(|(dst_row, src_row)| {
            let mut sum: i64 = 0;
            for j in -r..=r {
                let idx = j.clamp(0, last) as usize;
                sum += src_row[idx] as i64;
            }
            for (i, dst_cell) in dst_row.iter_mut().enumerate().take(width) {
                *dst_cell = js_round(sum as f64 / span) as i16;
                let add_idx = (i as isize + r + 1).min(last) as usize;
                let sub_idx = (i as isize - r).max(0) as usize;
                sum += src_row[add_idx] as i64 - src_row[sub_idx] as i64;
            }
        });
}

/// Parallel vertical box pass using disjoint row bands.
///
/// Each band processes tiles of up to `COL_TILE` columns at a time with a small
/// stack-allocated accumulator array so reads and writes hit sequential cache lines.
/// Because `i64` summation is exact and associative, the sliding sum in every band
/// matches the single-column JS loop bit-for-bit.
fn box_pass_vertical(src: &[i16], dst: &mut [i16], width: usize, height: usize, radius: usize) {
    let span = (2 * radius + 1) as f64;
    let last = (height - 1) as isize;
    let r = radius as isize;
    let kernel = 2 * radius + 1;

    // Choose band height so recomputing the initial sum at each band top is amortized.
    let band_rows = (kernel * 4).max(64).min(height);
    let band_elems = band_rows * width;

    const COL_TILE: usize = 64;

    dst.par_chunks_mut(band_elems)
        .enumerate()
        .for_each(|(band_idx, dst_band)| {
            let y_start = band_idx * band_rows;
            let rows_in_band = dst_band.len() / width;

            let mut x0 = 0;
            let mut sums = [0_i64; COL_TILE];
            while x0 < width {
                let tile_w = (width - x0).min(COL_TILE);

                // Seed sums for row `y_start`.
                for s in &mut sums[..tile_w] {
                    *s = 0;
                }
                for j in -r..=r {
                    let sy = (y_start as isize + j).clamp(0, last) as usize;
                    let src_row = &src[sy * width + x0..sy * width + x0 + tile_w];
                    for (s, &v) in sums[..tile_w].iter_mut().zip(src_row.iter()) {
                        *s += v as i64;
                    }
                }

                // Slide down through the band.
                for dy in 0..rows_in_band {
                    let y = y_start + dy;
                    let dst_slice = &mut dst_band[dy * width + x0..dy * width + x0 + tile_w];
                    for (out, &s) in dst_slice.iter_mut().zip(sums[..tile_w].iter()) {
                        *out = js_round(s as f64 / span) as i16;
                    }
                    if dy + 1 < rows_in_band {
                        let add_y = (y as isize + r + 1).min(last) as usize;
                        let sub_y = (y as isize - r).max(0) as usize;
                        let add_row = &src[add_y * width + x0..add_y * width + x0 + tile_w];
                        let sub_row = &src[sub_y * width + x0..sub_y * width + x0 + tile_w];
                        for ((s, &a), &b) in sums[..tile_w]
                            .iter_mut()
                            .zip(add_row.iter())
                            .zip(sub_row.iter())
                        {
                            *s += a as i64 - b as i64;
                        }
                    }
                }

                x0 += tile_w;
            }
        });
}

/// Blurs `plane` in place using `scratch` (same length as `plane`).
pub fn blur_plane_in_place(
    plane: &mut [i16],
    scratch: &mut [i16],
    width: usize,
    height: usize,
    sigma: f64,
) {
    if width == 0 || height == 0 {
        return;
    }
    for size in boxes_for_gauss(sigma) {
        let radius = (size - 1) / 2;
        if radius == 0 {
            continue;
        }
        box_pass_horizontal(plane, scratch, width, radius);
        box_pass_vertical(scratch, plane, width, height, radius);
    }
}

/// Returns a new blurred copy of `plane`.
pub fn blur_plane_owned(
    plane: &[i16],
    width: usize,
    height: usize,
    sigma: f64,
) -> Result<Vec<i16>, String> {
    if !sigma.is_finite() || sigma < 0.0 {
        return Err("sigma must be a finite non-negative number".to_string());
    }
    let expected = width
        .checked_mul(height)
        .ok_or_else(|| "Plane dimensions overflow".to_string())?;
    if plane.len() != expected {
        return Err(format!(
            "plane length {} does not match width * height ({})",
            plane.len(),
            expected
        ));
    }
    let mut out = plane.to_vec();
    if expected == 0 {
        return Ok(out);
    }
    let boxes = boxes_for_gauss(sigma);
    if boxes.iter().all(|&s| s <= 1) {
        return Ok(out);
    }
    let mut scratch = vec![0_i16; expected];
    for size in boxes {
        let radius = (size - 1) / 2;
        if radius == 0 {
            continue;
        }
        box_pass_horizontal(&out, &mut scratch, width, radius);
        box_pass_vertical(&scratch, &mut out, width, height, radius);
    }
    Ok(out)
}
