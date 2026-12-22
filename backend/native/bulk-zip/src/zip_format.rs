use std::time::{SystemTime, UNIX_EPOCH};

use napi::{Error, Status};

pub const SIG_LFH: u32 = 0x0403_4b50;
pub const SIG_DD: u32 = 0x0807_4b50;
pub const SIG_CFH: u32 = 0x0201_4b50;
pub const SIG_EOCD: u32 = 0x0605_4b50;
pub const SIG_ZIP64_EOCD: u32 = 0x0606_4b50;
pub const SIG_ZIP64_EOCD_LOC: u32 = 0x0706_4b50;

pub const ZIP64_EXTRA_ID: u16 = 0x0001;
pub const ZIP64_U32_LIMIT: u64 = 0xFFFF_FFFF;
pub const ZIP64_U16_LIMIT: u64 = 0xFFFF;

pub const MIN_VERSION_INITIAL: u16 = 10;
pub const MIN_VERSION_DATA_DESCRIPTOR: u16 = 20;
pub const MIN_VERSION_DEFLATE: u16 = 20;
pub const MIN_VERSION_ZIP64: u16 = 45;
/// Version made by: Unix (3) in high byte, ZIP spec 4.5 (45) in low byte.
pub const VERSION_MADE_BY_UNIX: u16 = (3 << 8) | 45;

pub const FLAG_DATA_DESCRIPTOR: u16 = 0x0008;
pub const FLAG_UTF8: u16 = 0x0800;

pub const METHOD_STORE: u16 = 0;
pub const METHOD_DEFLATE: u16 = 8;

/// (((S_IFDIR | 0o755) << 16) | S_DOS_D)
pub const EXT_FILE_ATTR_DIR: u32 = 1_106_051_088;
/// (((S_IFREG | 0o644) << 16) | S_DOS_A)
pub const EXT_FILE_ATTR_FILE: u32 = 2_175_008_800;

/// 1980-01-01 00:00:00 UTC in MS-DOS packed format.
pub const DOS_MIN: u32 = 0x0021_0000;
/// 2043-12-31 23:59:58 UTC in MS-DOS packed format (matches compress-commons).
pub const DOS_MAX: u32 = 2_141_175_677;

pub const DEFAULT_BUFFER_SIZE: usize = 256 * 1024;
pub const MIN_BUFFER_SIZE: usize = 16 * 1024;
pub const MAX_BUFFER_SIZE: usize = 4 * 1024 * 1024;

/// Fixed overhead margin reserved for DEFLATE block headers when predicting
/// whether a file near 4 GiB could cross ZIP64 boundary.
pub const DEFLATE_OVERHEAD_MARGIN: u64 = 16 * 1024 * 1024;

/// Local file header fixed byte count (excluding name and extra field).
pub const LFH_FIXED_LEN: usize = 30;
/// Size of ZIP64 extra field in a Local File Header (header 4 + uncomp 8 + comp 8).
pub const LFH_ZIP64_EXTRA_LEN: usize = 20;

#[derive(Clone, Debug)]
pub struct ZipConfig {
  pub level: u32,
  pub store: bool,
  pub buffer_size: usize,
  pub parallel: bool,
  pub skip_missing: bool,
  pub force_zip64: bool,
}

impl ZipConfig {
  pub fn effective_method(&self, is_dir: bool) -> u16 {
    if is_dir || self.store || self.level == 0 {
      METHOD_STORE
    } else {
      METHOD_DEFLATE
    }
  }
}

