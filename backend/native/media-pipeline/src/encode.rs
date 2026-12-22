use std::path::PathBuf;

use image::codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder};
use image_webp::{ColorType as WebpColorType, EncoderParams, WebPEncoder};
use jpeg_encoder::{ColorType as JpegColorType, Encoder as JpegEncoder};
use crate::error::{CoreError, CoreResult};

use crate::decode::PixelBuffer;
use crate::types::{EncodedTier, ImageFormat};

/// Encode a `PixelBuffer` into JPEG, PNG, or WebP bytes (metadata stripped).
pub fn encode_bytes(buffer: &PixelBuffer, format: ImageFormat, quality: u8) -> CoreResult<Vec<u8>> {
    let width = buffer.width();
    let height = buffer.height();
    let q = quality.clamp(1, 100);

    match format {
        ImageFormat::Jpeg => {
            let w = u16::try_from(width)
                .map_err(|_| CoreError::Failed(format!("JPEG width {width} exceeds u16 maximum (65535)")))?;
            let h = u16::try_from(height)
                .map_err(|_| CoreError::Failed(format!("JPEG height {height} exceeds u16 maximum (65535)")))?;

            let mut out = Vec::with_capacity(((width as usize).saturating_mul(height as usize)) / 2);
            let encoder = JpegEncoder::new(&mut out, q);
            match buffer {
                PixelBuffer::Rgb { data, .. } => {
                    encoder
                        .encode(data, w, h, JpegColorType::Rgb)
                        .map_err(|e| CoreError::Failed(format!("JPEG encode failed: {e}")))?;
                }
                PixelBuffer::Rgba { .. } => {
                    let rgb = buffer.to_rgb_bytes();
                    encoder
                        .encode(&rgb, w, h, JpegColorType::Rgb)
                        .map_err(|e| CoreError::Failed(format!("JPEG encode failed: {e}")))?;
                }
            }
            Ok(out)
        }
        ImageFormat::Png => {
            let mut out = Vec::new();
            let encoder = PngEncoder::new_with_quality(
                &mut out,
                CompressionType::Default,
                PngFilterType::Adaptive,
            );
            let color_type = if buffer.is_rgba() {
                ExtendedColorType::Rgba8
            } else {
                ExtendedColorType::Rgb8
            };
            encoder
                .write_image(buffer.as_bytes(), width, height, color_type)
                .map_err(|e| CoreError::Failed(format!("PNG encode failed: {e}")))?;
            Ok(out)
        }
        ImageFormat::Webp => {
            let mut out = Vec::new();
            let mut encoder = WebPEncoder::new(&mut out);
            let mut params = EncoderParams::default();
            params.use_predictor_transform = true;
            params.use_lossy = true;
            params.lossy_quality = q;
            encoder.set_params(params);
            let color_type = if buffer.is_rgba() {
                WebpColorType::Rgba8
            } else {
                WebpColorType::Rgb8
            };
            encoder
                .encode(buffer.as_bytes(), width, height, color_type)
                .map_err(|e| CoreError::Failed(format!("WebP encode failed: {e}")))?;
            Ok(out)
        }
    }
}

/// Encode and either return bytes in-memory or write directly to `output_path`
/// (skipping N-API `Buffer` creation/copy when written to disk).
pub fn encode_and_emit(
    buffer: &PixelBuffer,
    format: ImageFormat,
    quality: u8,
    output_path: Option<PathBuf>,
) -> CoreResult<EncodedTier> {
    let width = buffer.width();
    let height = buffer.height();
    let bytes = encode_bytes(buffer, format, quality)?;
    let size_bytes = bytes.len();

    if let Some(path) = output_path {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| {
                    CoreError::Failed(format!(
                        "Failed to create output directory '{}': {e}",
                        parent.display()
                    ))
                })?;
            }
        }
        std::fs::write(&path, &bytes).map_err(|e| {
            CoreError::Failed(format!(
                "Failed to write output file '{}': {e}",
                path.display()
            ))
        })?;
        Ok(EncodedTier {
            width,
            height,
            format,
            size_bytes,
            data: None,
            output_path: Some(path),
        })
    } else {
        Ok(EncodedTier {
            width,
            height,
            format,
            size_bytes,
            data: Some(bytes),
            output_path: None,
        })
    }
}
