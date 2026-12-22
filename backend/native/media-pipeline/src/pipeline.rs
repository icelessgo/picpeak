use std::path::Path;
use std::sync::OnceLock;

use fast_image_resize::Resizer;
use crate::error::{CoreError, CoreResult};
use rayon::prelude::*;

use crate::decode::{decode_image, decode_logo_rgba, PixelBuffer};
use crate::encode::encode_and_emit;
use crate::resize::{plan_tier, resize_buffer, ResizePlan};
use crate::thumbhash::{compute_thumbhash_from_image, MAX_SIDE as THUMBHASH_MAX_SIDE};
use crate::types::{
    EncodedTier, ImageFormat, PipelineOutput, ResolvedOptions, WatermarkLogoSource,
    DEFAULT_ORIGINAL_JPEG_QUALITY, DEFAULT_ORIGINAL_WEBP_QUALITY,
};
use crate::watermark::{apply_logo_watermark, LoadedLogo};

/// Maximum default concurrent images processed in `processImageBatch` to keep
/// peak RAM bounded on memory-constrained hosts such as Raspberry Pi 4.
const MAX_BATCH_CONCURRENCY: usize = 4;
/// Hard ceiling for caller-specified `maxConcurrency`.
const HARD_MAX_BATCH_CONCURRENCY: usize = 64;

fn default_batch_concurrency() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
        .clamp(1, MAX_BATCH_CONCURRENCY)
}

fn batch_pool() -> CoreResult<&'static rayon::ThreadPool> {
    static POOL: OnceLock<std::result::Result<rayon::ThreadPool, String>> = OnceLock::new();
    let res = POOL.get_or_init(|| {
        let threads = default_batch_concurrency();
        rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("media-pipeline-{i}"))
            .build()
            .map_err(|e| format!("Failed to initialize batch thread pool: {e}"))
    });
    res.as_ref().map_err(|msg| CoreError::Failed(msg.clone()))
}

fn read_file_bytes(path: &Path) -> CoreResult<Vec<u8>> {
    std::fs::read(path).map_err(|e| {
        CoreError::Failed(format!(
            "Failed to read image file '{}': {e}",
            path.display()
        ))
    })
}

/// Process a single image from disk through the fused decode-once pipeline.
pub fn run_pipeline_path(
    input_path: &Path,
    options: &ResolvedOptions,
    logo_bytes: Option<&[u8]>,
    parallel_encode: bool,
) -> CoreResult<PipelineOutput> {
    let bytes = read_file_bytes(input_path)?;
    run_pipeline_bytes(&bytes, options, logo_bytes, parallel_encode)
}