pub fn validate_config(
  level: Option<f64>,
  store: Option<bool>,
  buffer_size: Option<f64>,
  parallel: Option<bool>,
  skip_missing: Option<bool>,
  force_zip64: Option<bool>,
) -> napi::Result<ZipConfig> {
  let lvl = match level {
    None => 0u32,
    Some(v) => {
      if !v.is_finite() || v.fract() != 0.0 || !(0.0..=9.0).contains(&v) {
        return Err(Error::new(
          Status::InvalidArg,
          format!("Invalid compression level {v}; expected integer in 0..=9"),
        ));
      }
      v as u32
    }
  };

  let buf_size = match buffer_size {
    None => DEFAULT_BUFFER_SIZE,
    Some(v) => {
      if !v.is_finite() || v <= 0.0 {
        return Err(Error::new(
          Status::InvalidArg,
          format!("Invalid bufferSize {v}; expected a positive finite number"),
        ));
      }
      let clamped = v.clamp(MIN_BUFFER_SIZE as f64, MAX_BUFFER_SIZE as f64);
      clamped as usize
    }
  };

  Ok(ZipConfig {
    level: lvl,
    store: store.unwrap_or(false),
    buffer_size: buf_size,
    parallel: parallel.unwrap_or(true),
    skip_missing: skip_missing.unwrap_or(false),
    force_zip64: force_zip64.unwrap_or(false),
  })
}

/// Match `archiver`'s double-pass path sanitization:
/// `zip-stream` calls `archiver-utils.sanitizePath` once, and
/// `compress-commons/lib/archivers/zip/zip-archive-entry.js` applies it a second time.
pub fn sanitize_path(filepath: &str) -> String {
  let first = sanitize_path_once(filepath);
  sanitize_path_once(&first)
}

fn sanitize_path_once(filepath: &str) -> String {
  let normalized = normalize_path_keep_trailing(filepath);
  let without_drive = strip_leading_word_colon(&normalized);
  strip_leading_dotdot_or_slash(without_drive).to_owned()
}

/// Sanitize and validate an entry name against `zip-stream` and ZIP header limits.
pub fn sanitize_and_validate_entry_name(raw_name: &str) -> napi::Result<String> {
  let sanitized = sanitize_path(raw_name);
  if sanitized.is_empty() {
    return Err(Error::new(
      Status::InvalidArg,
      format!("entry name must be a non-empty string value (got \"{raw_name}\")"),
    ));
  }
  if sanitized.len() > u16::MAX as usize {
    return Err(Error::new(
      Status::InvalidArg,
      format!(
        "ZIP entry name exceeds 65535 UTF-8 bytes ({} bytes)",
        sanitized.len()
      ),
    ));
  }
  Ok(sanitized)
}

fn normalize_path_keep_trailing(path: &str) -> String {
  if path == "\\" || path == "/" {
    return "/".to_owned();
  }
  if path.len() <= 1 {
    return path.to_owned();
  }

  let bytes = path.as_bytes();
  let (prefix, rest) = if bytes.len() > 4
    && bytes[0] == b'\\'
    && bytes[1] == b'\\'
    && (bytes[2] == b'?' || bytes[2] == b'.')
    && bytes[3] == b'\\'
  {
    ("//", &path[2..])
  } else {
    ("", path)
  };

  let mut out = String::with_capacity(prefix.len() + rest.len());
  out.push_str(prefix);

  let mut prev_sep = false;
  for ch in rest.chars() {
    if ch == '/' || ch == '\\' {
      if !prev_sep {
        out.push('/');
        prev_sep = true;
      }
    } else {
      out.push(ch);
      prev_sep = false;
    }
  }
  out
}

fn strip_leading_word_colon(s: &str) -> &str {
  let bytes = s.as_bytes();
  let mut i = 0;
  while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
    i += 1;
  }
  if i > 0 && i < bytes.len() && bytes[i] == b':' {
    &s[i + 1..]
  } else {
    s
  }
}

fn strip_leading_dotdot_or_slash(mut s: &str) -> &str {
  loop {
    if let Some(rest) = s.strip_prefix("../") {
      s = rest;
    } else if let Some(rest) = s.strip_prefix('/') {
      s = rest;
    } else {
      break;
    }
  }
  s
}

