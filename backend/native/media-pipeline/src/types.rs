use std::path::PathBuf;

use napi::bindgen_prelude::{Buffer, Error, Result, Status};
use crate::error::{CoreError, CoreResult};
use napi_derive::napi;

/// Default decompression-bomb pixel cap (100 megapixels).
pub const DEFAULT_MAX_PIXELS: u64 = 100_000_000;
/// Default single-axis dimension cap when `maxPixels` is not explicitly overridden.
pub const DEFAULT_MAX_DIMENSION: u32 = 16_384;
/// Hard ceiling even when `maxPixels` is overridden (prevents integer/allocator DoS).
pub const HARD_MAX_DIMENSION: u32 = 65_535;
/// Default thumbnail/tier output format matching PicPeak `imageProcessor.js`.
pub const DEFAULT_FORMAT: ImageFormat = ImageFormat::Jpeg;
/// Default thumbnail/tier output quality matching PicPeak `imageProcessor.js`.
pub const DEFAULT_QUALITY: u8 = 85;
/// Default watermarked original JPEG quality matching PicPeak `watermarkService.js`.
pub const DEFAULT_ORIGINAL_JPEG_QUALITY: u8 = 100;
/// Default watermarked original WebP quality matching PicPeak `watermarkService.js`.
pub const DEFAULT_ORIGINAL_WEBP_QUALITY: u8 = 95;
/// Default watermark size (% of image width).
pub const DEFAULT_WATERMARK_SIZE: u32 = 15;
/// Default watermark opacity (%).
pub const DEFAULT_WATERMARK_OPACITY: u32 = 50;
/// Padding from image edges in pixels matching `watermarkService.getPositionCoordinates`.
pub const WATERMARK_PADDING: i64 = 20;

/// Supported image formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Jpeg,
    Png,
    Webp,
}

impl ImageFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            ImageFormat::Jpeg => "jpeg",
            ImageFormat::Png => "png",
            ImageFormat::Webp => "webp",
        }
    }

    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "jpeg" | "jpg" => Ok(ImageFormat::Jpeg),
            "png" => Ok(ImageFormat::Png),
            "webp" => Ok(ImageFormat::Webp),
            other => Err(CoreError::InvalidArg(format!(
                "Unsupported image format '{other}'; expected 'jpeg', 'png', or 'webp'"
            ))),
        }
    }
}

/// Resize fit mode matching PicPeak `imageProcessor.js`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FitMode {
    Inside,
    Cover,
}

impl FitMode {
    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "inside" => Ok(FitMode::Inside),
            "cover" => Ok(FitMode::Cover),
            other => Err(CoreError::InvalidArg(format!(
                "Unsupported fit mode '{other}'; expected 'inside' or 'cover'"
            ))),
        }
    }
}

/// Watermark anchor position matching `watermarkService.getPositionCoordinates`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatermarkPosition {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    Center,
}

impl WatermarkPosition {
    pub fn parse(raw: &str) -> CoreResult<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "top-left" => Ok(WatermarkPosition::TopLeft),
            "top-right" => Ok(WatermarkPosition::TopRight),
            "bottom-left" => Ok(WatermarkPosition::BottomLeft),
            "bottom-right" => Ok(WatermarkPosition::BottomRight),
            "center" => Ok(WatermarkPosition::Center),
            other => Err(CoreError::InvalidArg(format!(
                "Unsupported watermark position '{other}'; expected 'top-left', 'top-right', 'bottom-left', 'bottom-right', or 'center'"
            ))),
        }
    }
}

/// Specification for a single resized output tier.
#[napi(object)]
#[derive(Debug, Clone)]
pub struct TierSpec {
    pub width: u32,
    pub height: u32,
    #[napi(ts_type = "'inside' | 'cover'")]
    pub fit: Option<String>,
    pub without_enlargement: Option<bool>,
    #[napi(ts_type = "'jpeg' | 'png' | 'webp'")]
    pub format: Option<String>,
    pub quality: Option<u32>,
    pub watermark: Option<bool>,
    pub output_path: Option<String>,
    pub focal_x: Option<f64>,
    pub focal_y: Option<f64>,
}

/// Logo watermark configuration matching `watermarkService.js`.
#[napi(object)]
pub struct WatermarkOptions {
    pub logo_path: Option<String>,
    pub logo_data: Option<Buffer>,
    #[napi(ts_type = "'top-left' | 'top-right' | 'bottom-left' | 'bottom-right' | 'center'")]
    pub position: Option<String>,
    pub opacity: Option<u32>,
    pub size: Option<u32>,
}

/// Fused decode-once pipeline options.
#[napi(object)]
pub struct PipelineOptions {
    pub tiers: Vec<TierSpec>,
    pub watermark: Option<WatermarkOptions>,
    pub include_watermarked_original: Option<bool>,
    pub watermarked_output_path: Option<String>,
    pub original_quality: Option<u32>,
    pub max_pixels: Option<f64>,
    pub include_thumb_hash: Option<bool>,
}

