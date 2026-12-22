//! Pure-Rust port of Evan Wallace's ThumbHash encoder (`rgbaToThumbHash`)
//! matching `backend/src/services/thumbHash.js` byte-for-byte, plus a small
//! zero-dependency RFC 4648 base64 encoder and `fast_image_resize` helper.

use std::path::Path;

use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

use crate::decode::{decode_image, PixelBuffer};
use crate::error::{CoreError, CoreResult};
use crate::resize::compute_inside_dimensions;
use crate::types::{DEFAULT_MAX_DIMENSION, DEFAULT_MAX_PIXELS};

/// Maximum side length accepted by `rgbaToThumbHash`.
pub const MAX_SIDE: u32 = 100;

const BASE64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Matches JavaScript `Math.round(x)` for finite numbers (round half towards `+Infinity`,
/// including `-0.5 -> 0` and `0.5 - 2^-53 -> 0`).
#[inline]
fn js_round(x: f64) -> i32 {
    let floored = x.floor();
    let rounded = if x - floored >= 0.5 {
        floored + 1.0
    } else {
        floored
    };
    rounded as i32
}

fn encode_channel(
    channel: &[f64],
    w: usize,
    h: usize,
    nx: usize,
    ny: usize,
    fx_buf: &mut [f64],
) -> (f64, Vec<f64>, f64) {
    let mut dc = 0.0_f64;
    let mut scale = 0.0_f64;
    let mut ac = Vec::new();
    let w_f = w as f64;
    let h_f = h as f64;
    let area_f = (w * h) as f64;
    let pi_over_w = std::f64::consts::PI / w_f;
    let pi_over_h = std::f64::consts::PI / h_f;

    for cy in 0..ny {
        let mut cx = 0usize;
        while cx * ny < nx * (ny - cy) {
            let mut f = 0.0_f64;
            let cx_f = cx as f64;
            for (x, slot) in fx_buf.iter_mut().enumerate() {
                *slot = (pi_over_w * cx_f * (x as f64 + 0.5)).cos();
            }
            let cy_f = cy as f64;
            for y in 0..h {
                let fy = (pi_over_h * cy_f * (y as f64 + 0.5)).cos();
                let row = &channel[y * w..(y + 1) * w];
                for (val, &fx_val) in row.iter().zip(fx_buf.iter()) {
                    f += val * fx_val * fy;
                }
            }
            f /= area_f;
            if cx != 0 || cy != 0 {
                ac.push(f);
                scale = scale.max(f.abs());
            } else {
                dc = f;
            }
            cx += 1;
        }
    }

    if scale != 0.0 {
        for val in &mut ac {
            *val = 0.5 + 0.5 / scale * *val;
        }
    }

    (dc, ac, scale)
}

/// Encode an RGBA8 image (at most `100x100`, row-major, not premultiplied) into
/// raw ThumbHash bytes matching Evan Wallace's reference JS implementation.
pub fn rgba_to_thumb_hash(w: u32, h: u32, rgba: &[u8]) -> CoreResult<Vec<u8>> {
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(CoreError::InvalidArg(format!(
            "{w}x{h} doesn't fit in {MAX_SIDE}x{MAX_SIDE} (width and height must be 1..={MAX_SIDE})"
        )));
    }
    let w_usize = w as usize;
    let h_usize = h as usize;
    let pixel_count = w_usize
        .checked_mul(h_usize)
        .ok_or_else(|| CoreError::InvalidArg("Image dimensions overflow".to_owned()))?;
    let required_bytes = pixel_count
        .checked_mul(4)
        .ok_or_else(|| CoreError::InvalidArg("RGBA buffer size overflow".to_owned()))?;
    if rgba.len() < required_bytes {
        return Err(CoreError::InvalidArg(format!(
            "RGBA buffer too short for {w}x{h}: got {} bytes, expected at least {required_bytes}",
            rgba.len()
        )));
    }
    let pixels = &rgba[..required_bytes];

    // Average colour, weighted by alpha.
    let mut avg_r = 0.0_f64;
    let mut avg_g = 0.0_f64;
    let mut avg_b = 0.0_f64;
    let mut avg_a = 0.0_f64;
    for px in pixels.as_chunks::<4>().0 {
        let alpha = f64::from(px[3]) / 255.0;
        avg_r += alpha / 255.0 * f64::from(px[0]);
        avg_g += alpha / 255.0 * f64::from(px[1]);
        avg_b += alpha / 255.0 * f64::from(px[2]);
        avg_a += alpha;
    }
    if avg_a != 0.0 {
        avg_r /= avg_a;
        avg_g /= avg_a;
        avg_b /= avg_a;
    }

    let has_alpha = avg_a < pixel_count as f64;
    let l_limit = if has_alpha { 5.0_f64 } else { 7.0_f64 };
    let max_dim = w.max(h) as f64;
    let lx = js_round(l_limit * (w as f64) / max_dim).max(1);
    let ly = js_round(l_limit * (h as f64) / max_dim).max(1);

    let mut l = Vec::with_capacity(pixel_count);
    let mut p = Vec::with_capacity(pixel_count);
    let mut q = Vec::with_capacity(pixel_count);
    let mut a = if has_alpha {
        Vec::with_capacity(pixel_count)
    } else {
        Vec::new()
    };

    // RGBA to LPQA, composited over the average colour.
    for px in pixels.as_chunks::<4>().0 {
        let alpha = f64::from(px[3]) / 255.0;
        let r = avg_r * (1.0 - alpha) + alpha / 255.0 * f64::from(px[0]);
        let g = avg_g * (1.0 - alpha) + alpha / 255.0 * f64::from(px[1]);
        let b = avg_b * (1.0 - alpha) + alpha / 255.0 * f64::from(px[2]);
        l.push((r + g + b) / 3.0);
        p.push((r + g) / 2.0 - b);
        q.push(r - g);
        if has_alpha {
            a.push(alpha);
        }
    }

    let mut fx_buf = vec![0.0_f64; w_usize];
    let (l_dc, l_ac, l_scale) = encode_channel(
        &l,
        w_usize,
        h_usize,
        lx.max(3) as usize,
        ly.max(3) as usize,
        &mut fx_buf,
    );
    let (p_dc, p_ac, p_scale) = encode_channel(&p, w_usize, h_usize, 3, 3, &mut fx_buf);
    let (q_dc, q_ac, q_scale) = encode_channel(&q, w_usize, h_usize, 3, 3, &mut fx_buf);
    let (a_dc, a_ac, a_scale) = if has_alpha {
        encode_channel(&a, w_usize, h_usize, 5, 5, &mut fx_buf)
    } else {
        (0.0, Vec::new(), 0.0)
    };

    // The constants.
    let is_landscape = w > h;
    let header24 = js_round(63.0 * l_dc)
        | (js_round(31.5 + 31.5 * p_dc) << 6)
        | (js_round(31.5 + 31.5 * q_dc) << 12)
        | (js_round(31.0 * l_scale) << 18)
        | (i32::from(has_alpha) << 23);
    let header16 = (if is_landscape { ly } else { lx })
        | (js_round(63.0 * p_scale) << 3)
        | (js_round(63.0 * q_scale) << 9)
        | (i32::from(is_landscape) << 15);

    let ac_start = if has_alpha { 6usize } else { 5usize };
    let total_ac = l_ac.len() + p_ac.len() + q_ac.len() + a_ac.len();
    let mut hash = vec![0u8; ac_start + total_ac.div_ceil(2)];

    hash[0] = (header24 & 255) as u8;
    hash[1] = ((header24 >> 8) & 255) as u8;
    hash[2] = ((header24 >> 16) & 255) as u8;
    hash[3] = (header16 & 255) as u8;
    hash[4] = ((header16 >> 8) & 255) as u8;
    if has_alpha {
        hash[5] = (js_round(15.0 * a_dc) | (js_round(15.0 * a_scale) << 4)) as u8;
    }

    // The varying terms, four bits each.
    let mut ac_index = 0usize;
    let groups: [&[f64]; 4] = [&l_ac, &p_ac, &q_ac, &a_ac];
    for group in groups {
        for &f in group {
            let nibble = js_round(15.0 * f).clamp(0, 15) as u8;
            let shift = (ac_index & 1) << 2;
            hash[ac_start + (ac_index >> 1)] |= nibble << shift;
            ac_index += 1;
        }
    }

    Ok(hash)
}