/// Process a single image from an in-memory slice through the fused decode-once pipeline.
pub fn run_pipeline_bytes(
    input_bytes: &[u8],
    options: &ResolvedOptions,
    logo_bytes: Option<&[u8]>,
    parallel_encode: bool,
) -> CoreResult<PipelineOutput> {
    // 1. Decode ONCE + apply EXIF orientation ONCE.
    let decoded = decode_image(input_bytes, options.max_pixels, options.max_dimension)?;
    let source_format = decoded.format;
    let mut source = decoded.buffer;
    let source_width = source.width();
    let source_height = source.height();

    // 2. Plan every tier and sort internally by descending target pixel area.
    let tier_count = options.tiers.len();
    let mut plans: Vec<(usize, ResizePlan)> = options
        .tiers
        .iter()
        .enumerate()
        .map(|(idx, tier)| (idx, plan_tier(source_width, source_height, tier)))
        .collect();

    plans.sort_by(|a, b| {
        let area_a = u64::from(a.1.target_width) * u64::from(a.1.target_height);
        let area_b = u64::from(b.1.target_width) * u64::from(b.1.target_height);
        area_b.cmp(&area_a).then_with(|| a.0.cmp(&b.0))
    });

    // 3. Resize all tiers BEFORE watermarking anything so uncropped `inside`
    //    intermediates remain clean pyramid bases AND `source` can be mutated
    //    in-place for `includeWatermarkedOriginal` (avoiding a full-res clone!).
    let mut resizer = Resizer::new();
    let mut resized_slots: Vec<Option<PixelBuffer>> = (0..tier_count).map(|_| None).collect();
    // Indices into `resized_slots` of uncropped `inside` tiers eligible as pyramid bases.
    let mut pyramid_candidates: Vec<usize> = Vec::new();

    for &(orig_idx, plan) in &plans {
        // Choose the smallest uncropped `inside` intermediate that is at least 2x larger
        // on both axes; otherwise resize directly from the oriented source for maximum sharpness.
        let base_idx = if plan.crop.is_none() {
            pyramid_candidates
                .iter()
                .copied()
                .filter(|&cand_idx| {
                    resized_slots
                        .get(cand_idx)
                        .and_then(Option::as_ref)
                        .is_some_and(|b| {
                            b.width() >= plan.target_width.saturating_mul(2)
                                && b.height() >= plan.target_height.saturating_mul(2)
                        })
                })
                .min_by_key(|&cand_idx| {
                    resized_slots
                        .get(cand_idx)
                        .and_then(Option::as_ref)
                        .map(|b| u64::from(b.width()) * u64::from(b.height()))
                        .unwrap_or(u64::MAX)
                })
        } else {
            None
        };

        let base_ref = match base_idx.and_then(|i| resized_slots.get(i).and_then(Option::as_ref)) {
            Some(buf) => buf,
            None => &source,
        };

        let buf = resize_buffer(&mut resizer, base_ref, plan)?;
        resized_slots[orig_idx] = Some(buf);

        if plan.crop.is_none() {
            pyramid_candidates.push(orig_idx);
        }
    }

    // 3b. Optional ThumbHash computed BEFORE watermarking anything.
    //     Prefer the smallest uncropped `inside` tier whose long edge is at
    //     least 100px so we avoid downscaling the full decoded source twice.
    let thumb_hash = if options.include_thumb_hash {
        let candidate_idx = pyramid_candidates
            .iter()
            .copied()
            .filter(|&idx| {
                resized_slots
                    .get(idx)
                    .and_then(Option::as_ref)
                    .is_some_and(|b| b.width().max(b.height()) >= THUMBHASH_MAX_SIDE)
            })
            .min_by_key(|&idx| {
                resized_slots
                    .get(idx)
                    .and_then(Option::as_ref)
                    .map(|b| u64::from(b.width()) * u64::from(b.height()))
                    .unwrap_or(u64::MAX)
            });
        let th_src = match candidate_idx.and_then(|i| resized_slots.get(i).and_then(Option::as_ref))
        {
            Some(buf) => buf,
            None => &source,
        };
        Some(compute_thumbhash_from_image(th_src, &mut resizer)?)
    } else {
        None
    };

    // 4. Load logo ONCE if any tier or watermarked original needs it.
    let needs_tier_wm = options.tiers.iter().any(|t| t.watermark);
    let wants_original_wm = options.include_watermarked_original && options.watermark.is_some();

    if (needs_tier_wm || wants_original_wm) && options.watermark.is_some() {
        if let Some(wm) = &options.watermark {
            let owned_logo_bytes: Option<Vec<u8>> = match &wm.source {
                WatermarkLogoSource::BorrowedBuffer => None,
                WatermarkLogoSource::Path(p) => Some(read_file_bytes(p)?),
            };
            let raw_logo = match owned_logo_bytes.as_deref() {
                Some(b) => b,
                None => logo_bytes.ok_or_else(|| {
                    CoreError::InvalidArg(
                        "Watermark logo buffer was missing during pipeline execution".to_owned(),
                    )
                })?,
            };
            let (lw, lh, lrgba) =
                decode_logo_rgba(raw_logo, options.max_pixels, options.max_dimension)?;
            let mut loaded = LoadedLogo::new(lw, lh, lrgba);

            for (idx, tier) in options.tiers.iter().enumerate() {
                if tier.watermark {
                    if let Some(buf) = resized_slots.get_mut(idx).and_then(Option::as_mut) {
                        apply_logo_watermark(
                            buf,
                            &mut loaded,
                            &mut resizer,
                            wm.position,
                            wm.opacity,
                            wm.size,
                        )?;
                    }
                }
            }

            if wants_original_wm {
                apply_logo_watermark(
                    &mut source,
                    &mut loaded,
                    &mut resizer,
                    wm.position,
                    wm.opacity,
                    wm.size,
                )?;
            }
        }
    }

    // 5. Encode all output tiers (and optional watermarked original).
    let mut encode_jobs: Vec<(PixelBuffer, ImageFormat, u8, Option<std::path::PathBuf>)> =
        Vec::with_capacity(tier_count + usize::from(wants_original_wm));

    for (slot, tier) in resized_slots.into_iter().zip(options.tiers.iter()) {
        if let Some(buf) = slot {
            encode_jobs.push((buf, tier.format, tier.quality, tier.output_path.clone()));
        }
    }

    if wants_original_wm {
        let orig_q = options.original_quality.unwrap_or(match source_format {
            ImageFormat::Webp => DEFAULT_ORIGINAL_WEBP_QUALITY,
            ImageFormat::Png => 100,
            ImageFormat::Jpeg => DEFAULT_ORIGINAL_JPEG_QUALITY,
        });
        encode_jobs.push((
            source,
            source_format,
            orig_q,
            options.watermarked_output_path.clone(),
        ));
    }

    let mut encoded: Vec<EncodedTier> = if parallel_encode && encode_jobs.len() >= 2 {
        encode_jobs
            .into_par_iter()
            .map(|(buf, fmt, q, out_path)| encode_and_emit(&buf, fmt, q, out_path))
            .collect::<CoreResult<Vec<_>>>()?
    } else {
        encode_jobs
            .into_iter()
            .map(|(buf, fmt, q, out_path)| encode_and_emit(&buf, fmt, q, out_path))
            .collect::<CoreResult<Vec<_>>>()?
    };

    let watermarked = if wants_original_wm {
        encoded.pop()
    } else {
        None
    };

    Ok(PipelineOutput {
        source_width,
        source_height,
        source_format,
        tiers: encoded,
        watermarked,
        thumb_hash,
    })
}