/// Optional settings for `processImageBatch`.
#[napi(object)]
#[derive(Debug, Clone, Default)]
pub struct BatchOptions {
    pub max_concurrency: Option<u32>,
}

/// Input item for `processImageBatch`.
#[napi(object)]
pub struct BatchItem {
    pub input_path: String,
    pub options: PipelineOptions,
}

/// Encoded output metadata and optional in-memory bytes for a single tier.
#[napi(object)]
pub struct TierResult {
    pub width: u32,
    pub height: u32,
    pub format: String,
    pub size_bytes: u32,
    pub data: Option<Buffer>,
    pub output_path: Option<String>,
}

/// Result of `processImage` / `processImageBuffer`.
#[napi(object)]
pub struct PipelineResult {
    pub source_width: u32,
    pub source_height: u32,
    pub source_format: String,
    pub tiers: Vec<TierResult>,
    pub watermarked: Option<TierResult>,
    pub thumb_hash: Option<String>,
}

// ---------------------------------------------------------------------------
// Validated, Send-safe internal configuration (no napi_ref values)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ResolvedTier {
    pub width: u32,
    pub height: u32,
    pub fit: FitMode,
    pub without_enlargement: bool,
    pub format: ImageFormat,
    pub quality: u8,
    pub watermark: bool,
    pub output_path: Option<PathBuf>,
    pub focal_x: f64,
    pub focal_y: f64,
}

#[derive(Debug, Clone)]
pub enum WatermarkLogoSource {
    Path(PathBuf),
    BorrowedBuffer,
}

#[derive(Debug, Clone)]
pub struct ResolvedWatermark {
    pub source: WatermarkLogoSource,
    pub position: WatermarkPosition,
    pub opacity: u32,
    pub size: u32,
}

#[derive(Debug, Clone)]
pub struct ResolvedOptions {
    pub tiers: Vec<ResolvedTier>,
    pub watermark: Option<ResolvedWatermark>,
    pub include_watermarked_original: bool,
    pub watermarked_output_path: Option<PathBuf>,
    pub original_quality: Option<u8>,
    pub max_pixels: u64,
    pub max_dimension: u32,
    pub include_thumb_hash: bool,
}

/// Holds an optional `napi::Buffer` for the logo so it stays alive during
/// `AsyncTask::compute` and can be explicitly dropped on the JS thread in `Task::finally`.
pub struct ExtractedOptions {
    pub resolved: CoreResult<ResolvedOptions>,
    pub logo_buffer: Option<Buffer>,
}

#[derive(Debug)]
pub struct EncodedTier {
    pub width: u32,
    pub height: u32,
    pub format: ImageFormat,
    pub size_bytes: usize,
    pub data: Option<Vec<u8>>,
    pub output_path: Option<PathBuf>,
}

#[derive(Debug)]
pub struct PipelineOutput {
    pub source_width: u32,
    pub source_height: u32,
    pub source_format: ImageFormat,
    pub tiers: Vec<EncodedTier>,
    pub watermarked: Option<EncodedTier>,
    pub thumb_hash: Option<String>,
}

impl EncodedTier {
    pub fn into_js(self) -> Result<TierResult> {
        let size_bytes = u32::try_from(self.size_bytes).map_err(|_| {
            Error::new(
                Status::GenericFailure,
                format!("Encoded output exceeds u32 byte length ({})", self.size_bytes),
            )
        })?;
        Ok(TierResult {
            width: self.width,
            height: self.height,
            format: self.format.as_str().to_owned(),
            size_bytes,
            data: self.data.map(Buffer::from),
            output_path: self
                .output_path
                .map(|p| p.to_string_lossy().into_owned()),
        })
    }
}

impl PipelineOutput {
    pub fn into_js(self) -> Result<PipelineResult> {
        let mut tiers = Vec::with_capacity(self.tiers.len());
        for t in self.tiers {
            tiers.push(t.into_js()?);
        }
        let watermarked = match self.watermarked {
            Some(w) => Some(w.into_js()?),
            None => None,
        };
        Ok(PipelineResult {
            source_width: self.source_width,
            source_height: self.source_height,
            source_format: self.source_format.as_str().to_owned(),
            tiers,
            watermarked,
            thumb_hash: self.thumb_hash,
        })
    }
}

fn validate_quality(raw: Option<u32>, default_val: u8, label: &str) -> CoreResult<u8> {
    match raw {
        None => Ok(default_val),
        Some(q) if (1..=100).contains(&q) => Ok(q as u8),
        Some(q) => Err(CoreError::InvalidArg(format!(
            "Invalid {label} {q}; expected an integer between 1 and 100"
        ))),
    }
}

