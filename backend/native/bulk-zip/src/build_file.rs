use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crc32fast::Hasher;
use flate2::write::DeflateEncoder;
use flate2::Compression;
use napi::{Error, Status};
use rayon::prelude::*;

use crate::zip_format::{
  build_central_directory_header, build_end_of_central_directory, build_local_file_header,
  date_ms_to_dos, needs_zip64_lfh_for_size, now_to_dos, sanitize_and_validate_entry_name,
  system_time_to_dos, CentralEntryMeta, ZipConfig, FLAG_UTF8, METHOD_DEFLATE, METHOD_STORE,
  ZIP64_U32_LIMIT,
};

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Individual files larger than this are streamed directly rather than buffered for parallel deflate.
const PARALLEL_MAX_ENTRY_BYTES: u64 = 16 * 1024 * 1024;
/// Maximum combined uncompressed bytes held in a single parallel compression batch.
const PARALLEL_BATCH_MAX_BYTES: u64 = 64 * 1024 * 1024;

pub enum PreparedPayload<'a> {
  File(&'a Path),
  Buffer(&'a [u8]),
}

pub struct PreparedEntry<'a> {
  pub name: String,
  pub name_bytes: Vec<u8>,
  pub is_dir: bool,
  pub payload: PreparedPayload<'a>,
  pub explicit_dos_time: Option<u32>,
  pub photo_id: Option<f64>,
}

pub struct BuiltEntryRecord {
  pub name: String,
  pub offset: f64,
  pub end_offset: f64,
  pub size: f64,
  pub compressed_size: f64,
  pub crc32: u32,
  pub photo_id: Option<f64>,
}

pub struct BuiltSkippedEntry {
  pub name: String,
  pub error: String,
}

pub struct BuiltZipResult {
  pub total_bytes: f64,
  pub entry_count: u32,
  pub central_directory_offset: f64,
  pub entries: Vec<BuiltEntryRecord>,
  pub skipped: Vec<BuiltSkippedEntry>,
}

/// Removes the output file on drop unless `commit()` is called.
struct OutputCleanup {
  path: PathBuf,
  committed: bool,
}

impl OutputCleanup {
  fn new(path: PathBuf) -> Self {
    Self {
      path,
      committed: false,
    }
  }

  fn commit(&mut self) {
    self.committed = true;
  }
}

impl Drop for OutputCleanup {
  fn drop(&mut self) {
    if !self.committed {
      let _ = fs::remove_file(&self.path);
    }
  }
}

struct CountingWriter<'a, W: Write> {
  inner: &'a mut W,
  written: u64,
}

impl<'a, W: Write> Write for CountingWriter<'a, W> {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    let n = self.inner.write(buf)?;
    self.written = self.written.saturating_add(n as u64);
    Ok(n)
  }

  fn flush(&mut self) -> io::Result<()> {
    self.inner.flush()
  }
}

pub fn validate_entry<'a>(
  raw_name: &str,
  path: Option<&'a Path>,
  data: Option<&'a [u8]>,
  date_ms: Option<f64>,
  photo_id: Option<f64>,
) -> napi::Result<PreparedEntry<'a>> {
  let payload = match (path, data) {
    (Some(p), None) => PreparedPayload::File(p),
    (None, Some(b)) => PreparedPayload::Buffer(b),
    (Some(_), Some(_)) => {
      return Err(Error::new(
        Status::InvalidArg,
        format!("ZIP entry \"{raw_name}\" must specify either path or data, not both"),
      ));
    }
    (None, None) => {
      return Err(Error::new(
        Status::InvalidArg,
        format!("ZIP entry \"{raw_name}\" must specify either path or data"),
      ));
    }
  };

  let explicit_dos_time = match date_ms {
    Some(ms) => Some(date_ms_to_dos(ms)?),
    None => None,
  };

  let sanitized = sanitize_and_validate_entry_name(raw_name)?;
  let is_dir = sanitized.ends_with('/');
  let name_bytes = sanitized.as_bytes().to_vec();

  Ok(PreparedEntry {
    name: sanitized,
    name_bytes,
    is_dir,
    payload,
    explicit_dos_time,
    photo_id,
  })
}

