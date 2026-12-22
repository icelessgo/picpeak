use std::collections::HashMap;

use fast_image_resize::Resizer;
use crate::error::CoreResult;

use crate::decode::PixelBuffer;
use crate::resize::resize_logo_rgba;
use crate::types::{WatermarkPosition, WATERMARK_PADDING};

/// Decoded RGBA8 watermark logo cached across all tiers in a single pipeline run.
pub struct LoadedLogo {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    cache: HashMap<(u32, u32), Vec<u8>>,
}

impl LoadedLogo {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba,
            cache: HashMap::new(),
        }
    }

    fn get_or_resize(&mut self, resizer: &mut Resizer, tw: u32, th: u32) -> CoreResult<&[u8]> {
        let key = (tw, th);
        if !self.cache.contains_key(&key) {
            let resized = resize_logo_rgba(resizer, self.width, self.height, &self.rgba, tw, th)?;
            self.cache.insert(key, resized);
        }
        // Key was just confirmed present or inserted above.
        Ok(self.cache.get(&key).map(Vec::as_slice).unwrap_or(&[]))
    }
}

/// Exact coordinate calculation matching `watermarkService.getPositionCoordinates`.
pub fn get_position_coordinates(
    image_width: u32,
    image_height: u32,
    watermark_width: u32,
    watermark_height: u32,
    position: WatermarkPosition,
) -> (u32, u32) {
    let iw = i64::from(image_width);
    let ih = i64::from(image_height);
    let ww = i64::from(watermark_width);
    let wh = i64::from(watermark_height);
    let p = WATERMARK_PADDING;

    let (left, top) = match position {
        WatermarkPosition::TopLeft => (p, p),
        WatermarkPosition::TopRight => (iw - ww - p, p),
        WatermarkPosition::BottomLeft => (p, ih - wh - p),
        WatermarkPosition::BottomRight => (iw - ww - p, ih - wh - p),
        WatermarkPosition::Center => ((iw - ww).div_euclid(2), (ih - wh).div_euclid(2)),
    };

    (left.max(0) as u32, top.max(0) as u32)
}

/// Compute target watermark dimensions matching `watermarkService.applyWatermark`.
pub fn compute_logo_target_size(
    image_width: u32,
    logo_width: u32,
    logo_height: u32,
    size_percent: u32,
) -> Option<(u32, u32)> {
    if image_width == 0 || logo_width == 0 || logo_height == 0 || size_percent == 0 {
        return None;
    }
    let scale = f64::from(size_percent) / 100.0;
    let target_width = (f64::from(image_width) * scale).floor();
    if target_width < 1.0 {
        return None;
    }
    let target_height = (f64::from(logo_height) * (target_width / f64::from(logo_width))).floor();
    if target_height < 1.0 {
        return None;
    }
    Some((target_width as u32, target_height as u32))
}

