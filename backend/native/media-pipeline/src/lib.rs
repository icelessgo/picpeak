#![deny(unsafe_code)]

mod decode;
mod encode;
mod error;
mod exif;
mod pipeline;
mod resize;
mod thumbhash;
mod types;
mod watermark;

use std::path::PathBuf;

use napi::bindgen_prelude::{AsyncTask, Buffer, Result};
use napi::{Env, Task};
use napi_derive::napi;

use error::CoreResult;
use pipeline::{run_batch_paths, run_pipeline_bytes, run_pipeline_path, BatchInput};
use thumbhash::{
    compute_thumbhash_from_bytes_opt, compute_thumbhash_from_file_opt,
    rgba_to_thumb_hash as rgba_to_thumb_hash_core,
};
use types::{extract_options, BatchItem, PipelineOptions, PipelineOutput, ResolvedOptions};
pub use types::{BatchOptions, PipelineResult, TierResult, TierSpec, WatermarkOptions};

// ---------------------------------------------------------------------------
// Async tasks (offloaded to libuv thread pool — zero detached threads)
// All borrowed `napi::Buffer` inputs are explicitly dropped on the JS thread
// inside `Task::finally`.
// ---------------------------------------------------------------------------

pub struct ProcessImagePathTask {
    input_path: PathBuf,
    options: CoreResult<ResolvedOptions>,
    logo_buffer: Option<Buffer>,
}

#[napi]
impl Task for ProcessImagePathTask {
    type Output = PipelineOutput;
    type JsValue = PipelineResult;

    fn compute(&mut self) -> Result<Self::Output> {
        let options = self.options.as_ref().map_err(Clone::clone)?;
        run_pipeline_path(
            &self.input_path,
            options,
            self.logo_buffer.as_deref(),
            true,
        )
        .map_err(Into::into)
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        output.into_js()
    }

    fn finally(mut self, _env: Env) -> Result<()> {
        // Explicit drop on the JS thread releases napi_ref synchronously.
        drop(self.logo_buffer.take());
        Ok(())
    }
}

pub struct ProcessImageBufferTask {
    data: Option<Buffer>,
    options: CoreResult<ResolvedOptions>,
    logo_buffer: Option<Buffer>,
}

#[napi]
impl Task for ProcessImageBufferTask {
    type Output = PipelineOutput;
    type JsValue = PipelineResult;

    fn compute(&mut self) -> Result<Self::Output> {
        let options = self.options.as_ref().map_err(Clone::clone)?;
        let input_bytes = self.data.as_deref().unwrap_or(&[]);
        run_pipeline_bytes(input_bytes, options, self.logo_buffer.as_deref(), true)
            .map_err(Into::into)
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        output.into_js()
    }

    fn finally(mut self, _env: Env) -> Result<()> {
        // Explicit drops on the JS thread release napi_ref synchronously.
        drop(self.data.take());
        drop(self.logo_buffer.take());
        Ok(())
    }
}

struct OwnedBatchEntry {
    input_path: PathBuf,
    options: CoreResult<ResolvedOptions>,
    logo_buffer: Option<Buffer>,
}

pub struct ProcessImageBatchTask {
    entries: Vec<OwnedBatchEntry>,
    max_concurrency: Option<usize>,
}

#[napi]
impl Task for ProcessImageBatchTask {
    type Output = Vec<PipelineOutput>;
    type JsValue = Vec<PipelineResult>;

    fn compute(&mut self) -> Result<Self::Output> {
        let mut borrowed: Vec<BatchInput<'_>> = Vec::with_capacity(self.entries.len());
        for entry in &self.entries {
            let options = entry.options.as_ref().map_err(Clone::clone)?;
            borrowed.push(BatchInput {
                input_path: entry.input_path.as_path(),
                options,
                logo_bytes: entry.logo_buffer.as_deref(),
            });
        }
        run_batch_paths(&borrowed, self.max_concurrency).map_err(Into::into)
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        let mut results = Vec::with_capacity(output.len());
        for item in output {
            results.push(item.into_js()?);
        }
        Ok(results)
    }

