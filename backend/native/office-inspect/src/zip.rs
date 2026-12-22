use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use flate2::read::DeflateDecoder;

use crate::error::{encrypted, not_valid, too_complex, InspectErr};

const LFH_SIG: u32 = 0x0403_4b50;
const CDH_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const ZIP64_LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EOCD_SIG: u32 = 0x0606_4b50;

const EOCD_FIXED_LEN: usize = 22;
const MAX_COMMENT_LEN: u64 = 65_535;
const LFH_FIXED_LEN: usize = 30;
const CDH_FIXED_LEN: usize = 46;
const ZIP64_LOCATOR_LEN: usize = 20;
const ZIP64_EOCD_FIXED_LEN: usize = 56;

const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_STRONG_ENCRYPTED: u16 = 0x0040;

const METHOD_STORE: u16 = 0;
const METHOD_DEFLATE: u16 = 8;

const ERR_INVALID_DOC: &str = "The file is not a valid document of this type";
const ERR_ENCRYPTED: &str = "Password-protected documents cannot be uploaded";
const ERR_TOO_MANY: &str = "The document has too many parts to check";
const ERR_PART_TOO_LARGE: &str = "A part of the document is too large to check";

#[derive(Debug, Clone)]
pub struct ZipEntry {
  pub name: String,
  pub encrypted: bool,
  pub is_directory: bool,
  pub method: u16,
  pub comp_size: u64,
  pub uncomp_size: u64,
  pub local_header_offset: u64,
}

pub struct ZipArchive {
  file: File,
  file_len: u64,
  pub first_entry_name: String,
  pub entries: Vec<ZipEntry>,
  by_name: HashMap<String, usize>,
}