/// Convert a Unix epoch timestamp in milliseconds to packed MS-DOS date/time in UTC,
/// matching `compress-commons/lib/archivers/zip/util.js` `dateToDos`.
pub fn date_ms_to_dos(ms: f64) -> napi::Result<u32> {
  if !ms.is_finite() {
    return Err(Error::new(
      Status::InvalidArg,
      format!("Invalid dateMs {ms}; expected a finite Unix epoch timestamp in milliseconds"),
    ));
  }
  Ok(epoch_ms_to_dos_unchecked(ms))
}

fn epoch_ms_to_dos_unchecked(ms: f64) -> u32 {
  // Fast guard well outside [1980, 2044) so f64 -> i64 cast never overflows or saturates weirdly.
  if ms < 0.0 {
    return DOS_MIN;
  }
  // 2044-01-01T00:00:00Z is 2_335_219_200_000 ms (well inside exact f64 range).
  if ms >= 2_335_219_200_000.0 {
    return DOS_MAX;
  }

  let secs = (ms / 1000.0).floor() as i64;
  epoch_secs_to_dos(secs)
}

fn epoch_secs_to_dos(secs: i64) -> u32 {
  let days = secs.div_euclid(86_400);
  let sod = secs.rem_euclid(86_400) as u32;

  let (year, month, day) = civil_from_days(days);
  if year < 1980 {
    return DOS_MIN;
  }
  if year >= 2044 {
    return DOS_MAX;
  }

  let hour = sod / 3_600;
  let minute = (sod % 3_600) / 60;
  let second = sod % 60;

  (((year - 1980) as u32) << 25)
    | (month << 21)
    | (day << 16)
    | (hour << 11)
    | (minute << 5)
    | (second / 2)
}

/// Howard Hinnant's proleptic Gregorian calendar conversion from days since 1970-01-01.
/// Returns (year, month 1..=12, day 1..=31).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
  let z = z + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z.rem_euclid(146_097) as u64; // [0, 146096]
  let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
  let y = (yoe as i64) + era * 400;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
  let mp = (5 * doy + 2) / 153; // [0, 11]
  let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
  let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
  let year = if m <= 2 { y + 1 } else { y };
  (year, m as u32, d as u32)
}

pub fn system_time_to_dos(time: SystemTime) -> u32 {
  match time.duration_since(UNIX_EPOCH) {
    Ok(dur) => {
      let secs = dur.as_secs();
      // 2044-01-01T00:00:00Z is 2_335_219_200 seconds.
      if secs >= 2_335_219_200 {
        DOS_MAX
      } else {
        epoch_secs_to_dos(secs as i64)
      }
    }
    Err(_) => DOS_MIN,
  }
}

pub fn now_to_dos() -> u32 {
  system_time_to_dos(SystemTime::now())
}

#[derive(Clone, Debug)]
pub struct CentralEntryMeta {
  pub name_bytes: Vec<u8>,
  pub is_dir: bool,
  pub method: u16,
  pub flags: u16,
  pub dos_time: u32,
  pub crc32: u32,
  pub compressed_size: u64,
  pub uncompressed_size: u64,
  pub local_header_offset: u64,
  pub used_zip64_in_lfh: bool,
}

pub fn needs_zip64_lfh_for_size(force_zip64: bool, expected_size: u64, method: u16) -> bool {
  if force_zip64 {
    return true;
  }
  if expected_size >= ZIP64_U32_LIMIT {
    return true;
  }
  if method == METHOD_DEFLATE && expected_size >= ZIP64_U32_LIMIT - DEFLATE_OVERHEAD_MARGIN {
    return true;
  }
  false
}

