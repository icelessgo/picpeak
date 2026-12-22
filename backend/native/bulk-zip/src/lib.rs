#![deny(clippy::all)]

mod build_file;
mod stream_writer;
mod zip_format;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use napi::bindgen_prelude::{AsyncTask, Buffer};
use napi::{Env, Error, Status, Task};
use napi_derive::napi;

use build_file::{build_zip_file as build_zip_file_impl, validate_entry, BuiltZipResult};
use stream_writer::{ChunkOutput, StreamShared, STREAM_DEFAULT_BUFFER_SIZE};
use zip_format::{validate_config, ZipConfig};

#[napi(object)]
pub struct ZipEntryInput {
  pub name: String,
  pub path: Option<String>,
  pub data: Option<Buffer>,
  pub date_ms: Option<f64>,
  pub photo_id: Option<f64>,
}

#[napi(object)]
pub struct ZipOptions {
  pub level: Option<f64>,
  pub store: Option<bool>,
  pub buffer_size: Option<f64>,
  pub parallel: Option<bool>,
  pub skip_missing: Option<bool>,
  pub force_zip64: Option<bool>,
}

#[napi(object)]
pub struct ZipEntryRecord {
  pub name: String,
  pub offset: f64,
  pub end_offset: f64,
  pub size: f64,
  pub compressed_size: f64,
  pub crc32: u32,
  pub photo_id: Option<f64>,
}

#[napi(object)]
pub struct ZipSkippedEntry {
  pub name: String,
  pub error: String,
}

#[napi(object)]
pub struct ZipBuildResult {
  pub total_bytes: f64,
  pub entry_count: u32,
  pub central_directory_offset: f64,
  pub entries: Vec<ZipEntryRecord>,
  pub skipped: Vec<ZipSkippedEntry>,
}

struct RawEntryInput {
  name: String,
  path: Option<String>,
  data: Option<Buffer>,
  date_ms: Option<f64>,
  photo_id: Option<f64>,
}

struct RawOptionsInput {
  level: Option<f64>,
  store: Option<bool>,
  buffer_size: Option<f64>,
  parallel: Option<bool>,
  skip_missing: Option<bool>,
  force_zip64: Option<bool>,
}

pub struct BuildZipTask {
  output_path: PathBuf,
  entries: Vec<RawEntryInput>,
  options: RawOptionsInput,
}

#[napi]
impl Task for BuildZipTask {
  type Output = BuiltZipResult;
  type JsValue = ZipBuildResult;

  fn compute(&mut self) -> napi::Result<Self::Output> {
    let config = validate_config(
      self.options.level,
      self.options.store,
      self.options.buffer_size,
      self.options.parallel,
      self.options.skip_missing,
      self.options.force_zip64,
    )?;

    let mut prepared = Vec::with_capacity(self.entries.len());
    for entry in &self.entries {
      prepared.push(validate_entry(
        &entry.name,
        entry.path.as_deref().map(Path::new),
        entry.data.as_deref(),
        entry.date_ms,
        entry.photo_id,
      )?);
    }

    build_zip_file_impl(&self.output_path, prepared, &config)
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> napi::Result<Self::JsValue> {
    Ok(ZipBuildResult {
      total_bytes: output.total_bytes,
      entry_count: output.entry_count,
      central_directory_offset: output.central_directory_offset,
      entries: output
        .entries
        .into_iter()
        .map(|e| ZipEntryRecord {
          name: e.name,
          offset: e.offset,
          end_offset: e.end_offset,
          size: e.size,
          compressed_size: e.compressed_size,
          crc32: e.crc32,
          photo_id: e.photo_id,
        })
        .collect(),
      skipped: output
        .skipped
        .into_iter()
        .map(|s| ZipSkippedEntry {
          name: s.name,
          error: s.error,
        })
        .collect(),
    })
  }

  fn finally(self, _env: Env) -> napi::Result<()> {
    // Explicitly drop `self` (and any pinned `Buffer` napi_refs) on the JS thread.
    drop(self);
    Ok(())
  }
}

#[napi(ts_return_type = "Promise<ZipBuildResult>")]
pub fn build_zip_file(
  output_path: String,
  entries: Vec<ZipEntryInput>,
  options: Option<ZipOptions>,
) -> AsyncTask<BuildZipTask> {
  let opts = match options {
    Some(o) => RawOptionsInput {
      level: o.level,
      store: o.store,
      buffer_size: o.buffer_size,
      parallel: o.parallel,
      skip_missing: o.skip_missing,
      force_zip64: o.force_zip64,
    },
    None => RawOptionsInput {
      level: None,
      store: None,
      buffer_size: None,
      parallel: None,
      skip_missing: None,
      force_zip64: None,
    },
  };

  let raw_entries = entries
    .into_iter()
    .map(|e| RawEntryInput {
      name: e.name,
      path: e.path,
      data: e.data,
      date_ms: e.date_ms,
      photo_id: e.photo_id,
    })
    .collect();

  AsyncTask::new(BuildZipTask {
    output_path: PathBuf::from(output_path),
    entries: raw_entries,
    options: opts,
  })
}

pub struct NextChunkTask {
  shared: Arc<StreamShared>,
}

#[napi]
impl Task for NextChunkTask {
  type Output = Option<Vec<u8>>;
  type JsValue = Option<Buffer>;