/// Composite a logo watermark in-place onto `target` using `dest-in` opacity
/// followed by Porter-Duff `source-over`, strictly clipped to image bounds.
pub fn apply_logo_watermark(
    target: &mut PixelBuffer,
    logo: &mut LoadedLogo,
    resizer: &mut Resizer,
    position: WatermarkPosition,
    opacity_percent: u32,
    size_percent: u32,
) -> CoreResult<()> {
    if opacity_percent == 0 {
        return Ok(());
    }
    let img_w = target.width();
    let img_h = target.height();
    let Some((wm_w, wm_h)) =
        compute_logo_target_size(img_w, logo.width, logo.height, size_percent)
    else {
        return Ok(());
    };

    let (left, top) = get_position_coordinates(img_w, img_h, wm_w, wm_h, position);
    if left >= img_w || top >= img_h {
        return Ok(());
    }

    let wm_bytes = logo.get_or_resize(resizer, wm_w, wm_h)?;
    let expected = (wm_w as usize)
        .saturating_mul(wm_h as usize)
        .saturating_mul(4);
    if wm_bytes.len() < expected {
        return Ok(());
    }

    let alpha_mul = (255.0 * (f64::from(opacity_percent.min(100)) / 100.0)).floor() as u32;
    if alpha_mul == 0 {
        return Ok(());
    }

    let draw_w = wm_w.min(img_w - left) as usize;
    let draw_h = wm_h.min(img_h - top) as usize;
    let img_wu = img_w as usize;
    let wm_wu = wm_w as usize;
    let left_u = left as usize;
    let top_u = top as usize;

    match target {
        PixelBuffer::Rgb { data, .. } => {
            for y in 0..draw_h {
                let wm_row = &wm_bytes[y * wm_wu * 4..(y * wm_wu + draw_w) * 4];
                let dst_start = ((top_u + y) * img_wu + left_u) * 3;
                let dst_row = &mut data[dst_start..dst_start + draw_w * 3];

                for x in 0..draw_w {
                    let s = x * 4;
                    let sa = (u32::from(wm_row[s + 3]) * alpha_mul + 127) / 255;
                    if sa == 0 {
                        continue;
                    }
                    let d = x * 3;
                    if sa == 255 {
                        dst_row[d] = wm_row[s];
                        dst_row[d + 1] = wm_row[s + 1];
                        dst_row[d + 2] = wm_row[s + 2];
                    } else {
                        let inv_a = 255 - sa;
                        dst_row[d] = ((u32::from(wm_row[s]) * sa
                            + u32::from(dst_row[d]) * inv_a
                            + 127)
                            / 255) as u8;
                        dst_row[d + 1] = ((u32::from(wm_row[s + 1]) * sa
                            + u32::from(dst_row[d + 1]) * inv_a
                            + 127)
                            / 255) as u8;
                        dst_row[d + 2] = ((u32::from(wm_row[s + 2]) * sa
                            + u32::from(dst_row[d + 2]) * inv_a
                            + 127)
                            / 255) as u8;
                    }
                }
            }
        }
        PixelBuffer::Rgba { data, .. } => {
            for y in 0..draw_h {
                let wm_row = &wm_bytes[y * wm_wu * 4..(y * wm_wu + draw_w) * 4];
                let dst_start = ((top_u + y) * img_wu + left_u) * 4;
                let dst_row = &mut data[dst_start..dst_start + draw_w * 4];

                for x in 0..draw_w {
                    let s = x * 4;
                    let sa = (u32::from(wm_row[s + 3]) * alpha_mul + 127) / 255;
                    if sa == 0 {
                        continue;
                    }
                    let d = x * 4;
                    if sa == 255 {
                        dst_row[d] = wm_row[s];
                        dst_row[d + 1] = wm_row[s + 1];
                        dst_row[d + 2] = wm_row[s + 2];
                        dst_row[d + 3] = 255;
                    } else {
                        let da = u32::from(dst_row[d + 3]);
                        let inv_a = 255 - sa;
                        let da_term = (da * inv_a + 127) / 255;
                        let out_a = sa + da_term;
                        if out_a == 0 {
                            continue;
                        }
                        let half = out_a / 2;
                        dst_row[d] =
                            ((u32::from(wm_row[s]) * sa + u32::from(dst_row[d]) * da_term + half)
                                / out_a) as u8;
                        dst_row[d + 1] = ((u32::from(wm_row[s + 1]) * sa
                            + u32::from(dst_row[d + 1]) * da_term
                            + half)
                            / out_a) as u8;
                        dst_row[d + 2] = ((u32::from(wm_row[s + 2]) * sa
                            + u32::from(dst_row[d + 2]) * da_term
                            + half)
                            / out_a) as u8;
                        dst_row[d + 3] = out_a.min(255) as u8;
                    }
                }
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn position_coordinates_match_watermark_service() {
        assert_eq!(
            get_position_coordinates(1000, 800, 150, 50, WatermarkPosition::TopLeft),
            (20, 20)
        );
        assert_eq!(
            get_position_coordinates(1000, 800, 150, 50, WatermarkPosition::TopRight),
            (830, 20)
        );
        assert_eq!(
            get_position_coordinates(1000, 800, 150, 50, WatermarkPosition::BottomLeft),
            (20, 730)
        );
        assert_eq!(
            get_position_coordinates(1000, 800, 150, 50, WatermarkPosition::BottomRight),
            (830, 730)
        );
        assert_eq!(
            get_position_coordinates(1000, 800, 150, 50, WatermarkPosition::Center),
            (425, 375)
        );
        // Oversized watermark clamps to (0, 0) without underflow/panic.
        assert_eq!(
            get_position_coordinates(100, 100, 300, 300, WatermarkPosition::BottomRight),
            (0, 0)
        );
        assert_eq!(
            get_position_coordinates(100, 100, 300, 300, WatermarkPosition::Center),
            (0, 0)
        );
    }

    #[test]
    fn target_size_math_matches_watermark_service() {
        assert_eq!(compute_logo_target_size(1000, 400, 200, 15), Some((150, 75)));
        assert_eq!(compute_logo_target_size(10, 400, 200, 5), None);
    }

    #[test]
    fn composite_clips_safely_when_logo_exceeds_image() {
        let mut target = PixelBuffer::Rgb {
            width: 10,
            height: 10,
            data: vec![0u8; 10 * 10 * 3],
        };
        let mut logo = LoadedLogo::new(100, 100, vec![255u8; 100 * 100 * 4]);
        let mut resizer = Resizer::new();
        assert!(apply_logo_watermark(
            &mut target,
            &mut logo,
            &mut resizer,
            WatermarkPosition::BottomRight,
            100,
            100,
        )
        .is_ok());
        // With padding=20 on a 10x10 canvas, bottom-right clamps to (0,0) and covers canvas.
        assert_eq!(target.as_bytes()[0], 255);
    }
}
