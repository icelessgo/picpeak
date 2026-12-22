use fast_image_resize::images::{Image, ImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use crate::error::{CoreError, CoreResult};

use crate::decode::PixelBuffer;
use crate::types::{FitMode, ResolvedTier};

/// Integer crop window in source pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropWindow {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizePlan {
    pub crop: Option<CropWindow>,
    pub target_width: u32,
    pub target_height: u32,
}

/// Compute aspect-preserving target dimensions for `fit: 'inside'`.
/// Matches sharp's `resize(boxW, boxH, { fit: 'inside', withoutEnlargement })`.
pub fn compute_inside_dimensions(
    src_w: u32,
    src_h: u32,
    box_w: u32,
    box_h: u32,
    without_enlargement: bool,
) -> (u32, u32) {
    if src_w == 0 || src_h == 0 || box_w == 0 || box_h == 0 {
        return (src_w.max(1), src_h.max(1));
    }
    let scale_w = f64::from(box_w) / f64::from(src_w);
    let scale_h = f64::from(box_h) / f64::from(src_h);
    let mut scale = scale_w.min(scale_h);
    if without_enlargement && scale > 1.0 {
        scale = 1.0;
    }
    let out_w = (f64::from(src_w) * scale).round().max(1.0) as u32;
    let out_h = (f64::from(src_h) * scale).round().max(1.0) as u32;
    if without_enlargement {
        (out_w.min(src_w), out_h.min(src_h))
    } else {
        (out_w, out_h)
    }
}