/// Standard RFC 4648 base64 encoder with `=` padding (zero extra crate deps).
pub fn encode_base64(input: &[u8]) -> String {
    if input.is_empty() {
        return String::new();
    }
    let out_len = input.len().div_ceil(3) * 4;
    let mut out = Vec::with_capacity(out_len);

    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(BASE64_TABLE[((triple >> 18) & 0x3f) as usize]);
        out.push(BASE64_TABLE[((triple >> 12) & 0x3f) as usize]);
        if chunk.len() > 1 {
            out.push(BASE64_TABLE[((triple >> 6) & 0x3f) as usize]);
        } else {
            out.push(b'=');
        }
        if chunk.len() > 2 {
            out.push(BASE64_TABLE[(triple & 0x3f) as usize]);
        } else {
            out.push(b'=');
        }
    }

    // SAFETY-free: every byte pushed is strictly ASCII from BASE64_TABLE or b'='.
    String::from_utf8(out).unwrap_or_default()
}

fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let pixel_count = rgb.len() / 3;
    let mut rgba = Vec::with_capacity(pixel_count * 4);
    for px in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    rgba
}

/// Downscale an already-decoded oriented `PixelBuffer` to `<= 100x100`
/// (`fit: 'inside', withoutEnlargement: true`) using `fast_image_resize` and
/// return its base64-encoded ThumbHash.
pub fn compute_thumbhash_from_image(
    src: &PixelBuffer,
    resizer: &mut Resizer,
) -> CoreResult<String> {
    let sw = src.width();
    let sh = src.height();
    let (tw, th) = compute_inside_dimensions(sw, sh, MAX_SIDE, MAX_SIDE, true);

    let hash = if sw == tw && sh == th {
        if src.is_rgba() {
            rgba_to_thumb_hash(tw, th, src.as_bytes())?
        } else {
            let rgba = rgb_to_rgba(src.as_bytes());
            rgba_to_thumb_hash(tw, th, &rgba)?
        }
    } else if src.is_rgba() {
        let src_view = ImageRef::new(sw, sh, src.as_bytes(), PixelType::U8x4)
            .map_err(|e| CoreError::Failed(format!("Invalid source image for ThumbHash: {e}")))?;
        let mut dst = Image::new(tw, th, PixelType::U8x4);
        let opts = ResizeOptions::new()
            .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
            .use_alpha(true);
        resizer
            .resize(&src_view, &mut dst, &opts)
            .map_err(|e| CoreError::Failed(format!("ThumbHash downscale failed: {e}")))?;
        rgba_to_thumb_hash(tw, th, dst.buffer())?
    } else {
        let src_view = ImageRef::new(sw, sh, src.as_bytes(), PixelType::U8x3)
            .map_err(|e| CoreError::Failed(format!("Invalid source image for ThumbHash: {e}")))?;
        let mut dst = Image::new(tw, th, PixelType::U8x3);
        let opts =
            ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
        resizer
            .resize(&src_view, &mut dst, &opts)
            .map_err(|e| CoreError::Failed(format!("ThumbHash downscale failed: {e}")))?;
        let rgba = rgb_to_rgba(dst.buffer());
        rgba_to_thumb_hash(tw, th, &rgba)?
    };

    Ok(encode_base64(&hash))
}