fn open_sibling_temp_file(output_path: &Path) -> napi::Result<(PathBuf, File)> {
  let parent = match output_path.parent() {
    Some(p) if !p.as_os_str().is_empty() => p,
    _ => Path::new("."),
  };
  let file_name = output_path
    .file_name()
    .and_then(|s| s.to_str())
    .unwrap_or("archive.zip");
  let pid = std::process::id();

  for _ in 0..64 {
    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.{pid}.{seq}.tmp"));
    match OpenOptions::new()
      .write(true)
      .create_new(true)
      .open(&tmp_path)
    {
      Ok(file) => return Ok((tmp_path, file)),
      Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
      Err(err) => {
        return Err(Error::new(
          Status::GenericFailure,
          format!(
            "Failed to create temporary ZIP file \"{}\": {err}",
            tmp_path.display()
          ),
        ));
      }
    }
  }

  Err(Error::new(
    Status::GenericFailure,
    format!(
      "Failed to allocate unique temporary ZIP file for \"{}\"",
      output_path.display()
    ),
  ))
}

pub fn build_zip_file<'a>(
  output_path: &Path,
  entries: Vec<PreparedEntry<'a>>,
  config: &ZipConfig,
) -> napi::Result<BuiltZipResult> {
  if output_path.is_dir() {
    return Err(Error::new(
      Status::InvalidArg,
      format!("ZIP output path \"{}\" is a directory", output_path.display()),
    ));
  }

  let (tmp_path, file) = open_sibling_temp_file(output_path)?;
  let mut cleanup = OutputCleanup::new(tmp_path.clone());
  let mut writer = BufWriter::with_capacity(config.buffer_size, file);
  let mut offset: u64 = 0;

  let mut central_entries: Vec<CentralEntryMeta> = Vec::with_capacity(entries.len());
  let mut records: Vec<BuiltEntryRecord> = Vec::with_capacity(entries.len());
  let mut skipped: Vec<BuiltSkippedEntry> = Vec::new();

  let use_parallel =
    config.parallel && !config.store && config.level > 0 && entries.len() > 1;

  if use_parallel {
    let max_batch_entries = (rayon::current_num_threads() * 2).clamp(4, 32);
    let mut batch: Vec<(PreparedEntry<'a>, Option<u64>, Option<u32>)> =
      Vec::with_capacity(max_batch_entries);
    let mut batch_bytes: u64 = 0;

    for entry in entries {
      if entry.is_dir {
        flush_parallel_batch(
          &mut batch,
          &mut writer,
          &mut offset,
          config,
          &mut central_entries,
          &mut records,
          &mut skipped,
        )?;
        batch_bytes = 0;
        write_dir_entry(
          &entry,
          &mut writer,
          &mut offset,
          config,
          &mut central_entries,
          &mut records,
          &mut skipped,
        )?;
        continue;
      }

      match &entry.payload {
        PreparedPayload::Buffer(data) => {
          let len = data.len() as u64;
          if len > PARALLEL_MAX_ENTRY_BYTES {
            flush_parallel_batch(
              &mut batch,
              &mut writer,
              &mut offset,
              config,
              &mut central_entries,
              &mut records,
              &mut skipped,
            )?;
            batch_bytes = 0;
            write_single_entry(
              &entry,
              &mut writer,
              &mut offset,
              config,
              &mut central_entries,
              &mut records,
              &mut skipped,
            )?;
          } else {
            if !batch.is_empty()
              && (batch.len() >= max_batch_entries
                || batch_bytes.saturating_add(len) > PARALLEL_BATCH_MAX_BYTES)
            {
              flush_parallel_batch(
                &mut batch,
                &mut writer,
                &mut offset,
                config,
                &mut central_entries,
                &mut records,
                &mut skipped,
              )?;
              batch_bytes = 0;
            }
            batch_bytes = batch_bytes.saturating_add(len);
            batch.push((entry, Some(len), None));
          }
        }
        PreparedPayload::File(path) => match fs::metadata(path) {
          Ok(meta) => {
            let len = meta.len();
            let dos_from_meta = meta.modified().ok().map(system_time_to_dos);
            if len > PARALLEL_MAX_ENTRY_BYTES {
              flush_parallel_batch(
                &mut batch,
                &mut writer,
                &mut offset,
                config,
                &mut central_entries,
                &mut records,
                &mut skipped,
              )?;
              batch_bytes = 0;
              write_single_entry(
                &entry,
                &mut writer,
                &mut offset,
                config,
                &mut central_entries,
                &mut records,
                &mut skipped,
              )?;
            } else {
              if !batch.is_empty()
                && (batch.len() >= max_batch_entries
                  || batch_bytes.saturating_add(len) > PARALLEL_BATCH_MAX_BYTES)
              {
                flush_parallel_batch(
                  &mut batch,
                  &mut writer,
                  &mut offset,
                  config,
                  &mut central_entries,
                  &mut records,
                  &mut skipped,
                )?;
                batch_bytes = 0;
              }
              batch_bytes = batch_bytes.saturating_add(len);
              batch.push((entry, Some(len), dos_from_meta));
            }
          }
          Err(err) => {
            if config.skip_missing {
              flush_parallel_batch(
                &mut batch,
                &mut writer,
                &mut offset,
                config,
                &mut central_entries,
                &mut records,
                &mut skipped,
              )?;
              batch_bytes = 0;
              skipped.push(BuiltSkippedEntry {
                name: entry.name,
                error: err.to_string(),
              });
            } else {
              return Err(Error::new(
                Status::GenericFailure,
                format!("Failed to stat \"{}\": {err}", path.display()),
              ));
            }
          }
        },
      }
    }

    flush_parallel_batch(
      &mut batch,
      &mut writer,
      &mut offset,
      config,
      &mut central_entries,
      &mut records,
      &mut skipped,
    )?;
  } else {
    for entry in &entries {
      if entry.is_dir {
        write_dir_entry(
          entry,
          &mut writer,
          &mut offset,
          config,
          &mut central_entries,
          &mut records,
          &mut skipped,
        )?;
      } else {
        write_single_entry(
          entry,
          &mut writer,
          &mut offset,
          config,
          &mut central_entries,
          &mut records,
          &mut skipped,
        )?;
      }
    }
  }

  let cd_offset = offset;
  let mut cd_size: u64 = 0;
  for meta in &central_entries {
    let cfh = build_central_directory_header(meta, config.force_zip64);
    writer.write_all(&cfh).map_err(io_err)?;
    cd_size = cd_size.saturating_add(cfh.len() as u64);
  }
  offset = offset.saturating_add(cd_size);

  let eocd = build_end_of_central_directory(
    central_entries.len() as u64,
    cd_size,
    cd_offset,
    config.force_zip64,
  );
  writer.write_all(&eocd).map_err(io_err)?;
  offset = offset.saturating_add(eocd.len() as u64);

  writer.flush().map_err(io_err)?;
  let inner_file = writer.into_inner().map_err(|e| io_err(e.into_error()))?;
  drop(inner_file);

  fs::rename(&tmp_path, output_path).map_err(|e| {
    Error::new(
      Status::GenericFailure,
      format!(
        "Failed to rename temporary ZIP \"{}\" to \"{}\": {e}",
        tmp_path.display(),
        output_path.display()
      ),
    )
  })?;
  cleanup.commit();

  Ok(BuiltZipResult {
    total_bytes: offset as f64,
    entry_count: central_entries.len() as u32,
    central_directory_offset: cd_offset as f64,
    entries: records,
    skipped,
  })
}

enum ParallelOutcome {
  Compressed {
    name: String,
    name_bytes: Vec<u8>,
    dos_time: u32,
    crc32: u32,
    uncompressed_size: u64,
    compressed_data: Vec<u8>,
    photo_id: Option<f64>,
  },
  Skipped {
    name: String,
    error: String,
  },
}

fn flush_parallel_batch<'a>(
  batch: &mut Vec<(PreparedEntry<'a>, Option<u64>, Option<u32>)>,
  writer: &mut BufWriter<File>,
  offset: &mut u64,
  config: &ZipConfig,
  central_entries: &mut Vec<CentralEntryMeta>,
  records: &mut Vec<BuiltEntryRecord>,
  skipped: &mut Vec<BuiltSkippedEntry>,
) -> napi::Result<()> {
  if batch.is_empty() {
    return Ok(());
  }

  let items = std::mem::take(batch);
  let level = config.level;
  let skip_missing = config.skip_missing;

  let outcomes: Vec<napi::Result<ParallelOutcome>> = items
    .into_par_iter()
    .map(|(entry, known_size, meta_dos)| {
      compress_entry_in_memory(entry, known_size, meta_dos, level, skip_missing)
    })
    .collect();

  for outcome in outcomes {
    match outcome? {
      ParallelOutcome::Skipped { name, error } => {
        skipped.push(BuiltSkippedEntry { name, error });
      }
      ParallelOutcome::Compressed {
        name,
        name_bytes,
        dos_time,
        crc32,
        uncompressed_size,
        compressed_data,
        photo_id,
      } => {
        let compressed_size = compressed_data.len() as u64;
        let local_header_offset = *offset;
        let zip64_lfh = config.force_zip64
          || uncompressed_size >= ZIP64_U32_LIMIT
          || compressed_size >= ZIP64_U32_LIMIT;
        let lfh = build_local_file_header(
          &name_bytes,
          METHOD_DEFLATE,
          FLAG_UTF8,
          dos_time,
          crc32,
          compressed_size,
          uncompressed_size,
          zip64_lfh,
        )?;
        writer.write_all(&lfh).map_err(io_err)?;
        writer.write_all(&compressed_data).map_err(io_err)?;
        let end_offset = local_header_offset
          .saturating_add(lfh.len() as u64)
          .saturating_add(compressed_size);
        *offset = end_offset;

        central_entries.push(CentralEntryMeta {
          name_bytes,
          is_dir: false,
          method: METHOD_DEFLATE,
          flags: FLAG_UTF8,
          dos_time,
          crc32,
          compressed_size,
          uncompressed_size,
          local_header_offset,
          used_zip64_in_lfh: zip64_lfh,
        });
        records.push(BuiltEntryRecord {
          name,
          offset: local_header_offset as f64,
          end_offset: end_offset as f64,
          size: uncompressed_size as f64,
          compressed_size: compressed_size as f64,
          crc32,
          photo_id,
        });
      }
    }
  }

  Ok(())
}

fn compress_entry_in_memory<'a>(
  entry: PreparedEntry<'a>,
  known_size: Option<u64>,
  meta_dos: Option<u32>,
  level: u32,
  skip_missing: bool,
) -> napi::Result<ParallelOutcome> {
  match entry.payload {
    PreparedPayload::Buffer(bytes) => {
      let dos_time = entry.explicit_dos_time.unwrap_or_else(now_to_dos);
      let mut hasher = Hasher::new();
      hasher.update(bytes);
      let crc32 = hasher.finalize();
      let uncompressed_size = bytes.len() as u64;

      let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(level));
      encoder.write_all(bytes).map_err(io_err)?;
      let compressed_data = encoder.finish().map_err(io_err)?;

      Ok(ParallelOutcome::Compressed {
        name: entry.name,
        name_bytes: entry.name_bytes,
        dos_time,
        crc32,
        uncompressed_size,
        compressed_data,
        photo_id: entry.photo_id,
      })
    }
    PreparedPayload::File(path) => {
      let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
          if skip_missing {
            return Ok(ParallelOutcome::Skipped {
              name: entry.name,
              error: err.to_string(),
            });
          }
          return Err(Error::new(
            Status::GenericFailure,
            format!("Failed to open \"{}\": {err}", path.display()),
          ));
        }
      };

      let dos_time = entry.explicit_dos_time.unwrap_or_else(|| {
        meta_dos
          .or_else(|| {
            file
              .metadata()
              .ok()
              .and_then(|m| m.modified().ok())
              .map(system_time_to_dos)
          })
          .unwrap_or_else(now_to_dos)
      });

      let cap = known_size.unwrap_or(64 * 1024).min(PARALLEL_MAX_ENTRY_BYTES) as usize;
      let mut encoder = DeflateEncoder::new(Vec::with_capacity(cap.min(256 * 1024)), Compression::new(level));
      let mut hasher = Hasher::new();
      let mut read_buf = vec![0u8; 64 * 1024];
      let mut uncompressed_size: u64 = 0;

      loop {
        let n = match file.read(&mut read_buf) {
          Ok(0) => break,
          Ok(n) => n,
          Err(err) => {
            if skip_missing {
              return Ok(ParallelOutcome::Skipped {
                name: entry.name,
                error: err.to_string(),
              });
            }
            return Err(Error::new(
              Status::GenericFailure,
              format!("Failed to read \"{}\": {err}", path.display()),
            ));
          }
        };
        let chunk = &read_buf[..n];
        hasher.update(chunk);
        encoder.write_all(chunk).map_err(io_err)?;
        uncompressed_size = uncompressed_size.saturating_add(n as u64);
      }

      let compressed_data = encoder.finish().map_err(io_err)?;
      Ok(ParallelOutcome::Compressed {
        name: entry.name,
        name_bytes: entry.name_bytes,
        dos_time,
        crc32: hasher.finalize(),
        uncompressed_size,
        compressed_data,
        photo_id: entry.photo_id,
      })
    }
  }
}

