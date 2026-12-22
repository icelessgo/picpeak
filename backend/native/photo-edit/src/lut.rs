//! Parallel trilinear 3D LUT application over interleaved 8-bit sRGB RGB buffers.

use rayon::prelude::*;

use crate::math::{apply_lut_f32, clamp01, js_round};

/// Validates `lut_size >= 2` and `lut_data.len() == lut_size^3 * 3` without overflow.
pub fn validate_lut_f32(lut_data: &[f32], lut_size: usize) -> Result<(), String> {
    if lut_size < 2 {
        return Err("lutSize must be at least 2".to_string());
    }
    let expected = lut_size
        .checked_mul(lut_size)
        .and_then(|v| v.checked_mul(lut_size))
        .and_then(|v| v.checked_mul(3))
        .ok_or_else(|| "lutSize overflows buffer length calculation".to_string())?;
    if lut_data.len() != expected {
        return Err(format!(
            "lutData length {} does not match lutSize^3 * 3 ({})",
            lut_data.len(),
            expected
        ));
    }
    Ok(())
}

/// Applies a 3D LUT over an interleaved 8-bit sRGB buffer (`len % 3 == 0`), mixed by `amount`.
pub fn apply_lut_buffer(
    rgb: &[u8],
    lut_data: &[f32],
    lut_size: usize,
    amount: f64,
) -> Result<Vec<u8>, String> {
    if !rgb.len().is_multiple_of(3) {
        return Err(format!(
            "rgb buffer length ({}) must be a multiple of 3",
            rgb.len()
        ));
    }
    validate_lut_f32(lut_data, lut_size)?;
    if !amount.is_finite() {
        return Err("amount must be a finite number".to_string());
    }
    if rgb.is_empty() {
        return Ok(Vec::new());
    }
    if amount == 0.0 {
        return Ok(rgb.to_vec());
    }

    let mut out = vec![0_u8; rgb.len()];
    // Process in chunks of 4096 pixels (12288 bytes) to amortize rayon scheduling.
    const CHUNK_BYTES: usize = 4096 * 3;
    out.par_chunks_mut(CHUNK_BYTES)
        .zip(rgb.par_chunks(CHUNK_BYTES))
        .for_each(|(dst_chunk, src_chunk)| {
            let (dst_pixels, _) = dst_chunk.as_chunks_mut::<3>();
            let (src_pixels, _) = src_chunk.as_chunks::<3>();
            for (dst_px, src_px) in dst_pixels.iter_mut().zip(src_pixels.iter()) {
                let mut v = [
                    src_px[0] as f64 / 255.0,
                    src_px[1] as f64 / 255.0,
                    src_px[2] as f64 / 255.0,
                ];
                apply_lut_f32(lut_data, lut_size, amount, &mut v);
                dst_px[0] = js_round(clamp01(v[0]) * 255.0) as u8;
                dst_px[1] = js_round(clamp01(v[1]) * 255.0) as u8;
                dst_px[2] = js_round(clamp01(v[2]) * 255.0) as u8;
            }
        });

    Ok(out)
}