/// Decode an image buffer, downscale to `<= 100x100`, and return its base64
/// ThumbHash — or `None` on empty, corrupt, or unsupported input (never panics).
pub fn compute_thumbhash_from_bytes_opt(bytes: &[u8]) -> Option<String> {
    if bytes.is_empty() {
        return None;
    }
    let decoded = decode_image(bytes, DEFAULT_MAX_PIXELS, DEFAULT_MAX_DIMENSION).ok()?;
    let mut resizer = Resizer::new();
    compute_thumbhash_from_image(&decoded.buffer, &mut resizer).ok()
}

/// Read an image file from disk and return its base64 ThumbHash — or `None` on
/// missing, unreadable, corrupt, or unsupported input (never panics).
pub fn compute_thumbhash_from_file_opt(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    compute_thumbhash_from_bytes_opt(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::encode_bytes;
    use crate::types::ImageFormat;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(encode_base64(b""), "");
        assert_eq!(encode_base64(b"f"), "Zg==");
        assert_eq!(encode_base64(b"fo"), "Zm8=");
        assert_eq!(encode_base64(b"foo"), "Zm9v");
        assert_eq!(encode_base64(b"foob"), "Zm9vYg==");
        assert_eq!(encode_base64(b"fooba"), "Zm9vYmE=");
        assert_eq!(encode_base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn validates_dimensions_and_buffer_length() {
        assert!(rgba_to_thumb_hash(0, 10, &[]).is_err());
        assert!(rgba_to_thumb_hash(10, 0, &[]).is_err());
        assert!(rgba_to_thumb_hash(101, 10, &vec![0u8; 101 * 10 * 4]).is_err());
        assert!(rgba_to_thumb_hash(10, 101, &vec![0u8; 10 * 101 * 4]).is_err());
        assert!(rgba_to_thumb_hash(2, 2, &[0u8; 15]).is_err());
        assert!(rgba_to_thumb_hash(2, 2, &[0u8; 16]).is_ok());
    }

    #[test]
    fn handles_edge_shapes_and_alpha_modes() {
        // 1x1 solid opaque
        let h1 = rgba_to_thumb_hash(1, 1, &[120, 80, 200, 255]);
        assert!(h1.is_ok());
        assert!(h1.as_ref().is_ok_and(|b| b.len() >= 5));

        // 1x1 fully transparent
        let h_zero = rgba_to_thumb_hash(1, 1, &[255, 0, 0, 0]);
        assert!(h_zero.is_ok());
        assert_eq!(h_zero.as_ref().ok().map(|b| (b[2] >> 7) & 1), Some(1));

        // 100x1 landscape and 1x100 portrait
        let strip = vec![180u8; 100 * 4];
        let h_land = rgba_to_thumb_hash(100, 1, &strip);
        let h_port = rgba_to_thumb_hash(1, 100, &strip);
        assert!(h_land.is_ok());
        assert!(h_port.is_ok());
        assert_eq!(h_land.as_ref().ok().map(|b| (b[4] >> 7) & 1), Some(1));
        assert_eq!(h_port.as_ref().ok().map(|b| (b[4] >> 7) & 1), Some(0));

        // Mixed alpha
        let mut mixed = vec![0u8; 4 * 4 * 4];
        for (i, px) in mixed.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            px[0] = (i * 15) as u8;
            px[1] = 100;
            px[2] = (255 - i * 15) as u8;
            px[3] = if i % 2 == 0 { 255 } else { 80 };
        }
        assert!(rgba_to_thumb_hash(4, 4, &mixed).is_ok());
    }

    #[test]
    fn js_round_matches_ecmascript_semantics() {
        assert_eq!(js_round(0.0), 0);
        assert_eq!(js_round(0.5), 1);
        assert_eq!(js_round(2.5), 3);
        assert_eq!(js_round(-0.5), 0);
        assert_eq!(js_round(0.499_999_999_999_999_94), 0);
    }

    #[test]
    fn computes_thumbhash_from_large_encoded_jpeg() {
        let mut rgb = Vec::with_capacity(400 * 300 * 3);
        for y in 0..300u32 {
            for x in 0..400u32 {
                rgb.push(((x * 255) / 400) as u8);
                rgb.push(((y * 255) / 300) as u8);
                rgb.push(128);
            }
        }
        let buf = PixelBuffer::Rgb {
            width: 400,
            height: 300,
            data: rgb,
        };
        let encoded = encode_bytes(&buf, ImageFormat::Jpeg, 85).unwrap_or_default();
        assert!(!encoded.is_empty());
        let hash = compute_thumbhash_from_bytes_opt(&encoded);
        assert!(hash.as_ref().is_some_and(|s| !s.is_empty()));
        assert!(compute_thumbhash_from_bytes_opt(&[]).is_none());
        assert!(compute_thumbhash_from_bytes_opt(b"not an image").is_none());
    }
}