/// Build a Local File Header.
/// When `zip64_extra` is true, appends a 20-byte ZIP64 extra field containing
/// `(uncompressed_size, compressed_size)` and sets the 32-bit header size fields to `0xFFFFFFFF`.
#[allow(clippy::too_many_arguments)]
pub fn build_local_file_header(
  name_bytes: &[u8],
  method: u16,
  flags: u16,
  dos_time: u32,
  crc32: u32,
  compressed_size: u64,
  uncompressed_size: u64,
  zip64_extra: bool,
) -> napi::Result<Vec<u8>> {
  let name_len = u16::try_from(name_bytes.len()).map_err(|_| {
    Error::new(
      Status::InvalidArg,
      format!(
        "ZIP entry name exceeds 65535 UTF-8 bytes ({} bytes)",
        name_bytes.len()
      ),
    )
  })?;

  let extra_len: u16 = if zip64_extra {
    LFH_ZIP64_EXTRA_LEN as u16
  } else {
    0
  };

  let version_needed = if zip64_extra {
    MIN_VERSION_ZIP64
  } else if (flags & FLAG_DATA_DESCRIPTOR) != 0 {
    MIN_VERSION_DATA_DESCRIPTOR
  } else if method == METHOD_DEFLATE {
    MIN_VERSION_DEFLATE
  } else {
    MIN_VERSION_INITIAL
  };

  let comp32 = if zip64_extra {
    0xFFFF_FFFFu32
  } else {
    u32::try_from(compressed_size).map_err(|_| {
      Error::new(
        Status::GenericFailure,
        "Compressed size overflowed 32-bit header without ZIP64 reservation",
      )
    })?
  };

  let uncomp32 = if zip64_extra {
    0xFFFF_FFFFu32
  } else {
    u32::try_from(uncompressed_size).map_err(|_| {
      Error::new(
        Status::GenericFailure,
        "Uncompressed size overflowed 32-bit header without ZIP64 reservation",
      )
    })?
  };

  let mut buf = Vec::with_capacity(LFH_FIXED_LEN + name_bytes.len() + extra_len as usize);
  buf.extend_from_slice(&SIG_LFH.to_le_bytes());
  buf.extend_from_slice(&version_needed.to_le_bytes());
  buf.extend_from_slice(&flags.to_le_bytes());
  buf.extend_from_slice(&method.to_le_bytes());
  buf.extend_from_slice(&dos_time.to_le_bytes());
  buf.extend_from_slice(&crc32.to_le_bytes());
  buf.extend_from_slice(&comp32.to_le_bytes());
  buf.extend_from_slice(&uncomp32.to_le_bytes());
  buf.extend_from_slice(&name_len.to_le_bytes());
  buf.extend_from_slice(&extra_len.to_le_bytes());
  buf.extend_from_slice(name_bytes);

  if zip64_extra {
    buf.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(&uncompressed_size.to_le_bytes());
    buf.extend_from_slice(&compressed_size.to_le_bytes());
  }

  Ok(buf)
}

/// Build a streaming Data Descriptor (signature + CRC32 + compressed + uncompressed).
/// 16 bytes for standard ZIP, 24 bytes for ZIP64.
pub fn build_data_descriptor(
  crc32: u32,
  compressed_size: u64,
  uncompressed_size: u64,
  zip64: bool,
) -> Vec<u8> {
  if zip64 {
    let mut buf = Vec::with_capacity(24);
    buf.extend_from_slice(&SIG_DD.to_le_bytes());
    buf.extend_from_slice(&crc32.to_le_bytes());
    buf.extend_from_slice(&compressed_size.to_le_bytes());
    buf.extend_from_slice(&uncompressed_size.to_le_bytes());
    buf
  } else {
    let mut buf = Vec::with_capacity(16);
    buf.extend_from_slice(&SIG_DD.to_le_bytes());
    buf.extend_from_slice(&crc32.to_le_bytes());
    buf.extend_from_slice(&(compressed_size as u32).to_le_bytes());
    buf.extend_from_slice(&(uncompressed_size as u32).to_le_bytes());
    buf
  }
}