fn write_dir_entry<'a>(
  entry: &PreparedEntry<'a>,
  writer: &mut BufWriter<File>,
  offset: &mut u64,
  config: &ZipConfig,
  central_entries: &mut Vec<CentralEntryMeta>,
  records: &mut Vec<BuiltEntryRecord>,
  skipped: &mut Vec<BuiltSkippedEntry>,
) -> napi::Result<()> {
  let dos_time = match (entry.explicit_dos_time, &entry.payload) {
    (Some(dt), _) => dt,
    (None, PreparedPayload::Buffer(_)) => now_to_dos(),
    (None, PreparedPayload::File(path)) => match fs::metadata(path) {
      Ok(meta) => meta.modified().map(system_time_to_dos).unwrap_or_else(|_| now_to_dos()),
      Err(err) => {
        if config.skip_missing {
          skipped.push(BuiltSkippedEntry {
            name: entry.name.clone(),
            error: err.to_string(),
          });
          return Ok(());
        }
        return Err(Error::new(
          Status::GenericFailure,
          format!("Failed to stat directory \"{}\": {err}", path.display()),
        ));
      }
    },
  };

  let local_header_offset = *offset;
  let zip64_lfh = config.force_zip64;
  let lfh = build_local_file_header(
    &entry.name_bytes,
    METHOD_STORE,
    FLAG_UTF8,
    dos_time,
    0,
    0,
    0,
    zip64_lfh,
  )?;
  writer.write_all(&lfh).map_err(io_err)?;
  let end_offset = local_header_offset.saturating_add(lfh.len() as u64);
  *offset = end_offset;

  central_entries.push(CentralEntryMeta {
    name_bytes: entry.name_bytes.clone(),
    is_dir: true,
    method: METHOD_STORE,
    flags: FLAG_UTF8,
    dos_time,
    crc32: 0,
    compressed_size: 0,
    uncompressed_size: 0,
    local_header_offset,
    used_zip64_in_lfh: zip64_lfh,
  });
  records.push(BuiltEntryRecord {
    name: entry.name.clone(),
    offset: local_header_offset as f64,
    end_offset: end_offset as f64,
    size: 0.0,
    compressed_size: 0.0,
    crc32: 0,
    photo_id: entry.photo_id,
  });
  Ok(())
}