  fn compute(&mut self) -> napi::Result<Self::Output> {
    self.shared.next_chunk()
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> napi::Result<Self::JsValue> {
    Ok(output.map(Buffer::from))
  }
}

pub struct NextChunkIntoTask {
  shared: Arc<StreamShared>,
  target: Buffer,
  target_len: usize,
}

#[napi]
impl Task for NextChunkIntoTask {
  type Output = Option<ChunkOutput>;
  type JsValue = u32;

  fn compute(&mut self) -> napi::Result<Self::Output> {
    self.shared.next_chunk_into_read(self.target_len)
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> napi::Result<Self::JsValue> {
    match output {
      None => Ok(0),
      Some(chunk) => {
        let src_end = chunk.offset.saturating_add(chunk.len);
        let src = match chunk.buf.get(chunk.offset..src_end) {
          Some(slice) => slice,
          None => {
            if chunk.recycle {
              self.shared.recycle_buffer(chunk.buf);
            }
            return Err(Error::new(
              Status::GenericFailure,
              "Internal error: stream chunk slice out of bounds",
            ));
          }
        };
        let dst = self.target.as_mut();
        if src.len() > dst.len() {
          if chunk.recycle {
            self.shared.recycle_buffer(chunk.buf);
          }
          return Err(Error::new(
            Status::GenericFailure,
            "Internal error: stream chunk exceeded target buffer length",
          ));
        }
        let written = src.len();
        dst[..written].copy_from_slice(src);
        if chunk.recycle {
          self.shared.recycle_buffer(chunk.buf);
        }
        u32::try_from(written).map_err(|_| {
          Error::new(
            Status::GenericFailure,
            "Stream chunk size exceeds u32::MAX",
          )
        })
      }
    }
  }

  fn finally(self, _env: Env) -> napi::Result<()> {
    // Explicitly drop `self` (and the pinned `target` Buffer napi_ref) on the JS thread.
    drop(self);
    Ok(())
  }
}

#[napi]
pub struct ZipStreamWriter {
  shared: Arc<StreamShared>,
}

impl Drop for ZipStreamWriter {
  fn drop(&mut self) {
    self.shared.abort();
  }
}

#[napi]
impl ZipStreamWriter {
  #[napi(constructor)]
  pub fn new(options: Option<ZipOptions>) -> napi::Result<Self> {
    let config: ZipConfig = match options {
      Some(o) => {
        let mut cfg = validate_config(
          o.level,
          o.store,
          o.buffer_size,
          o.parallel,
          o.skip_missing,
          o.force_zip64,
        )?;
        if o.buffer_size.is_none() {
          cfg.buffer_size = STREAM_DEFAULT_BUFFER_SIZE;
        }
        cfg
      }
      None => {
        let mut cfg = validate_config(None, None, None, None, None, None)?;
        cfg.buffer_size = STREAM_DEFAULT_BUFFER_SIZE;
        cfg
      }
    };
    Ok(Self {
      shared: Arc::new(StreamShared::new(config)),
    })
  }

  #[napi]
  pub fn add_file(&self, name: String, file_path: String, date_ms: Option<f64>) -> napi::Result<()> {
    self.shared.add_file(name, file_path, date_ms)
  }

  #[napi]
  pub fn add_buffer(&self, name: String, data: Buffer, date_ms: Option<f64>) -> napi::Result<()> {
    self.shared.add_buffer(name, data.as_ref(), date_ms)
  }

  #[napi]
  pub fn finalize(&self) -> napi::Result<()> {
    self.shared.finalize()
  }

  #[napi]
  pub fn abort(&self) {
    self.shared.abort();
  }

  #[napi(ts_return_type = "Promise<Buffer | null>")]
  pub fn next_chunk(&self) -> AsyncTask<NextChunkTask> {
    AsyncTask::new(NextChunkTask {
      shared: Arc::clone(&self.shared),
    })
  }

  #[napi(ts_return_type = "Promise<number>")]
  pub fn next_chunk_into(&self, target: Buffer) -> AsyncTask<NextChunkIntoTask> {
    let target_len = target.len();
    AsyncTask::new(NextChunkIntoTask {
      shared: Arc::clone(&self.shared),
      target,
      target_len,
    })
  }
}