pub fn build_central_directory_header(entry: &CentralEntryMeta, force_zip64: bool) -> Vec<u8> {
  let need_uncomp = force_zip64 || entry.uncompressed_size >= ZIP64_U32_LIMIT;
  let need_comp = force_zip64 || entry.compressed_size >= ZIP64_U32_LIMIT;
  let need_offset = force_zip64 || entry.local_header_offset >= ZIP64_U32_LIMIT;

  let mut z64_payload_len: usize = 0;
  if need_uncomp {
    z64_payload_len += 8;
  }
  if need_comp {
    z64_payload_len += 8;
  }
  if need_offset {
    z64_payload_len += 8;
  }
  let has_z64 = z64_payload_len > 0;
  let extra_len: u16 = if has_z64 {
    (4 + z64_payload_len) as u16
  } else {
    0
  };

  let version_needed = if has_z64 || entry.used_zip64_in_lfh {
    MIN_VERSION_ZIP64
  } else if (entry.flags & FLAG_DATA_DESCRIPTOR) != 0 {
    MIN_VERSION_DATA_DESCRIPTOR
  } else if entry.method == METHOD_DEFLATE {
    MIN_VERSION_DEFLATE
  } else {
    MIN_VERSION_INITIAL
  };

  let comp32 = if need_comp {
    0xFFFF_FFFFu32
  } else {
    entry.compressed_size as u32
  };
  let uncomp32 = if need_uncomp {
    0xFFFF_FFFFu32
  } else {
    entry.uncompressed_size as u32
  };
  let offset32 = if need_offset {
    0xFFFF_FFFFu32
  } else {
    entry.local_header_offset as u32
  };
  let ext_attr = if entry.is_dir {
    EXT_FILE_ATTR_DIR
  } else {
    EXT_FILE_ATTR_FILE
  };
  let name_len = entry.name_bytes.len() as u16;

  let mut buf = Vec::with_capacity(46 + entry.name_bytes.len() + extra_len as usize);
  buf.extend_from_slice(&SIG_CFH.to_le_bytes());
  buf.extend_from_slice(&VERSION_MADE_BY_UNIX.to_le_bytes());
  buf.extend_from_slice(&version_needed.to_le_bytes());
  buf.extend_from_slice(&entry.flags.to_le_bytes());
  buf.extend_from_slice(&entry.method.to_le_bytes());
  buf.extend_from_slice(&entry.dos_time.to_le_bytes());
  buf.extend_from_slice(&entry.crc32.to_le_bytes());
  buf.extend_from_slice(&comp32.to_le_bytes());
  buf.extend_from_slice(&uncomp32.to_le_bytes());
  buf.extend_from_slice(&name_len.to_le_bytes());
  buf.extend_from_slice(&extra_len.to_le_bytes());
  buf.extend_from_slice(&0u16.to_le_bytes()); // file comment length
  buf.extend_from_slice(&0u16.to_le_bytes()); // disk number start
  buf.extend_from_slice(&0u16.to_le_bytes()); // internal file attributes
  buf.extend_from_slice(&ext_attr.to_le_bytes());
  buf.extend_from_slice(&offset32.to_le_bytes());
  buf.extend_from_slice(&entry.name_bytes);

  if has_z64 {
    buf.extend_from_slice(&ZIP64_EXTRA_ID.to_le_bytes());
    buf.extend_from_slice(&(z64_payload_len as u16).to_le_bytes());
    if need_uncomp {
      buf.extend_from_slice(&entry.uncompressed_size.to_le_bytes());
    }
    if need_comp {
      buf.extend_from_slice(&entry.compressed_size.to_le_bytes());
    }
    if need_offset {
      buf.extend_from_slice(&entry.local_header_offset.to_le_bytes());
    }
  }

  buf
}

