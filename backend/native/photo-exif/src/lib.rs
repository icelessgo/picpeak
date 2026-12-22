mod normalize;
mod parser;
mod xmp;

use std::path::PathBuf;

use napi::bindgen_prelude::*;
use napi::Task;
use napi_derive::napi;
use rayon::prelude::*;
use serde_json::Value;

pub use normalize::{CaptureMetadata, CreditMetadata, IngestMetadata, PhotoExif};
use normalize::{clean_number, clean_text, normalize_json_value};
use parser::{
    extract_ingest_metadata_from_path, extract_ingest_metadata_from_slice,
    extract_photo_exif_from_path, extract_photo_exif_from_slice,
};

/// Return type of `exifColumn`: `{ exif_json: string }` when readable, `{}` otherwise.
#[napi(object)]
#[derive(Debug, Default, Clone)]
pub struct ExifColumn {
    #[napi(js_name = "exif_json")]
    pub exif_json: Option<String>,
}

// ---------------------------------------------------------------------------
// Async tasks (offloaded to libuv thread pool — zero detached threads)
// ---------------------------------------------------------------------------

pub struct ExtractExifTask {
    file_path: PathBuf,
}

#[napi]
impl Task for ExtractExifTask {
    type Output = Option<PhotoExif>;
    type JsValue = Option<PhotoExif>;

