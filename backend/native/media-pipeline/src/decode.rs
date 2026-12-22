use std::io::Cursor;

use image::{DynamicImage, ImageFormat as ImgFmt, ImageReader, Limits};
use crate::error::{CoreError, CoreResult};
use zune_core::bytestream::ZCursor;
use zune_core::colorspace::ColorSpace;
use zune_core::options::DecoderOptions;
use zune_jpeg::JpegDecoder;

use crate::exif::{detect_format, read_exif_orientation};
use crate::types::ImageFormat;

/// In-memory decoded pixel buffer keeping RGB8 (3 bytes/px) for opaque sources
/// to save 25% memory and skip alpha stripping during JPEG encoding.
#[derive(Debug, Clone)]
pub enum PixelBuffer {
    Rgb {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
    Rgba {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
}

impl PixelBuffer {
    pub fn width(&self) -> u32 {
        match self {
            PixelBuffer::Rgb { width, .. } | PixelBuffer::Rgba { width, .. } => *width,
        }
    }

    pub fn height(&self) -> u32 {
        match self {
            PixelBuffer::Rgb { height, .. } | PixelBuffer::Rgba { height, .. } => *height,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        match self {
            PixelBuffer::Rgb { data, .. } | PixelBuffer::Rgba { data, .. } => data,
        }
    }

    pub fn is_rgba(&self) -> bool {
        matches!(self, PixelBuffer::Rgba { .. })
    }

    pub fn into_rgba(self) -> (u32, u32, Vec<u8>) {
        match self {
            PixelBuffer::Rgba {
                width,
                height,
                data,
            } => (width, height, data),
            PixelBuffer::Rgb {
                width,
                height,
                data,
            } => {
                let pixel_count = (width as usize).saturating_mul(height as usize);
                let mut rgba = Vec::with_capacity(pixel_count.saturating_mul(4));
                for px in data.as_chunks::<3>().0 {
                    rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
                }
                (width, height, rgba)
            }
        }
    }

    /// Convert to RGB8, premultiplying alpha against black `(0, 0, 0)` (matching
    /// sharp/libvips default when encoding RGBA input to JPEG).
    pub fn to_rgb_bytes(&self) -> Vec<u8> {
        match self {
            PixelBuffer::Rgb { data, .. } => data.clone(),
            PixelBuffer::Rgba {
                width,
                height,
                data,
            } => {
                let pixel_count = (*width as usize).saturating_mul(*height as usize);
                let mut rgb = Vec::with_capacity(pixel_count.saturating_mul(3));
                for px in data.as_chunks::<4>().0 {
                    let a = u32::from(px[3]);
                    if a == 255 {
                        rgb.extend_from_slice(&[px[0], px[1], px[2]]);
                    } else if a == 0 {
                        rgb.extend_from_slice(&[0, 0, 0]);
                    } else {
                        rgb.push(((u32::from(px[0]) * a + 127) / 255) as u8);
                        rgb.push(((u32::from(px[1]) * a + 127) / 255) as u8);
                        rgb.push(((u32::from(px[2]) * a + 127) / 255) as u8);
                    }
                }
                rgb
            }
        }
    }
}

pub struct DecodedImage {
    pub buffer: PixelBuffer,
    pub format: ImageFormat,
}

pub fn validate_dimensions(
    width: u32,
    height: u32,
    max_pixels: u64,
    max_dimension: u32,
) -> CoreResult<()> {
    if width == 0 || height == 0 {
        return Err(CoreError::Failed(format!(
            "Invalid image dimensions: {width}x{height}"
        )));
    }
    if width > max_dimension || height > max_dimension {
        return Err(CoreError::Failed(format!(
            "Image dimensions {width}x{height} exceed safe axis limit of {max_dimension}px"
        )));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| {
            CoreError::Failed(format!(
                "Image dimensions overflow pixel count: {width}x{height}"
            ))
        })?;
    if pixels > max_pixels {
        return Err(CoreError::Failed(format!(
            "Image pixel count {pixels} ({width}x{height}) exceeds limit of {max_pixels}"
        )));
    }
    Ok(())
}

/// Decode source image bytes once, enforcing the decompression-bomb guard
/// BEFORE full pixel decode, and applying EXIF orientation (`0x0112`) once.
pub fn decode_image(bytes: &[u8], max_pixels: u64, max_dimension: u32) -> CoreResult<DecodedImage> {
    if bytes.is_empty() {
        return Err(CoreError::InvalidArg("Image input buffer is empty".to_owned()));
    }

    let format = detect_format(bytes).ok_or_else(|| {
        CoreError::Failed(
            "Unsupported or unrecognized image format; expected JPEG, PNG, or WebP".to_owned(),
        )
    })?;

    let orientation = read_exif_orientation(bytes, format);

    let buffer = match format {
        ImageFormat::Jpeg => decode_jpeg(bytes, max_pixels, max_dimension)?,
        ImageFormat::Png => decode_with_image_crate(bytes, ImgFmt::Png, max_pixels, max_dimension)?,
        ImageFormat::Webp => {
            decode_with_image_crate(bytes, ImgFmt::WebP, max_pixels, max_dimension)?
        }
    };

    let oriented = apply_orientation(buffer, orientation)?;
    Ok(DecodedImage {
        buffer: oriented,
        format,
    })
}

/// Decode a watermark logo image as RGBA8 (with EXIF orientation applied).
pub fn decode_logo_rgba(
    bytes: &[u8],
    max_pixels: u64,
    max_dimension: u32,
) -> CoreResult<(u32, u32, Vec<u8>)> {
    let decoded = decode_image(bytes, max_pixels, max_dimension)?;
    Ok(decoded.buffer.into_rgba())
}

fn decode_jpeg(bytes: &[u8], max_pixels: u64, max_dimension: u32) -> CoreResult<PixelBuffer> {
    let opts = DecoderOptions::default()
        .set_max_width(max_dimension as usize)
        .set_max_height(max_dimension as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGB);

    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    match decoder.decode_headers() {
        Ok(()) => {
            let info = decoder.info().ok_or_else(|| {
                CoreError::Failed("JPEG header decoded without image info".to_owned())
            })?;
            let w = u32::from(info.width);
            let h = u32::from(info.height);
            validate_dimensions(w, h, max_pixels, max_dimension)?;

            match decoder.decode() {
                Ok(data) => {
                    let expected = (w as usize)
                        .checked_mul(h as usize)
                        .and_then(|n| n.checked_mul(3))
                        .ok_or_else(|| CoreError::Failed("JPEG buffer size overflow".to_owned()))?;
                    if data.len() == expected {
                        return Ok(PixelBuffer::Rgb {
                            width: w,
                            height: h,
                            data,
                        });
                    }
                    // Unexpected channel layout; fall back to `image` crate.
                }
                Err(_) => {
                    // Fall back to `image` crate for exotic JPEGs (e.g., CMYK/non-standard).
                }
            }
        }
        Err(err) => {
            // If `zune-jpeg` rejected because dimensions exceeded limit, surface immediately.
            let msg = format!("{err}");
            if msg.contains("width") || msg.contains("height") || msg.contains("large") {
                return Err(CoreError::Failed(format!(
                    "JPEG rejected by dimension guard: {msg}"
                )));
            }
        }
    }

    decode_with_image_crate(bytes, ImgFmt::Jpeg, max_pixels, max_dimension)
}

fn decode_with_image_crate(
    bytes: &[u8],
    fmt: ImgFmt,
    max_pixels: u64,
    max_dimension: u32,
) -> CoreResult<PixelBuffer> {
    let mut limits = Limits::default();
    limits.max_image_width = Some(max_dimension);
    limits.max_image_height = Some(max_dimension);
    // Allow 4 bytes/pixel + small headroom for decoder workspace.
    limits.max_alloc = max_pixels.checked_mul(8);

    // Header-only check before full decode.
    let mut header_reader = ImageReader::with_format(Cursor::new(bytes), fmt);
    header_reader.limits(limits.clone());
    let (w, h) = header_reader
        .into_dimensions()
        .map_err(|e| CoreError::Failed(format!("Failed to read image dimensions: {e}")))?;
    validate_dimensions(w, h, max_pixels, max_dimension)?;

    let mut reader = ImageReader::with_format(Cursor::new(bytes), fmt);
    reader.limits(limits);
    let img = reader
        .decode()
        .map_err(|e| CoreError::Failed(format!("Failed to decode image: {e}")))?;

    Ok(dynamic_image_to_buffer(img))
}

fn dynamic_image_to_buffer(img: DynamicImage) -> PixelBuffer {
    let has_alpha = matches!(
        img,
        DynamicImage::ImageLumaA8(_)
            | DynamicImage::ImageRgba8(_)
            | DynamicImage::ImageLumaA16(_)
            | DynamicImage::ImageRgba16(_)
            | DynamicImage::ImageRgba32F(_)
    );
    if has_alpha {
        let rgba = img.into_rgba8();
        let (width, height) = rgba.dimensions();
        PixelBuffer::Rgba {
            width,
            height,
            data: rgba.into_raw(),
        }
    } else {
        let rgb = img.into_rgb8();
        let (width, height) = rgb.dimensions();
        PixelBuffer::Rgb {
            width,
            height,
            data: rgb.into_raw(),
        }
    }
}

/// Apply EXIF orientation tag `0x0112` (1..=8) to pixel buffer once.
///
/// Mapping (EXIF 2.32 spec):
/// - 1: normal (no-op)
/// - 2: flip horizontal
/// - 3: rotate 180°
/// - 4: flip vertical
/// - 5: transpose (flipH + rotate 270° CW / mirror across main diagonal)
/// - 6: rotate 90° CW
/// - 7: transverse (flipH + rotate 90° CW / mirror across anti-diagonal)
/// - 8: rotate 270° CW (90° CCW)
pub fn apply_orientation(buffer: PixelBuffer, orientation: u8) -> CoreResult<PixelBuffer> {
    if orientation <= 1 || orientation > 8 {
        return Ok(buffer);
    }

    match buffer {
        PixelBuffer::Rgb {
            width,
            height,
            data,
        } => {
            let (nw, nh, out) = transform_pixels::<3>(&data, width, height, orientation)?;
            Ok(PixelBuffer::Rgb {
                width: nw,
                height: nh,
                data: out,
            })
        }
        PixelBuffer::Rgba {
            width,
            height,
            data,
        } => {
            let (nw, nh, out) = transform_pixels::<4>(&data, width, height, orientation)?;
            Ok(PixelBuffer::Rgba {
                width: nw,
                height: nh,
                data: out,
            })
        }
    }
}

fn transform_pixels<const CH: usize>(
    src: &[u8],
    w: u32,
    h: u32,
    orientation: u8,
) -> CoreResult<(u32, u32, Vec<u8>)> {
    let wu = w as usize;
    let hu = h as usize;
    let expected = wu
        .checked_mul(hu)
        .and_then(|n| n.checked_mul(CH))
        .ok_or_else(|| CoreError::Failed("Orientation buffer overflow".to_owned()))?;
    if src.len() < expected {
        return Err(CoreError::Failed(
            "Source pixel buffer shorter than expected dimensions".to_owned(),
        ));
    }

    let (nw, nh) = match orientation {
        5..=8 => (h, w),
        _ => (w, h),
    };
    let mut dst = vec![0u8; expected];

    let row_stride = wu * CH;
    let dst_row_stride = (nw as usize) * CH;

    match orientation {
        2 => {
            // Flip horizontal: (x, y) -> (w - 1 - x, y)
            for y in 0..hu {
                let srow = &src[y * row_stride..(y + 1) * row_stride];
                let drow = &mut dst[y * dst_row_stride..(y + 1) * dst_row_stride];
                for x in 0..wu {
                    let s = x * CH;
                    let d = (wu - 1 - x) * CH;
                    drow[d..d + CH].copy_from_slice(&srow[s..s + CH]);
                }
            }
        }
        3 => {
            // Rotate 180°: (x, y) -> (w - 1 - x, h - 1 - y)
            for y in 0..hu {
                let srow = &src[y * row_stride..(y + 1) * row_stride];
                let dy = hu - 1 - y;
                let drow = &mut dst[dy * dst_row_stride..(dy + 1) * dst_row_stride];
                for x in 0..wu {
                    let s = x * CH;
                    let d = (wu - 1 - x) * CH;
                    drow[d..d + CH].copy_from_slice(&srow[s..s + CH]);
                }
            }
        }
        4 => {
            // Flip vertical: (x, y) -> (x, h - 1 - y)
            for y in 0..hu {
                let srow = &src[y * row_stride..(y + 1) * row_stride];
                let dy = hu - 1 - y;
                let drow = &mut dst[dy * dst_row_stride..(dy + 1) * dst_row_stride];
                drow.copy_from_slice(srow);
            }
        }
        5 => {
            // Transpose: (x, y) -> (y, x)
            for y in 0..hu {
                let srow = &src[y * row_stride..(y + 1) * row_stride];
                for x in 0..wu {
                    let s = x * CH;
                    let d = x * dst_row_stride + y * CH;
                    dst[d..d + CH].copy_from_slice(&srow[s..s + CH]);
                }
            }
        }
        6 => {
            // Rotate 90° CW: (x, y) -> (h - 1 - y, x)
            for y in 0..hu {
                let srow = &src[y * row_stride..(y + 1) * row_stride];
                let dx = hu - 1 - y;
                for x in 0..wu {
                    let s = x * CH;
                    let d = x * dst_row_stride + dx * CH;
                    dst[d..d + CH].copy_from_slice(&srow[s..s + CH]);
                }
            }
        }
        7 => {
            // Transverse: (x, y) -> (h - 1 - y, w - 1 - x)
            for y in 0..hu {
                let srow = &src[y * row_stride..(y + 1) * row_stride];
                let dx = hu - 1 - y;
                for x in 0..wu {
                    let s = x * CH;
                    let dy = wu - 1 - x;
                    let d = dy * dst_row_stride + dx * CH;
                    dst[d..d + CH].copy_from_slice(&srow[s..s + CH]);
                }
            }
        }
        8 => {
            // Rotate 270° CW (90° CCW): (x, y) -> (y, w - 1 - x)
            for y in 0..hu {
                let srow = &src[y * row_stride..(y + 1) * row_stride];
                for x in 0..wu {
                    let s = x * CH;
                    let dy = wu - 1 - x;
                    let d = dy * dst_row_stride + y * CH;
                    dst[d..d + CH].copy_from_slice(&srow[s..s + CH]);
                }
            }
        }
        _ => return Ok((w, h, src[..expected].to_vec())),
    }

    Ok((nw, nh, dst))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_2x3_rgb() -> PixelBuffer {
        // Row 0: [1,0,0] [2,0,0]
        // Row 1: [3,0,0] [4,0,0]
        // Row 2: [5,0,0] [6,0,0]
        PixelBuffer::Rgb {
            width: 2,
            height: 3,
            data: vec![
                1, 0, 0, 2, 0, 0,
                3, 0, 0, 4, 0, 0,
                5, 0, 0, 6, 0, 0,
            ],
        }
    }

    fn red_channel(buf: &PixelBuffer) -> Vec<u8> {
        buf.as_bytes().as_chunks::<3>().0.iter().map(|p| p[0]).collect()
    }

    #[test]
    fn orientation_transforms_match_exif_spec() {
        let cases: &[(u8, u32, u32, &[u8])] = &[
            (1, 2, 3, &[1, 2, 3, 4, 5, 6]),
            (2, 2, 3, &[2, 1, 4, 3, 6, 5]),
            (3, 2, 3, &[6, 5, 4, 3, 2, 1]),
            (4, 2, 3, &[5, 6, 3, 4, 1, 2]),
            (5, 3, 2, &[1, 3, 5, 2, 4, 6]),
            (6, 3, 2, &[5, 3, 1, 6, 4, 2]),
            (7, 3, 2, &[6, 4, 2, 5, 3, 1]),
            (8, 3, 2, &[2, 4, 6, 1, 3, 5]),
        ];
        for &(orient, ew, eh, expected) in cases {
            let out = apply_orientation(sample_2x3_rgb(), orient).ok();
            let out = match out {
                Some(v) => v,
                None => panic!("orientation {orient} failed"),
            };
            assert_eq!((out.width(), out.height()), (ew, eh), "orient={orient}");
            assert_eq!(red_channel(&out), expected, "orient={orient}");
        }
    }

    #[test]
    fn validate_dimensions_guards_bombs() {
        assert!(validate_dimensions(4000, 3000, 100_000_000, 16_384).is_ok());
        assert!(validate_dimensions(20_000, 100, 100_000_000, 16_384).is_err());
        assert!(validate_dimensions(12_000, 12_000, 100_000_000, 16_384).is_err());
        assert!(validate_dimensions(0, 100, 100_000_000, 16_384).is_err());
        assert!(validate_dimensions(1000, 1000, 500_000, 65_535).is_err());
    }
}