/// Compute crop window and target dimensions for `fit: 'cover'`.
/// Matches PicPeak `focalCoverWindow` (`backend/src/utils/focalPoint.js`)
/// combined with sharp's `resize(boxW, boxH, { fit: 'cover', withoutEnlargement })`.
pub fn compute_cover_plan(
    src_w: u32,
    src_h: u32,
    box_w: u32,
    box_h: u32,
    without_enlargement: bool,
    focal_x: f64,
    focal_y: f64,
) -> ResizePlan {
    let fx = if focal_x.is_finite() {
        focal_x.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let fy = if focal_y.is_finite() {
        focal_y.clamp(0.0, 1.0)
    } else {
        0.5
    };

    let (win_w, win_h, target_w, target_h) = if without_enlargement && (box_w > src_w || box_h > src_h) {
        let tw = box_w.min(src_w).max(1);
        let th = box_h.min(src_h).max(1);
        (tw, th, tw, th)
    } else {
        let box_ratio = f64::from(box_w) / f64::from(box_h);
        let ww = ((f64::from(src_h) * box_ratio).round().max(1.0) as u32).min(src_w);
        let wh = ((f64::from(src_w) / box_ratio).round().max(1.0) as u32).min(src_h);
        (ww, wh, box_w.max(1), box_h.max(1))
    };

    let max_left = src_w.saturating_sub(win_w);
    let max_top = src_h.saturating_sub(win_h);
    let left = (f64::from(max_left) * fx).round().clamp(0.0, f64::from(max_left)) as u32;
    let top = (f64::from(max_top) * fy).round().clamp(0.0, f64::from(max_top)) as u32;

    let crop = if left == 0 && top == 0 && win_w == src_w && win_h == src_h {
        None
    } else {
        Some(CropWindow {
            left,
            top,
            width: win_w,
            height: win_h,
        })
    };

    ResizePlan {
        crop,
        target_width: target_w,
        target_height: target_h,
    }
}

pub fn plan_tier(src_w: u32, src_h: u32, tier: &ResolvedTier) -> ResizePlan {
    match tier.fit {
        FitMode::Inside => {
            let (tw, th) = compute_inside_dimensions(
                src_w,
                src_h,
                tier.width,
                tier.height,
                tier.without_enlargement,
            );
            ResizePlan {
                crop: None,
                target_width: tw,
                target_height: th,
            }
        }
        FitMode::Cover => compute_cover_plan(
            src_w,
            src_h,
            tier.width,
            tier.height,
            tier.without_enlargement,
            tier.focal_x,
            tier.focal_y,
        ),
    }
}

/// Crop-only extraction for exact 1:1 cover windows where no scaling is needed.
fn extract_crop_exact(src: &PixelBuffer, crop: CropWindow) -> CoreResult<PixelBuffer> {
    let ch = if src.is_rgba() { 4usize } else { 3usize };
    let sw = src.width() as usize;
    let cw = crop.width as usize;
    let ch_h = crop.height as usize;
    let left = crop.left as usize;
    let top = crop.top as usize;
    let src_bytes = src.as_bytes();
    let row_bytes = cw
        .checked_mul(ch)
        .ok_or_else(|| CoreError::Failed("Crop row size overflow".to_owned()))?;
    let total = row_bytes
        .checked_mul(ch_h)
        .ok_or_else(|| CoreError::Failed("Crop buffer size overflow".to_owned()))?;
    let mut out = vec![0u8; total];
    let src_stride = sw * ch;

    for y in 0..ch_h {
        let src_start = (top + y) * src_stride + left * ch;
        let src_end = src_start + row_bytes;
        let dst_start = y * row_bytes;
        let dst_end = dst_start + row_bytes;
        if src_end > src_bytes.len() || dst_end > out.len() {
            return Err(CoreError::Failed(
                "Crop bounds exceed source pixel buffer".to_owned(),
            ));
        }
        out[dst_start..dst_end].copy_from_slice(&src_bytes[src_start..src_end]);
    }

    if src.is_rgba() {
        Ok(PixelBuffer::Rgba {
            width: crop.width,
            height: crop.height,
            data: out,
        })
    } else {
        Ok(PixelBuffer::Rgb {
            width: crop.width,
            height: crop.height,
            data: out,
        })
    }
}

/// Resize a `PixelBuffer` using `fast_image_resize` SIMD kernels.
pub fn resize_buffer(
    resizer: &mut Resizer,
    src: &PixelBuffer,
    plan: ResizePlan,
) -> CoreResult<PixelBuffer> {
    let sw = src.width();
    let sh = src.height();

    // Fast path: exact dimensions, no crop -> clone buffer directly.
    if plan.crop.is_none() && plan.target_width == sw && plan.target_height == sh {
        return Ok(src.clone());
    }

    // Fast path: exact crop with 1:1 scale -> row memcpy.
    if let Some(crop) = plan.crop {
        if crop.width == plan.target_width && crop.height == plan.target_height {
            return extract_crop_exact(src, crop);
        }
    }

    let pixel_type = if src.is_rgba() {
        PixelType::U8x4
    } else {
        PixelType::U8x3
    };

    let src_view = ImageRef::new(sw, sh, src.as_bytes(), pixel_type)
        .map_err(|e| CoreError::Failed(format!("Invalid source image view for resize: {e}")))?;
    let mut dst_image = Image::new(plan.target_width, plan.target_height, pixel_type);

    let mut options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    if let Some(crop) = plan.crop {
        options = options.crop(
            f64::from(crop.left),
            f64::from(crop.top),
            f64::from(crop.width),
            f64::from(crop.height),
        );
    }

    resizer
        .resize(&src_view, &mut dst_image, &options)
        .map_err(|e| CoreError::Failed(format!("Image resize failed: {e}")))?;

    let data = dst_image.into_vec();
    if src.is_rgba() {
        Ok(PixelBuffer::Rgba {
            width: plan.target_width,
            height: plan.target_height,
            data,
        })
    } else {
        Ok(PixelBuffer::Rgb {
            width: plan.target_width,
            height: plan.target_height,
            data,
        })
    }
}

/// Resize an RGBA8 watermark logo to exact `(target_width, target_height)`.
pub fn resize_logo_rgba(
    resizer: &mut Resizer,
    src_w: u32,
    src_h: u32,
    src_rgba: &[u8],
    target_w: u32,
    target_h: u32,
) -> CoreResult<Vec<u8>> {
    if target_w == src_w && target_h == src_h {
        return Ok(src_rgba.to_vec());
    }
    let src_view = ImageRef::new(src_w, src_h, src_rgba, PixelType::U8x4)
        .map_err(|e| CoreError::Failed(format!("Invalid watermark logo image view: {e}")))?;
    let mut dst_image = Image::new(target_w, target_h, PixelType::U8x4);
    let options = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(true);

    resizer
        .resize(&src_view, &mut dst_image, &options)
        .map_err(|e| CoreError::Failed(format!("Watermark logo resize failed: {e}")))?;
    Ok(dst_image.into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inside_preserves_aspect_and_respects_without_enlargement() {
        assert_eq!(compute_inside_dimensions(4000, 2000, 600, 600, true), (600, 300));
        assert_eq!(compute_inside_dimensions(2000, 4000, 600, 600, true), (300, 600));
        assert_eq!(compute_inside_dimensions(200, 100, 600, 600, true), (200, 100));
        assert_eq!(compute_inside_dimensions(200, 100, 600, 600, false), (600, 300));
    }

    #[test]
    fn cover_matches_picpeak_focal_window() {
        // Center crop 4000x2000 into 300x300 -> square 2000x2000 at left=1000, top=0
        let center = compute_cover_plan(4000, 2000, 300, 300, true, 0.5, 0.5);
        assert_eq!(center.target_width, 300);
        assert_eq!(center.target_height, 300);
        assert_eq!(
            center.crop,
            Some(CropWindow {
                left: 1000,
                top: 0,
                width: 2000,
                height: 2000,
            })
        );

        // Right focal point -> left=2000
        let right = compute_cover_plan(4000, 2000, 300, 300, true, 1.0, 0.5);
        assert_eq!(right.crop.map(|c| c.left), Some(2000));

        // withoutEnlargement clamps box larger than source
        let small = compute_cover_plan(200, 100, 300, 300, true, 0.5, 0.5);
        assert_eq!(small.target_width, 200);
        assert_eq!(small.target_height, 100);
    }
}
