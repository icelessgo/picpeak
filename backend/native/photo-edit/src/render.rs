//! Parallel two-pass plain full-res render pipeline matching `photoEditMath.renderEdit`.

use rayon::prelude::*;

use crate::blur::blur_plane_in_place;
use crate::lut::validate_lut_f32;
use crate::math::{
    apply_lut_f32, build_srgb_decode_table, clamp01, detail_sigmas, js_round, luminance,
    output_pixel, prepare, quant_level, scene_pixel, EditParams, Encoder, LEVEL_SCALE,
};

#[derive(Clone, Debug)]
pub struct LutSpec {
    pub size: usize,
    pub data: Vec<f32>,
    pub amount: f64,
}

#[derive(Clone, Debug)]
pub struct RenderConfig {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    pub params: EditParams,
    pub linear: bool,
    pub exposure_bias: f64,
    pub lut: Option<LutSpec>,
}

pub fn validate_render_input(src_len: usize, cfg: &RenderConfig) -> Result<(), String> {
    if cfg.width == 0 || cfg.height == 0 {
        return Err("width and height must be positive integers".to_string());
    }
    if cfg.channels != 3 && cfg.channels != 4 {
        return Err("channels must be 3 or 4".to_string());
    }
    let bytes_per_sample = if cfg.linear { 2usize } else { 1usize };
    let expected = cfg
        .width
        .checked_mul(cfg.height)
        .and_then(|v| v.checked_mul(cfg.channels))
        .and_then(|v| v.checked_mul(bytes_per_sample))
        .ok_or_else(|| "Image dimensions overflow buffer length calculation".to_string())?;
    if src_len < expected {
        return Err(format!(
            "src buffer length ({src_len}) is smaller than required ({expected})"
        ));
    }
    if !cfg.exposure_bias.is_finite() {
        return Err("exposureBias must be a finite number".to_string());
    }
    if let Some(lut) = &cfg.lut {
        validate_lut_f32(&lut.data, lut.size)?;
        if !lut.amount.is_finite() {
            return Err("lutAmount must be a finite number".to_string());
        }
    }
    Ok(())
}

#[inline]
fn decode_u8_row(src_row: &[u8], channels: usize, x: usize, table: &[f64; 256]) -> [f64; 3] {
    let s = x * channels;
    [
        table[src_row[s] as usize],
        table[src_row[s + 1] as usize],
        table[src_row[s + 2] as usize],
    ]
}

#[inline]
fn decode_u16_le_row(src_row: &[u8], channels: usize, x: usize, baseline: f64) -> [f64; 3] {
    let s = x * channels * 2;
    let r = u16::from_le_bytes([src_row[s], src_row[s + 1]]) as f64;
    let g = u16::from_le_bytes([src_row[s + 2], src_row[s + 3]]) as f64;
    let b = u16::from_le_bytes([src_row[s + 4], src_row[s + 5]]) as f64;
    [
        (r / 65535.0) * baseline,
        (g / 65535.0) * baseline,
        (b / 65535.0) * baseline,
    ]
}

pub fn render_edit_rgb(src: &[u8], cfg: &RenderConfig) -> Result<Vec<u8>, String> {
    validate_render_input(src.len(), cfg)?;

    let width = cfg.width;
    let height = cfg.height;
    let channels = cfg.channels;
    let n = width * height;
    let prep = prepare(&cfg.params, cfg.linear, cfg.exposure_bias);
    let decode_table = if cfg.linear {
        None
    } else {
        Some(build_srgb_decode_table())
    };
    let row_src_bytes = width * channels * if cfg.linear { 2 } else { 1 };
    let src_used = &src[..row_src_bytes * height];

    let mut level: Option<Vec<i16>> = None;
    let mut clarity_blur: Option<Vec<i16>> = None;
    let mut sharpen_blur: Option<Vec<i16>> = None;

    if prep.uses_detail() {
        let mut lvl = vec![0_i16; n];
        lvl.par_chunks_exact_mut(width)
            .zip(src_used.par_chunks_exact(row_src_bytes))
            .for_each(|(lvl_row, src_row)| match &decode_table {
                Some(tbl) => {
                    for (x, cell) in lvl_row.iter_mut().enumerate().take(width) {
                        let px = decode_u8_row(src_row, channels, x, tbl);
                        *cell = quant_level(luminance(px[0], px[1], px[2]));
                    }
                }
                None => {
                    for (x, cell) in lvl_row.iter_mut().enumerate().take(width) {
                        let px = decode_u16_le_row(src_row, channels, x, prep.baseline);
                        *cell = quant_level(luminance(px[0], px[1], px[2]));
                    }
                }
            });

        let (clarity_sigma, sharpen_sigma) = detail_sigmas(width.min(height) as f64, 1.0);
        let mut scratch = vec![0_i16; n];

        let mut c_blur = lvl.clone();
        blur_plane_in_place(&mut c_blur, &mut scratch, width, height, clarity_sigma);
        clarity_blur = Some(c_blur);

        if prep.sharpen != 0.0 {
            let mut s_blur = lvl.clone();
            blur_plane_in_place(&mut s_blur, &mut scratch, width, height, sharpen_sigma);
            sharpen_blur = Some(s_blur);
        }

        level = Some(lvl);
    }

    let encoder = Encoder::new();
    let row_out_bytes = width * 3;
    let mut out = vec![0_u8; row_out_bytes * height];

    let lvl_ref = level.as_deref();
    let c_ref = clarity_blur.as_deref();
    let s_ref = sharpen_blur.as_deref();
    let lut_ref = cfg.lut.as_ref();

    out.par_chunks_exact_mut(row_out_bytes)
        .enumerate()
        .for_each(|(y, out_row)| {
            let src_row = &src_used[y * row_src_bytes..(y + 1) * row_src_bytes];
            let row_offset = y * width;

            for x in 0..width {
                let px = match &decode_table {
                    Some(tbl) => decode_u8_row(src_row, channels, x, tbl),
                    None => decode_u16_le_row(src_row, channels, x, prep.baseline),
                };

                let i = row_offset + x;
                let dc = match (lvl_ref, c_ref) {
                    (Some(l), Some(c)) => (l[i] as f64 - c[i] as f64) / LEVEL_SCALE,
                    _ => 0.0,
                };
                let ds = match (lvl_ref, s_ref) {
                    (Some(l), Some(s)) => (l[i] as f64 - s[i] as f64) / LEVEL_SCALE,
                    _ => 0.0,
                };

                let rgb = output_pixel(&prep, scene_pixel(&prep, px[0], px[1], px[2], dc, ds));
                let o = x * 3;
                if let Some(lut) = lut_ref {
                    let mut encoded = [
                        encoder.unrounded(rgb[0]),
                        encoder.unrounded(rgb[1]),
                        encoder.unrounded(rgb[2]),
                    ];
                    apply_lut_f32(&lut.data, lut.size, lut.amount, &mut encoded);
                    out_row[o] = js_round(clamp01(encoded[0]) * 255.0) as u8;
                    out_row[o + 1] = js_round(clamp01(encoded[1]) * 255.0) as u8;
                    out_row[o + 2] = js_round(clamp01(encoded[2]) * 255.0) as u8;
                } else {
                    out_row[o] = encoder.encode(rgb[0]);
                    out_row[o + 1] = encoder.encode(rgb[1]);
                    out_row[o + 2] = encoder.encode(rgb[2]);
                }
            }
        });

    Ok(out)
}