fn write_single_entry<'a>(
  entry: &PreparedEntry<'a>,
  writer: &mut BufWriter<File>,
  offset: &mut u64,
  config: &ZipConfig,
  central_entries: &mut Vec<CentralEntryMeta>,
  records: &mut Vec<BuiltEntryRecord>,
  skipped: &mut Vec<BuiltSkippedEntry>,
) -> napi::Result<()> {
  let method = config.effective_method(false);

  match &entry.payload {
    PreparedPayload::Buffer(bytes) => {
      let bytes = *bytes;
      let dos_time = entry.explicit_dos_time.unwrap_or_else(now_to_dos);
      let mut hasher = Hasher::new();
      hasher.update(bytes);
      let crc32 = hasher.finalize();
      let uncompressed_size = bytes.len() as u64;
      let local_header_offset = *offset;

      if method == METHOD_STORE {
        let compressed_size = uncompressed_size;
        let zip64_lfh = config.force_zip64 || uncompressed_size >= ZIP64_U32_LIMIT;
        let lfh = build_local_file_header(
          &entry.name_bytes,
          METHOD_STORE,
          FLAG_UTF8,
          dos_time,
          crc32,
          compressed_size,
          uncompressed_size,
          zip64_lfh,
        )?;
        writer.write_all(&lfh).map_err(io_err)?;
        writer.write_all(bytes).map_err(io_err)?;
        let end_offset = local_header_offset
          .saturating_add(lfh.len() as u64)
          .saturating_add(compressed_size);
        *offset = end_offset;

        central_entries.push(CentralEntryMeta {
          name_bytes: entry.name_bytes.clone(),
          is_dir: false,
          method: METHOD_STORE,
          flags: FLAG_UTF8,
          dos_time,
          crc32,
          compressed_size,
          uncompressed_size,
          local_header_offset,
          used_zip64_in_lfh: zip64_lfh,
        });
        records.push(BuiltEntryRecord {
          name: entry.name.clone(),
          offset: local_header_offset as f64,
          end_offset: end_offset as f64,
          size: uncompressed_size as f64,
          compressed_size: compressed_size as f64,
          crc32,
          photo_id: entry.photo_id,
        });
      } else {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::new(config.level));
        encoder.write_all(bytes).map_err(io_err)?;
        let compressed = encoder.finish().map_err(io_err)?;
        let compressed_size = compressed.len() as u64;
        let zip64_lfh = config.force_zip64
          || uncompressed_size >= ZIP64_U32_LIMIT
          || compressed_size >= ZIP64_U32_LIMIT;
        let lfh = build_local_file_header(
          &entry.name_bytes,
          METHOD_DEFLATE,
          FLAG_UTF8,
          dos_time,
          crc32,
          compressed_size,
          uncompressed_size,
          zip64_lfh,
        )?;
        writer.write_all(&lfh).map_err(io_err)?;
        writer.write_all(&compressed).map_err(io_err)?;
        let end_offset = local_header_offset
          .saturating_add(lfh.len() as u64)
          .saturating_add(compressed_size);
        *offset = end_offset;

        central_entries.push(CentralEntryMeta {
          name_bytes: entry.name_bytes.clone(),
          is_dir: false,
          method: METHOD_DEFLATE,
          flags: FLAG_UTF8,
          dos_time,
          crc32,
          compressed_size,
          uncompressed_size,
          local_header_offset,
          used_zip64_in_lfh: zip64_lfh,
        });
        records.push(BuiltEntryRecord {
          name: entry.name.clone(),
          offset: local_header_offset as f64,
          end_offset: end_offset as f64,
          size: uncompressed_size as f64,
          compressed_size: compressed_size as f64,
          crc32,
          photo_id: entry.photo_id,
        });
      }
    }
    PreparedPayload::File(path) => {
      let mut src = match File::open(path) {
        Ok(f) => f,
        Err(err) => {
          if config.skip_missing {
            skipped.push(BuiltSkippedEntry {
              name: entry.name.clone(),
              error: err.to_string(),
            });
            return Ok(());
          }
          return Err(Error::new(
            Status::GenericFailure,
            format!("Failed to open \"{}\": {err}", path.display()),
          ));
        }
      };

      let meta = match src.metadata() {
        Ok(m) => m,
        Err(err) => {
          if config.skip_missing {
            skipped.push(BuiltSkippedEntry {
              name: entry.name.clone(),
              error: err.to_string(),
            });
            return Ok(());
          }
          return Err(Error::new(
            Status::GenericFailure,
            format!("Failed to stat \"{}\": {err}", path.display()),
          ));
        }
      };

      let dos_time = entry.explicit_dos_time.unwrap_or_else(|| {
        meta
          .modified()
          .map(system_time_to_dos)
          .unwrap_or_else(|_| now_to_dos())
      });

      let expected_size = meta.len();
      let zip64_lfh = needs_zip64_lfh_for_size(config.force_zip64, expected_size, method);
      let local_header_offset = *offset;

      let placeholder_lfh = build_local_file_header(
        &entry.name_bytes,
        method,
        FLAG_UTF8,
        dos_time,
        0,
        0,
        0,
        zip64_lfh,
      )?;
      let lfh_len = placeholder_lfh.len() as u64;
      writer.write_all(&placeholder_lfh).map_err(io_err)?;

      let mut read_buf = vec![0u8; config.buffer_size];
      let mut hasher = Hasher::new();
      let mut uncompressed_size: u64 = 0;

      let compressed_size = if method == METHOD_STORE {
        let mut read_err: Option<io::Error> = None;
        loop {
          match src.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => {
              let chunk = &read_buf[..n];
              hasher.update(chunk);
              writer.write_all(chunk).map_err(io_err)?;
              uncompressed_size = uncompressed_size.saturating_add(n as u64);
            }
            Err(err) => {
              read_err = Some(err);
              break;
            }
          }
        }
        if let Some(err) = read_err {
          if config.skip_missing {
            rollback_output(writer, local_header_offset)?;
            skipped.push(BuiltSkippedEntry {
              name: entry.name.clone(),
              error: err.to_string(),
            });
            return Ok(());
          }
          return Err(Error::new(
            Status::GenericFailure,
            format!("Failed to read \"{}\": {err}", path.display()),
          ));
        }
        uncompressed_size
      } else {
        let counting = CountingWriter {
          inner: writer,
          written: 0,
        };
        let mut encoder = DeflateEncoder::new(counting, Compression::new(config.level));
        let mut read_err: Option<io::Error> = None;
        loop {
          match src.read(&mut read_buf) {
            Ok(0) => break,
            Ok(n) => {
              let chunk = &read_buf[..n];
              hasher.update(chunk);
              encoder.write_all(chunk).map_err(io_err)?;
              uncompressed_size = uncompressed_size.saturating_add(n as u64);
            }
            Err(err) => {
              read_err = Some(err);
              break;
            }
          }
        }
        if let Some(err) = read_err {
          drop(encoder);
          if config.skip_missing {
            rollback_output(writer, local_header_offset)?;
            skipped.push(BuiltSkippedEntry {
              name: entry.name.clone(),
              error: err.to_string(),
            });
            return Ok(());
          }
          return Err(Error::new(
            Status::GenericFailure,
            format!("Failed to read \"{}\": {err}", path.display()),
          ));
        }
        let finished = encoder.finish().map_err(io_err)?;
        finished.written
      };

      let crc32 = hasher.finalize();
      let end_offset = local_header_offset
        .saturating_add(lfh_len)
        .saturating_add(compressed_size);

      let final_lfh = build_local_file_header(
        &entry.name_bytes,
        method,
        FLAG_UTF8,
        dos_time,
        crc32,
        compressed_size,
        uncompressed_size,
        zip64_lfh,
      )?;

      writer.flush().map_err(io_err)?;
      let raw_file = writer.get_mut();
      raw_file
        .seek(SeekFrom::Start(local_header_offset))
        .map_err(io_err)?;
      raw_file.write_all(&final_lfh).map_err(io_err)?;
      raw_file
        .seek(SeekFrom::Start(end_offset))
        .map_err(io_err)?;

      *offset = end_offset;

      central_entries.push(CentralEntryMeta {
        name_bytes: entry.name_bytes.clone(),
        is_dir: false,
        method,
        flags: FLAG_UTF8,
        dos_time,
        crc32,
        compressed_size,
        uncompressed_size,
        local_header_offset,
        used_zip64_in_lfh: zip64_lfh,
      });
      records.push(BuiltEntryRecord {
        name: entry.name.clone(),
        offset: local_header_offset as f64,
        end_offset: end_offset as f64,
        size: uncompressed_size as f64,
        compressed_size: compressed_size as f64,
        crc32,
        photo_id: entry.photo_id,
      });
    }
  }

  Ok(())
}

fn rollback_output(writer: &mut BufWriter<File>, offset: u64) -> napi::Result<()> {
  writer.flush().map_err(io_err)?;
  let file = writer.get_mut();
  file.set_len(offset).map_err(io_err)?;
  file.seek(SeekFrom::Start(offset)).map_err(io_err)?;
  Ok(())
}

fn io_err(err: io::Error) -> Error {
  Error::new(Status::GenericFailure, format!("ZIP I/O error: {err}"))
}