/// Borrowed input entry for `run_batch_paths` (zero-copy across threads).
pub struct BatchInput<'a> {
    pub input_path: &'a Path,
    pub options: &'a ResolvedOptions,
    pub logo_bytes: Option<&'a [u8]>,
}

/// Process a batch of file paths with bounded rayon parallelism, preserving input order.
pub fn run_batch_paths(
    items: &[BatchInput<'_>],
    max_concurrency: Option<usize>,
) -> CoreResult<Vec<PipelineOutput>> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    if items.len() == 1 {
        let item = &items[0];
        return Ok(vec![run_pipeline_path(
            item.input_path,
            item.options,
            item.logo_bytes,
            true,
        )?]);
    }

    let default_conc = default_batch_concurrency();
    let requested = max_concurrency
        .map(|n| n.clamp(1, HARD_MAX_BATCH_CONCURRENCY))
        .unwrap_or(default_conc);
    let effective = requested.min(items.len());

    if effective <= 1 {
        return items
            .iter()
            .map(|item| run_pipeline_path(item.input_path, item.options, item.logo_bytes, false))
            .collect::<CoreResult<Vec<_>>>();
    }

    if requested == default_conc {
        let pool = batch_pool()?;
        return pool.install(|| {
            items
                .par_iter()
                .map(|item| {
                    run_pipeline_path(item.input_path, item.options, item.logo_bytes, false)
                })
                .collect::<CoreResult<Vec<_>>>()
        });
    }

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(effective)
        .thread_name(|i| format!("media-pipeline-b-{i}"))
        .build()
        .map_err(|e| CoreError::Failed(format!("Failed to initialize batch thread pool: {e}")))?;
    pool.install(|| {
        items
            .par_iter()
            .map(|item| run_pipeline_path(item.input_path, item.options, item.logo_bytes, false))
            .collect::<CoreResult<Vec<_>>>()
    })
}