    fn finally(mut self, _env: Env) -> Result<()> {
        // Explicit drops on the JS thread release every logo napi_ref synchronously.
        for mut entry in self.entries.drain(..) {
            drop(entry.logo_buffer.take());
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Public N-API exports
// ---------------------------------------------------------------------------

/// Fused decode-once multi-tier resize + optional logo watermark pipeline for a file path.
#[napi(ts_return_type = "Promise<PipelineResult>")]
pub fn process_image(
    input_path: String,
    options: PipelineOptions,
) -> AsyncTask<ProcessImagePathTask> {
    let extracted = extract_options(options);
    AsyncTask::new(ProcessImagePathTask {
        input_path: PathBuf::from(input_path),
        options: extracted.resolved,
        logo_buffer: extracted.logo_buffer,
    })
}

/// Fused decode-once multi-tier resize + optional logo watermark pipeline for an in-memory Buffer.
/// Borrows the JS `Buffer` zero-copy during execution and drops its reference on the JS thread in `Task::finally`.
#[napi(ts_return_type = "Promise<PipelineResult>")]
pub fn process_image_buffer(
    data: Buffer,
    options: PipelineOptions,
) -> AsyncTask<ProcessImageBufferTask> {
    let extracted = extract_options(options);
    AsyncTask::new(ProcessImageBufferTask {
        data: Some(data),
        options: extracted.resolved,
        logo_buffer: extracted.logo_buffer,
    })
}

pub struct ComputeThumbHashFileTask {
    file_path: PathBuf,
}

#[napi]
impl Task for ComputeThumbHashFileTask {
    type Output = Option<String>;
    type JsValue = Option<String>;

    fn compute(&mut self) -> Result<Self::Output> {
        Ok(compute_thumbhash_from_file_opt(&self.file_path))
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

/// Process multiple image paths with bounded rayon parallelism, preserving input order.
#[napi(ts_return_type = "Promise<Array<PipelineResult>>")]
pub fn process_image_batch(
    items: Vec<BatchItem>,
    batch_options: Option<BatchOptions>,
) -> AsyncTask<ProcessImageBatchTask> {
    let mut entries = Vec::with_capacity(items.len());
    for item in items {
        let extracted = extract_options(item.options);
        entries.push(OwnedBatchEntry {
            input_path: PathBuf::from(item.input_path),
            options: extracted.resolved,
            logo_buffer: extracted.logo_buffer,
        });
    }
    let max_concurrency = batch_options
        .and_then(|o| o.max_concurrency)
        .map(|n| n as usize);
    AsyncTask::new(ProcessImageBatchTask {
        entries,
        max_concurrency,
    })
}

/// Encode an un-premultiplied RGBA8 buffer (max 100x100) into raw ThumbHash bytes.
#[napi]
pub fn rgba_to_thumb_hash(width: u32, height: u32, rgba: Buffer) -> Result<Buffer> {
    rgba_to_thumb_hash_core(width, height, rgba.as_ref())
        .map(Buffer::from)
        .map_err(Into::into)
}

/// Compute a base64 ThumbHash from an image file path asynchronously.
/// Returns `null` on missing, corrupt, or unsupported files (never rejects).
#[napi(ts_return_type = "Promise<string | null>")]
pub fn compute_thumb_hash_from_file(file_path: String) -> AsyncTask<ComputeThumbHashFileTask> {
    AsyncTask::new(ComputeThumbHashFileTask {
        file_path: PathBuf::from(file_path),
    })
}

/// Compute a base64 ThumbHash from an in-memory image buffer synchronously.
/// Returns `null` on empty, corrupt, or unsupported input (never throws).
#[napi]
pub fn compute_thumb_hash_from_buffer(data: Buffer) -> Option<String> {
    compute_thumbhash_from_bytes_opt(data.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::PixelBuffer;
    use crate::encode::encode_bytes;
    use crate::exif::detect_format;
    use crate::types::{FitMode, ImageFormat, ResolvedTier, ResolvedWatermark, WatermarkLogoSource, WatermarkPosition};

    fn make_gradient_rgb(w: u32, h: u32) -> PixelBuffer {
        let mut data = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                data.push(((x * 255) / w.max(1)) as u8);
                data.push(((y * 255) / h.max(1)) as u8);
                data.push((((x + y) * 127) / (w + h).max(1)) as u8);
            }
        }
        PixelBuffer::Rgb {
            width: w,
            height: h,
            data,
        }
    }

    fn make_logo_png(w: u32, h: u32) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            rgba.extend_from_slice(&[255, 255, 255, 200]);
        }
        let buf = PixelBuffer::Rgba {
            width: w,
            height: h,
            data: rgba,
        };
        encode_bytes(&buf, ImageFormat::Png, 100).ok().unwrap_or_default()
    }

    #[test]
    fn fused_pipeline_produces_all_formats_and_watermarked_original() {
        let src = make_gradient_rgb(800, 600);
        let src_jpeg = encode_bytes(&src, ImageFormat::Jpeg, 92).ok().unwrap_or_default();
        assert!(!src_jpeg.is_empty());

        let logo_png = make_logo_png(120, 60);
        assert!(!logo_png.is_empty());

        let options = ResolvedOptions {
            tiers: vec![
                ResolvedTier {
                    width: 300,
                    height: 300,
                    fit: FitMode::Inside,
                    without_enlargement: true,
                    format: ImageFormat::Jpeg,
                    quality: 85,
                    watermark: true,
                    output_path: None,
                    focal_x: 0.5,
                    focal_y: 0.5,
                },
                ResolvedTier {
                    width: 200,
                    height: 200,
                    fit: FitMode::Cover,
                    without_enlargement: true,
                    format: ImageFormat::Png,
                    quality: 85,
                    watermark: false,
                    output_path: None,
                    focal_x: 0.25,
                    focal_y: 0.75,
                },
                ResolvedTier {
                    width: 400,
                    height: 400,
                    fit: FitMode::Inside,
                    without_enlargement: true,
                    format: ImageFormat::Webp,
                    quality: 85,
                    watermark: false,
                    output_path: None,
                    focal_x: 0.5,
                    focal_y: 0.5,
                },
            ],
            watermark: Some(ResolvedWatermark {
                source: WatermarkLogoSource::BorrowedBuffer,
                position: WatermarkPosition::BottomRight,
                opacity: 60,
                size: 20,
            }),
            include_watermarked_original: true,
            watermarked_output_path: None,
            original_quality: Some(95),
            max_pixels: 100_000_000,
            max_dimension: 16_384,
            include_thumb_hash: true,
        };

        let result = run_pipeline_bytes(&src_jpeg, &options, Some(&logo_png), true);
        assert!(result.is_ok(), "pipeline failed: {:?}", result.err());
        let Ok(out) = result else { return };

        assert_eq!(out.source_width, 800);
        assert_eq!(out.source_height, 600);
        assert_eq!(out.source_format, ImageFormat::Jpeg);
        assert_eq!(out.tiers.len(), 3);

        // Input order preserved: [300 inside jpeg, 200 cover png, 400 inside webp]
        assert_eq!((out.tiers[0].width, out.tiers[0].height), (300, 225));
        assert_eq!(out.tiers[0].format, ImageFormat::Jpeg);
        assert_eq!(
            out.tiers[0].data.as_deref().and_then(detect_format),
            Some(ImageFormat::Jpeg)
        );

        assert_eq!((out.tiers[1].width, out.tiers[1].height), (200, 200));
        assert_eq!(out.tiers[1].format, ImageFormat::Png);
        assert_eq!(
            out.tiers[1].data.as_deref().and_then(detect_format),
            Some(ImageFormat::Png)
        );

        assert_eq!((out.tiers[2].width, out.tiers[2].height), (400, 300));
        assert_eq!(out.tiers[2].format, ImageFormat::Webp);
        assert_eq!(
            out.tiers[2].data.as_deref().and_then(detect_format),
            Some(ImageFormat::Webp)
        );

        let Some(wm) = out.watermarked else {
            panic!("expected watermarked original");
        };
        assert_eq!((wm.width, wm.height), (800, 600));
        assert_eq!(wm.format, ImageFormat::Jpeg);
        assert_eq!(
            wm.data.as_deref().and_then(detect_format),
            Some(ImageFormat::Jpeg)
        );
        assert!(out.thumb_hash.as_ref().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn jpeg_encode_strips_exif_metadata() {
        let src = make_gradient_rgb(64, 48);
        let encoded = encode_bytes(&src, ImageFormat::Jpeg, 85).ok().unwrap_or_default();
        assert_eq!(detect_format(&encoded), Some(ImageFormat::Jpeg));
        // No APP1 Exif marker in encoded output.
        assert!(encoded.windows(6).all(|w| w != b"Exif\0\0"));
    }
}