fn read_u16(buf: &[u8], offset: usize) -> Option<u16> {
  let slice = buf.get(offset..offset.checked_add(2)?)?;
  Some(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(buf: &[u8], offset: usize) -> Option<u32> {
  let slice = buf.get(offset..offset.checked_add(4)?)?;
  Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn read_u64(buf: &[u8], offset: usize) -> Option<u64> {
  let slice = buf.get(offset..offset.checked_add(8)?)?;
  Some(u64::from_le_bytes([
    slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
  ]))
}

fn map_io_err(_: io::Error) -> InspectErr {
  not_valid(ERR_INVALID_DOC)
}

fn read_first_entry(file: &mut File, file_len: u64) -> Result<String, InspectErr> {
  if file_len < LFH_FIXED_LEN as u64 {
    return Err(not_valid(ERR_INVALID_DOC));
  }
  file.seek(SeekFrom::Start(0)).map_err(map_io_err)?;
  let mut head = [0u8; LFH_FIXED_LEN];
  file.read_exact(&mut head).map_err(map_io_err)?;
  if read_u32(&head, 0) != Some(LFH_SIG) {
    return Err(not_valid(ERR_INVALID_DOC));
  }
  let name_len = read_u16(&head, 26).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as usize;
  let end = (LFH_FIXED_LEN as u64)
    .checked_add(name_len as u64)
    .ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
  if end > file_len {
    return Err(not_valid(ERR_INVALID_DOC));
  }
  let mut name_buf = vec![0u8; name_len];
  file.read_exact(&mut name_buf).map_err(map_io_err)?;
  Ok(String::from_utf8_lossy(&name_buf).into_owned())
}

struct CentralDirLocation {
  total_entries: u64,
  cd_size: u64,
  cd_offset: u64,
}

fn locate_central_directory(file: &mut File, file_len: u64) -> Result<CentralDirLocation, InspectErr> {
  if file_len < EOCD_FIXED_LEN as u64 {
    return Err(not_valid(ERR_INVALID_DOC));
  }
  let search_len = file_len.min(MAX_COMMENT_LEN + EOCD_FIXED_LEN as u64) as usize;
  let search_start = file_len - search_len as u64;
  file.seek(SeekFrom::Start(search_start)).map_err(map_io_err)?;
  let mut tail = vec![0u8; search_len];
  file.read_exact(&mut tail).map_err(map_io_err)?;

  let mut eocd_pos: Option<usize> = None;
  let mut i = tail.len() - EOCD_FIXED_LEN;
  loop {
    if read_u32(&tail, i) == Some(EOCD_SIG) {
      let comment_len = read_u16(&tail, i + 20).unwrap_or(u16::MAX) as usize;
      if i + EOCD_FIXED_LEN + comment_len == tail.len() {
        eocd_pos = Some(i);
        break;
      }
    }
    if i == 0 {
      break;
    }
    i -= 1;
  }

  let eocd_rel = eocd_pos.ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
  let eocd_abs = search_start + eocd_rel as u64;

  let disk_no = read_u16(&tail, eocd_rel + 4).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
  let cd_disk = read_u16(&tail, eocd_rel + 6).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
  let disk_entries = read_u16(&tail, eocd_rel + 8).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
  let total_entries_16 = read_u16(&tail, eocd_rel + 10).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
  let cd_size_32 = read_u32(&tail, eocd_rel + 12).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
  let cd_offset_32 = read_u32(&tail, eocd_rel + 16).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;

  let needs_zip64 = disk_no == u16::MAX
    || cd_disk == u16::MAX
    || disk_entries == u16::MAX
    || total_entries_16 == u16::MAX
    || cd_size_32 == u32::MAX
    || cd_offset_32 == u32::MAX;

  if needs_zip64 && eocd_abs >= ZIP64_LOCATOR_LEN as u64 {
    file
      .seek(SeekFrom::Start(eocd_abs - ZIP64_LOCATOR_LEN as u64))
      .map_err(map_io_err)?;
    let mut loc = [0u8; ZIP64_LOCATOR_LEN];
    file.read_exact(&mut loc).map_err(map_io_err)?;
    if read_u32(&loc, 0) == Some(ZIP64_LOCATOR_SIG) {
      let z64_offset = read_u64(&loc, 8).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      let z64_end = z64_offset
        .checked_add(ZIP64_EOCD_FIXED_LEN as u64)
        .ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      if z64_end > file_len {
        return Err(not_valid(ERR_INVALID_DOC));
      }
      file.seek(SeekFrom::Start(z64_offset)).map_err(map_io_err)?;
      let mut z64 = [0u8; ZIP64_EOCD_FIXED_LEN];
      file.read_exact(&mut z64).map_err(map_io_err)?;
      if read_u32(&z64, 0) != Some(ZIP64_EOCD_SIG) {
        return Err(not_valid(ERR_INVALID_DOC));
      }
      let z_disk = read_u32(&z64, 16).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      let z_cd_disk = read_u32(&z64, 20).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      let z_disk_entries = read_u64(&z64, 24).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      let z_total_entries = read_u64(&z64, 32).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      let z_cd_size = read_u64(&z64, 40).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      let z_cd_offset = read_u64(&z64, 48).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      if z_disk != 0 || z_cd_disk != 0 || z_disk_entries != z_total_entries {
        return Err(not_valid(ERR_INVALID_DOC));
      }
      return Ok(CentralDirLocation {
        total_entries: z_total_entries,
        cd_size: z_cd_size,
        cd_offset: z_cd_offset,
      });
    }
  }

  if disk_no != 0 || cd_disk != 0 || disk_entries != total_entries_16 {
    return Err(not_valid(ERR_INVALID_DOC));
  }

  Ok(CentralDirLocation {
    total_entries: total_entries_16 as u64,
    cd_size: cd_size_32 as u64,
    cd_offset: cd_offset_32 as u64,
  })
}

fn parse_zip64_extra(
  extra: &[u8],
  uncomp_size: &mut u64,
  comp_size: &mut u64,
  local_header_offset: &mut u64,
) {
  let mut pos = 0usize;
  while let (Some(tag), Some(size)) = (read_u16(extra, pos), read_u16(extra, pos + 2)) {
    let data_start = pos + 4;
    let Some(data_end) = data_start.checked_add(size as usize) else {
      break;
    };
    let Some(data) = extra.get(data_start..data_end) else {
      break;
    };
    if tag == 0x0001 {
      let mut off = 0usize;
      if *uncomp_size == u32::MAX as u64 {
        if let Some(v) = read_u64(data, off) {
          *uncomp_size = v;
          off += 8;
        }
      }
      if *comp_size == u32::MAX as u64 {
        if let Some(v) = read_u64(data, off) {
          *comp_size = v;
          off += 8;
        }
      }
      if *local_header_offset == u32::MAX as u64 {
        if let Some(v) = read_u64(data, off) {
          *local_header_offset = v;
        }
      }
      break;
    }
    pos = data_end;
  }
}

impl ZipArchive {
  pub fn open(path: &Path, max_entries: usize) -> Result<Self, InspectErr> {
    let mut file = File::open(path).map_err(|_| not_valid(ERR_INVALID_DOC))?;
    let file_len = file.metadata().map_err(map_io_err)?.len();

    // Verify PK\x03\x04 at byte 0 and read the true first local-header entry name.
    let first_entry_name = read_first_entry(&mut file, file_len)?;

    let loc = locate_central_directory(&mut file, file_len)?;
    if loc.total_entries > max_entries as u64 {
      return Err(too_complex(ERR_TOO_MANY));
    }
    let cd_end = loc
      .cd_offset
      .checked_add(loc.cd_size)
      .ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
    if cd_end > file_len {
      return Err(not_valid(ERR_INVALID_DOC));
    }

    file.seek(SeekFrom::Start(loc.cd_offset)).map_err(map_io_err)?;
    let mut reader = BufReader::with_capacity(64 * 1024, (&mut file).take(loc.cd_size));

    let prealloc = (loc.total_entries as usize).min(max_entries).min(4096);
    let mut entries = Vec::with_capacity(prealloc);
    let mut by_name = HashMap::with_capacity(prealloc);
    let mut consumed: u64 = 0;

    while consumed < loc.cd_size {
      if entries.len() >= max_entries {
        return Err(too_complex(ERR_TOO_MANY));
      }
      let mut hdr = [0u8; CDH_FIXED_LEN];
      reader.read_exact(&mut hdr).map_err(map_io_err)?;
      if read_u32(&hdr, 0) != Some(CDH_SIG) {
        return Err(not_valid(ERR_INVALID_DOC));
      }

      let gp_flags = read_u16(&hdr, 8).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      let method = read_u16(&hdr, 10).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      let mut comp_size = read_u32(&hdr, 20).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as u64;
      let mut uncomp_size = read_u32(&hdr, 24).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as u64;
      let name_len = read_u16(&hdr, 28).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as usize;
      let extra_len = read_u16(&hdr, 30).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as usize;
      let comment_len = read_u16(&hdr, 32).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as usize;
      let mut local_header_offset =
        read_u32(&hdr, 42).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as u64;

      let entry_bytes = (CDH_FIXED_LEN as u64)
        .checked_add(name_len as u64)
        .and_then(|v| v.checked_add(extra_len as u64))
        .and_then(|v| v.checked_add(comment_len as u64))
        .ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      consumed = consumed
        .checked_add(entry_bytes)
        .ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
      if consumed > loc.cd_size {
        return Err(not_valid(ERR_INVALID_DOC));
      }

      let mut name_buf = vec![0u8; name_len];
      reader.read_exact(&mut name_buf).map_err(map_io_err)?;
      if name_buf.contains(&0) {
        return Err(not_valid("The document contains an invalid part name"));
      }
      let name = String::from_utf8_lossy(&name_buf).into_owned();

      if extra_len > 0 {
        let mut extra_buf = vec![0u8; extra_len];
        reader.read_exact(&mut extra_buf).map_err(map_io_err)?;
        if uncomp_size == u32::MAX as u64
          || comp_size == u32::MAX as u64
          || local_header_offset == u32::MAX as u64
        {
          parse_zip64_extra(&extra_buf, &mut uncomp_size, &mut comp_size, &mut local_header_offset);
        }
      }

      if comment_len > 0 {
        io::copy(
          &mut reader.by_ref().take(comment_len as u64),
          &mut io::sink(),
        )
        .map_err(map_io_err)?;
      }

      let is_encrypted = (gp_flags & (FLAG_ENCRYPTED | FLAG_STRONG_ENCRYPTED)) != 0;
      let is_directory = name.ends_with('/');
      let idx = entries.len();
      by_name.insert(name.clone(), idx);
      entries.push(ZipEntry {
        name,
        encrypted: is_encrypted,
        is_directory,
        method,
        comp_size,
        uncomp_size,
        local_header_offset,
      });
    }

    if entries.len() as u64 != loc.total_entries {
      return Err(not_valid(ERR_INVALID_DOC));
    }

    drop(reader);
    Ok(Self {
      file,
      file_len,
      first_entry_name,
      entries,
      by_name,
    })
  }

  pub fn get_entry(&self, name: &str) -> Option<&ZipEntry> {
    self.by_name.get(name).and_then(|&idx| self.entries.get(idx))
  }

  pub fn read_head(&mut self, entry: &ZipEntry, n: usize) -> Result<Vec<u8>, InspectErr> {
    self.read_entry_bounded(entry, n, true)
  }

  pub fn read_part_bytes(&mut self, entry: &ZipEntry, limit: usize) -> Result<Vec<u8>, InspectErr> {
    self.read_entry_bounded(entry, limit, false)
  }

  fn read_entry_bounded(
    &mut self,
    entry: &ZipEntry,
    limit: usize,
    stop_at_limit: bool,
  ) -> Result<Vec<u8>, InspectErr> {
    if entry.encrypted {
      return Err(encrypted(ERR_ENCRYPTED));
    }
    let lfh_end = entry
      .local_header_offset
      .checked_add(LFH_FIXED_LEN as u64)
      .ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
    if lfh_end > self.file_len {
      return Err(not_valid(ERR_INVALID_DOC));
    }

    self
      .file
      .seek(SeekFrom::Start(entry.local_header_offset))
      .map_err(map_io_err)?;
    let mut lfh = [0u8; LFH_FIXED_LEN];
    self.file.read_exact(&mut lfh).map_err(map_io_err)?;
    if read_u32(&lfh, 0) != Some(LFH_SIG) {
      return Err(not_valid(ERR_INVALID_DOC));
    }
    let lfh_flags = read_u16(&lfh, 6).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
    if (lfh_flags & (FLAG_ENCRYPTED | FLAG_STRONG_ENCRYPTED)) != 0 {
      return Err(encrypted(ERR_ENCRYPTED));
    }
    let lfh_method = read_u16(&lfh, 8).ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
    if lfh_method != entry.method {
      return Err(not_valid(ERR_INVALID_DOC));
    }
    let name_len = read_u16(&lfh, 26).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as u64;
    let extra_len = read_u16(&lfh, 28).ok_or_else(|| not_valid(ERR_INVALID_DOC))? as u64;

    let data_start = lfh_end
      .checked_add(name_len)
      .and_then(|v| v.checked_add(extra_len))
      .ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
    let data_end = data_start
      .checked_add(entry.comp_size)
      .ok_or_else(|| not_valid(ERR_INVALID_DOC))?;
    if data_end > self.file_len {
      return Err(not_valid(ERR_INVALID_DOC));
    }

    self.file.seek(SeekFrom::Start(data_start)).map_err(map_io_err)?;
    let limited_src = (&mut self.file).take(entry.comp_size);

    let cap = (entry.uncomp_size.min(limit as u64) as usize).min(64 * 1024);
    let mut out = Vec::with_capacity(cap);
    let read_cap = if stop_at_limit {
      limit as u64
    } else {
      (limit as u64).saturating_add(1)
    };

    match entry.method {
      METHOD_STORE => {
        limited_src
          .take(read_cap)
          .read_to_end(&mut out)
          .map_err(map_io_err)?;
      }
      METHOD_DEFLATE => {
        let mut decoder = DeflateDecoder::new(limited_src).take(read_cap);
        if stop_at_limit {
          let mut buf = [0u8; 64];
          while out.len() < limit {
            let want = (limit - out.len()).min(buf.len());
            let n = decoder.read(&mut buf[..want]).map_err(map_io_err)?;
            if n == 0 {
              break;
            }
            out.extend_from_slice(&buf[..n]);
          }
        } else {
          decoder.read_to_end(&mut out).map_err(map_io_err)?;
        }
      }
      _ => return Err(not_valid(ERR_INVALID_DOC)),
    }

    if !stop_at_limit && out.len() > limit {
      return Err(too_complex(ERR_PART_TOO_LARGE));
    }
    Ok(out)
  }
}

/// Matches officeInspect.js path traversal check:
/// `name.includes('\0') || path.isAbsolute(name) || !path.resolve('/document-root', name).startsWith('/document-root/')`
pub fn is_valid_entry_name(name: &str) -> bool {
  if name.is_empty() || name.contains('\0') || name.starts_with('/') {
    return false;
  }
  let mut depth: usize = 0;
  for seg in name.split('/') {
    match seg {
      "" | "." => {}
      ".." => {
        if depth == 0 {
          return false;
        }
        depth -= 1;
      }
      _ => {
        depth += 1;
      }
    }
  }
  depth > 0
}