/// Build the trailing ZIP64 EOCD + ZIP64 EOCD Locator (when required) and standard 22-byte EOCD.
pub fn build_end_of_central_directory(
  entry_count: u64,
  cd_size: u64,
  cd_offset: u64,
  force_zip64: bool,
) -> Vec<u8> {
  let need_zip64 = force_zip64
    || entry_count >= ZIP64_U16_LIMIT
    || cd_size >= ZIP64_U32_LIMIT
    || cd_offset >= ZIP64_U32_LIMIT;

  let mut buf = Vec::with_capacity(if need_zip64 { 56 + 20 + 22 } else { 22 });

  if need_zip64 {
    let zip64_eocd_offset = cd_offset.saturating_add(cd_size);

    // ZIP64 End of Central Directory Record (56 bytes)
    buf.extend_from_slice(&SIG_ZIP64_EOCD.to_le_bytes());
    buf.extend_from_slice(&44u64.to_le_bytes()); // size of remaining record
    buf.extend_from_slice(&VERSION_MADE_BY_UNIX.to_le_bytes());
    buf.extend_from_slice(&MIN_VERSION_ZIP64.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // number of this disk
    buf.extend_from_slice(&0u32.to_le_bytes()); // disk where CD starts
    buf.extend_from_slice(&entry_count.to_le_bytes());
    buf.extend_from_slice(&entry_count.to_le_bytes());
    buf.extend_from_slice(&cd_size.to_le_bytes());
    buf.extend_from_slice(&cd_offset.to_le_bytes());

    // ZIP64 End of Central Directory Locator (20 bytes)
    buf.extend_from_slice(&SIG_ZIP64_EOCD_LOC.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes()); // disk with ZIP64 EOCD
    buf.extend_from_slice(&zip64_eocd_offset.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes()); // total disks
  }

  let eocd_entries = if need_zip64 || entry_count >= ZIP64_U16_LIMIT {
    0xFFFFu16
  } else {
    entry_count as u16
  };
  let eocd_cd_size = if need_zip64 || cd_size >= ZIP64_U32_LIMIT {
    0xFFFF_FFFFu32
  } else {
    cd_size as u32
  };
  let eocd_cd_offset = if need_zip64 || cd_offset >= ZIP64_U32_LIMIT {
    0xFFFF_FFFFu32
  } else {
    cd_offset as u32
  };

  buf.extend_from_slice(&SIG_EOCD.to_le_bytes());
  buf.extend_from_slice(&0u16.to_le_bytes()); // number of this disk
  buf.extend_from_slice(&0u16.to_le_bytes()); // disk where CD starts
  buf.extend_from_slice(&eocd_entries.to_le_bytes());
  buf.extend_from_slice(&eocd_entries.to_le_bytes());
  buf.extend_from_slice(&eocd_cd_size.to_le_bytes());
  buf.extend_from_slice(&eocd_cd_offset.to_le_bytes());
  buf.extend_from_slice(&0u16.to_le_bytes()); // comment length

  buf
}

/// Build the complete Central Directory + EOCD records as bytes (useful for streaming).
pub fn build_central_directory_bytes(
  entries: &[CentralEntryMeta],
  cd_offset: u64,
  force_zip64: bool,
) -> (Vec<u8>, u64) {
  let mut cd = Vec::with_capacity(entries.len().saturating_mul(64));
  for entry in entries {
    cd.extend_from_slice(&build_central_directory_header(entry, force_zip64));
  }
  let cd_size = cd.len() as u64;
  let eocd = build_end_of_central_directory(entries.len() as u64, cd_size, cd_offset, force_zip64);
  cd.extend_from_slice(&eocd);
  (cd, cd_size)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn test_sanitize_path_parity() {
    assert_eq!(sanitize_path("foo\\bar\\baz.jpg"), "foo/bar/baz.jpg");
    assert_eq!(sanitize_path("foo///bar\\\\baz/"), "foo/bar/baz/");
    assert_eq!(sanitize_path("C:\\Users\\photo.jpg"), "Users/photo.jpg");
    assert_eq!(sanitize_path("file:///etc/passwd"), "etc/passwd");
    assert_eq!(sanitize_path("../../secret.txt"), "secret.txt");
    assert_eq!(sanitize_path("/../../a//b/"), "a/b/");
    assert_eq!(sanitize_path("../../C:\\dir\\\\sub/"), "dir/sub/");
    assert_eq!(sanitize_path("a:b:c.jpg"), "c.jpg");
    assert_eq!(sanitize_path("a:b:c:d.jpg"), "c:d.jpg");
    assert_eq!(sanitize_path("\\"), "");
    assert_eq!(sanitize_path("/"), "");
    assert_eq!(sanitize_path(""), "");
    assert_eq!(sanitize_path("a"), "a");
    assert_eq!(sanitize_path("../"), "");
    assert_eq!(sanitize_path("/../"), "");
    assert_eq!(sanitize_path("C:"), "");
    assert_eq!(sanitize_path("C:/"), "");
    assert_eq!(sanitize_path("\\\\?\\C:\\foo\\bar"), "?/C:/foo/bar");
    assert_eq!(sanitize_path("a/../b.jpg"), "a/../b.jpg");
    assert!(sanitize_and_validate_entry_name("").is_err());
    assert!(sanitize_and_validate_entry_name("../").is_err());
    assert!(sanitize_and_validate_entry_name("C:/").is_err());
  }

  #[test]
  fn test_system_time_to_dos_exact_integer_secs() {
    let t = UNIX_EPOCH + std::time::Duration::new(1_718_459_130, 999_999_999);
    // 1_718_459_130 = 2024-06-15 13:45:30 UTC (sub-second 0.999999999 must not round to :32)
    let expected = ((2024u32 - 1980) << 25) | (6 << 21) | (15 << 16) | (13 << 11) | (45 << 5) | 15;
    assert_eq!(system_time_to_dos(t), expected);
    // Exact boundary at 2044-01-01 00:00:00 UTC
    assert_eq!(system_time_to_dos(UNIX_EPOCH + std::time::Duration::new(2_335_219_200, 0)), DOS_MAX);
  }

  #[test]
  fn test_date_to_dos_parity() {
    // Before 1980
    assert_eq!(epoch_ms_to_dos_unchecked(0.0), DOS_MIN);
    assert_eq!(epoch_ms_to_dos_unchecked(-1000.0), DOS_MIN);
    assert_eq!(epoch_ms_to_dos_unchecked(315_532_799_999.0), DOS_MIN);
    // 1980-01-01 00:00:00 UTC
    assert_eq!(epoch_ms_to_dos_unchecked(315_532_800_000.0), DOS_MIN);
    // 2043-12-31 23:59:58 UTC
    let expected_max =
      ((2043u32 - 1980) << 25) | (12 << 21) | (31 << 16) | (23 << 11) | (59 << 5) | 29;
    assert_eq!(expected_max, DOS_MAX);
    assert_eq!(epoch_ms_to_dos_unchecked(2_335_219_199_000.0), DOS_MAX);
    assert_eq!(epoch_ms_to_dos_unchecked(2_335_219_200_000.0), DOS_MAX);
    assert_eq!(epoch_ms_to_dos_unchecked(9_000_000_000_000.0), DOS_MAX);
    // 2024-06-15 13:45:30 UTC
    let ms_2024 = (19_889i64 * 86_400 + 13 * 3600 + 45 * 60 + 30) * 1000;
    let expected_2024 =
      ((2024u32 - 1980) << 25) | (6 << 21) | (15 << 16) | (13 << 11) | (45 << 5) | 15;
    assert_eq!(epoch_ms_to_dos_unchecked(ms_2024 as f64), expected_2024);
    assert!(date_ms_to_dos(f64::NAN).is_err());
    assert!(date_ms_to_dos(f64::INFINITY).is_err());
  }

  #[test]
  fn test_empty_eocd_is_22_bytes() {
    let eocd = build_end_of_central_directory(0, 0, 0, false);
    assert_eq!(eocd.len(), 22);
    assert_eq!(&eocd[0..4], &SIG_EOCD.to_le_bytes());
  }

  #[test]
  fn test_zip64_eocd_len() {
    let eocd = build_end_of_central_directory(0, 0, 0, true);
    assert_eq!(eocd.len(), 56 + 20 + 22);
    assert_eq!(&eocd[0..4], &SIG_ZIP64_EOCD.to_le_bytes());
  }
}