    fn compute(&mut self) -> Result<Self::Output> {
        Ok(extract_photo_exif_from_path(&self.file_path))
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

pub struct ExtractExifBatchTask {
    file_paths: Vec<PathBuf>,
}

#[napi]
impl Task for ExtractExifBatchTask {
    type Output = Vec<Option<PhotoExif>>;
    type JsValue = Vec<Option<PhotoExif>>;

    fn compute(&mut self) -> Result<Self::Output> {
        // For tiny batches avoid rayon dispatch overhead.
        if self.file_paths.len() <= 2 {
            Ok(self
                .file_paths
                .iter()
                .map(|p| extract_photo_exif_from_path(p))
                .collect())
        } else {
            Ok(self
                .file_paths
                .par_iter()
                .map(|p| extract_photo_exif_from_path(p))
                .collect())
        }
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

pub struct ExifColumnTask {
    file_path: PathBuf,
}

#[napi]
impl Task for ExifColumnTask {
    type Output = Option<String>;
    type JsValue = ExifColumn;

    fn compute(&mut self) -> Result<Self::Output> {
        Ok(extract_photo_exif_from_path(&self.file_path).map(|exif| exif.to_json_string()))
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(ExifColumn { exif_json: output })
    }
}

pub struct ExtractIngestMetadataTask {
    file_path: PathBuf,
}

#[napi]
impl Task for ExtractIngestMetadataTask {
    type Output = Option<IngestMetadata>;
    type JsValue = Option<IngestMetadata>;

    fn compute(&mut self) -> Result<Self::Output> {
        Ok(extract_ingest_metadata_from_path(&self.file_path))
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

pub struct ExtractIngestMetadataBatchTask {
    file_paths: Vec<PathBuf>,
}

#[napi]
impl Task for ExtractIngestMetadataBatchTask {
    type Output = Vec<Option<IngestMetadata>>;
    type JsValue = Vec<Option<IngestMetadata>>;

    fn compute(&mut self) -> Result<Self::Output> {
        // For tiny batches avoid rayon dispatch overhead.
        if self.file_paths.len() <= 2 {
            Ok(self
                .file_paths
                .iter()
                .map(|p| extract_ingest_metadata_from_path(p))
                .collect())
        } else {
            Ok(self
                .file_paths
                .par_iter()
                .map(|p| extract_ingest_metadata_from_path(p))
                .collect())
        }
    }

    fn resolve(&mut self, _env: Env, output: Self::Output) -> Result<Self::JsValue> {
        Ok(output)
    }
}

// ---------------------------------------------------------------------------
// Public N-API exports
// ---------------------------------------------------------------------------

/// Read allow-listed camera details from an image file off the event loop.
///
/// - Returns `{}` for files with no EXIF or unparseable containers.
/// - Returns `null` only when the file cannot be read due to an OS I/O error.
/// - Never rejects for missing/bad files.
#[napi(ts_return_type = "Promise<PhotoExif | null>")]
pub fn extract_photo_exif(file_path: String) -> AsyncTask<ExtractExifTask> {
    AsyncTask::new(ExtractExifTask {
        file_path: PathBuf::from(file_path),
    })
}

/// Extract allow-listed camera details from multiple files in parallel,
/// preserving input order.
#[napi(ts_return_type = "Promise<Array<PhotoExif | null>>")]
pub fn extract_photo_exif_batch(file_paths: Vec<String>) -> AsyncTask<ExtractExifBatchTask> {
    AsyncTask::new(ExtractExifBatchTask {
        file_paths: file_paths.into_iter().map(PathBuf::from).collect(),
    })
}

/// Synchronous EXIF extraction from an in-memory Buffer slice (zero-copy).
/// Returns `{}` when no EXIF is present or parsing fails.
#[napi]
pub fn extract_photo_exif_from_buffer(data: Buffer) -> PhotoExif {
    extract_photo_exif_from_slice(data.as_ref())
}

/// Read combined ingest metadata (allow-listed EXIF, capture timestamps/offsets,
/// Artist/Copyright, and XMP `dc:creator`) in a single file open off the event loop.
///
/// - Returns `{ exif: {}, capture: {}, credit: {} }` for files with no metadata or unparseable containers.
/// - Returns `null` only when the file cannot be read due to an OS I/O error.
/// - Never rejects for missing/bad files.
#[napi(ts_return_type = "Promise<IngestMetadata | null>")]
pub fn extract_ingest_metadata(file_path: String) -> AsyncTask<ExtractIngestMetadataTask> {
    AsyncTask::new(ExtractIngestMetadataTask {
        file_path: PathBuf::from(file_path),
    })
}

/// Extract combined ingest metadata from multiple files (serial for `<= 2`,
/// rayon parallel for `> 2`), preserving exact input order.
#[napi(ts_return_type = "Promise<Array<IngestMetadata | null>>")]
pub fn extract_ingest_metadata_batch(
    file_paths: Vec<String>,
) -> AsyncTask<ExtractIngestMetadataBatchTask> {
    AsyncTask::new(ExtractIngestMetadataBatchTask {
        file_paths: file_paths.into_iter().map(PathBuf::from).collect(),
    })
}

/// Synchronous combined ingest metadata extraction from an in-memory Buffer slice.
/// Returns `{ exif: {}, capture: {}, credit: {} }` when no metadata is present or parsing fails.
#[napi]
pub fn extract_ingest_metadata_from_buffer(data: Buffer) -> IngestMetadata {
    extract_ingest_metadata_from_slice(data.as_ref())
}

/// The `exif_json` column payload for an ingest path; `{}` when unreadable.
#[napi]
pub fn exif_column(file_path: String) -> AsyncTask<ExifColumnTask> {
    AsyncTask::new(ExifColumnTask {
        file_path: PathBuf::from(file_path),
    })
}

/// Normalize a raw EXIF object (PascalCase or snake_case, PascalCase wins)
/// through the strict 7-field allow-list.
#[napi(ts_args_type = "raw?: Record<string, any> | null")]
pub fn normalize_exif(raw: Option<Unknown<'_>>) -> Result<PhotoExif> {
    let Some(val) = raw else {
        return Ok(PhotoExif::default());
    };
    if val.get_type()? != ValueType::Object {
        return Ok(PhotoExif::default());
    }
    let obj = val.coerce_to_object()?;
    normalize_js_object(&obj)
}

/// Parse a stored `exif_json` string (or object) back through the allow-list.
/// Returns `null` if invalid or empty.
#[napi(ts_args_type = "value?: string | Record<string, any> | null")]
pub fn parse_stored_exif(value: Option<Unknown<'_>>) -> Result<Option<PhotoExif>> {
    let Some(val) = value else {
        return Ok(None);
    };
    let exif = match val.get_type()? {
        ValueType::String => {
            let js_str = val.coerce_to_string()?;
            let s = js_str.into_utf8()?.as_str()?.to_owned();
            if s.is_empty() {
                return Ok(None);
            }
            match serde_json::from_str::<Value>(&s) {
                Ok(parsed) => normalize_json_value(&parsed),
                Err(_) => return Ok(None),
            }
        }
        ValueType::Object => {
            let obj = val.coerce_to_object()?;
            normalize_js_object(&obj)?
        }
        _ => return Ok(None),
    };
    if exif.is_empty() {
        Ok(None)
    } else {
        Ok(Some(exif))
    }
}

// ---------------------------------------------------------------------------
// JS object extraction helpers (exact `??` nullish coalescing semantics)
// ---------------------------------------------------------------------------

fn get_coalesced_prop<'a>(obj: &'a Object<'a>, primary: &str, fallback: &str) -> Result<Option<Unknown<'a>>> {
    let p: Unknown<'a> = obj.get_named_property(primary)?;
    match p.get_type()? {
        ValueType::Null | ValueType::Undefined => {
            let f: Unknown<'a> = obj.get_named_property(fallback)?;
            match f.get_type()? {
                ValueType::Null | ValueType::Undefined => Ok(None),
                _ => Ok(Some(f)),
            }
        }
        _ => Ok(Some(p)),
    }
}

fn read_js_text(val: Option<Unknown<'_>>) -> Result<Option<String>> {
    let Some(v) = val else {
        return Ok(None);
    };
    if v.get_type()? != ValueType::String {
        return Ok(None);
    }
    let js_str = v.coerce_to_string()?;
    let s = js_str.into_utf8()?.as_str()?.to_owned();
    Ok(clean_text(&s))
}

fn read_js_number(val: Option<Unknown<'_>>, max: f64, decimals: u32) -> Result<Option<f64>> {
    let Some(v) = val else {
        return Ok(None);
    };
    let elem = if v.get_type()? == ValueType::Object {
        let obj = v.coerce_to_object()?;
        if obj.is_array()? {
            let first: Unknown<'_> = obj.get_element(0)?;
            first
        } else {
            return Ok(None);
        }
    } else {
        v
    };
    if elem.get_type()? != ValueType::Number {
        return Ok(None);
    }
    let n = elem.coerce_to_number()?.get_double()?;
    Ok(clean_number(n, max, decimals))
}

fn normalize_js_object(obj: &Object<'_>) -> Result<PhotoExif> {
    let make = read_js_text(get_coalesced_prop(obj, "Make", "make")?)?;
    let model = read_js_text(get_coalesced_prop(obj, "Model", "model")?)?;
    let lens = read_js_text(get_coalesced_prop(obj, "LensModel", "lens")?)?;
    let focal_length = read_js_number(
        get_coalesced_prop(obj, "FocalLength", "focal_length")?,
        10_000.0,
        1,
    )?;
    let aperture = read_js_number(get_coalesced_prop(obj, "FNumber", "aperture")?, 1_000.0, 2)?;
    let exposure_time = read_js_number(
        get_coalesced_prop(obj, "ExposureTime", "exposure_time")?,
        86_400.0,
        12,
    )?;
    let iso = read_js_number(get_coalesced_prop(obj, "ISO", "iso")?, 100_000_000.0, 0)?;

    Ok(PhotoExif {
        make,
        model,
        lens,
        focal_length,
        aperture,
        exposure_time,
        iso,
    })
}