fn validate_focal(raw: Option<f64>, label: &str) -> CoreResult<f64> {
    match raw {
        None => Ok(0.5),
        Some(v) if v.is_finite() => Ok(v.clamp(0.0, 1.0)),
        Some(_) => Err(CoreError::InvalidArg(format!(
            "Invalid {label}; expected a finite number in [0, 1]"
        ))),
    }
}

fn resolve_options_inner(
    opts: PipelineOptions,
    logo_buffer: &mut Option<Buffer>,
) -> CoreResult<ResolvedOptions> {
    let (max_pixels, max_dimension) = match opts.max_pixels {
        None => (DEFAULT_MAX_PIXELS, DEFAULT_MAX_DIMENSION),
        Some(v) if v.is_finite() && v >= 1.0 => {
            let cap = v.min(u64::MAX as f64) as u64;
            (cap, HARD_MAX_DIMENSION)
        }
        Some(_) => {
            return Err(CoreError::InvalidArg(
                "Invalid maxPixels; expected a finite positive number".to_owned(),
            ));
        }
    };

    let original_quality = match opts.original_quality {
        None => None,
        Some(q) => Some(validate_quality(
            Some(q),
            DEFAULT_ORIGINAL_JPEG_QUALITY,
            "originalQuality",
        )?),
    };

    let mut tiers = Vec::with_capacity(opts.tiers.len());
    for (idx, spec) in opts.tiers.into_iter().enumerate() {
        if spec.width == 0 || spec.height == 0 {
            return Err(CoreError::InvalidArg(format!(
                "Invalid dimensions {}x{} for tier {idx}; width and height must be > 0",
                spec.width, spec.height
            )));
        }
        let fit = match spec.fit.as_deref() {
            Some(s) => FitMode::parse(s)?,
            None => FitMode::Inside,
        };
        let format = match spec.format.as_deref() {
            Some(s) => ImageFormat::parse(s)?,
            None => DEFAULT_FORMAT,
        };
        let quality = validate_quality(spec.quality, DEFAULT_QUALITY, "quality")?;
        let focal_x = validate_focal(spec.focal_x, "focalX")?;
        let focal_y = validate_focal(spec.focal_y, "focalY")?;
        let output_path = spec
            .output_path
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);

        tiers.push(ResolvedTier {
            width: spec.width,
            height: spec.height,
            fit,
            without_enlargement: spec.without_enlargement.unwrap_or(true),
            format,
            quality,
            watermark: spec.watermark.unwrap_or(false),
            output_path,
            focal_x,
            focal_y,
        });
    }

    let watermark = match opts.watermark {
        None => None,
        Some(wm) => {
            let position = match wm.position.as_deref() {
                Some(p) => WatermarkPosition::parse(p)?,
                None => WatermarkPosition::BottomRight,
            };
            let opacity = match wm.opacity {
                None => DEFAULT_WATERMARK_OPACITY,
                Some(o) if o <= 100 => o,
                Some(o) => {
                    return Err(CoreError::InvalidArg(format!(
                        "Invalid watermark opacity {o}; expected 0..=100"
                    )));
                }
            };
            let size = match wm.size {
                None => DEFAULT_WATERMARK_SIZE,
                Some(s) if (1..=100).contains(&s) => s,
                Some(s) => {
                    return Err(CoreError::InvalidArg(format!(
                        "Invalid watermark size {s}; expected 1..=100"
                    )));
                }
            };

            if let Some(buf) = wm.logo_data {
                *logo_buffer = Some(buf);
                Some(ResolvedWatermark {
                    source: WatermarkLogoSource::BorrowedBuffer,
                    position,
                    opacity,
                    size,
                })
            } else {
                wm.logo_path
                    .filter(|s| !s.is_empty())
                    .map(|path| ResolvedWatermark {
                        source: WatermarkLogoSource::Path(PathBuf::from(path)),
                        position,
                        opacity,
                        size,
                    })
            }
        }
    };

    let watermarked_output_path = opts
        .watermarked_output_path
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);

    Ok(ResolvedOptions {
        tiers,
        watermark,
        include_watermarked_original: opts.include_watermarked_original.unwrap_or(false),
        watermarked_output_path,
        original_quality,
        max_pixels,
        max_dimension,
        include_thumb_hash: opts.include_thumb_hash.unwrap_or(false),
    })
}

/// Extract `PipelineOptions` without ever throwing synchronously across N-API;
/// validation errors are returned in `ExtractedOptions::resolved` so `AsyncTask`
/// always rejects the returned `Promise` and drops `logo_buffer` on the JS thread.
pub fn extract_options(opts: PipelineOptions) -> ExtractedOptions {
    let mut logo_buffer = None;
    let resolved = resolve_options_inner(opts, &mut logo_buffer);
    ExtractedOptions {
        resolved,
        logo_buffer,
    }
}
