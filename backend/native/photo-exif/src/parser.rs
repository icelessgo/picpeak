use std::fs::File;
use std::io::{self, Cursor, ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;

use crate::normalize::{
    clean_aperture, clean_exposure_time, clean_focal_length, clean_iso, clean_text,
    truncate_utf8_bytes, CaptureMetadata, CreditMetadata, IngestMetadata, PhotoExif,
};
use crate::xmp::extract_xmp_creator;

const MAX_JPEG_SEGMENTS: usize = 256;
const MAX_PNG_CHUNKS: usize = 256;
const MAX_RIFF_CHUNKS: usize = 256;
const MAX_ISOBMFF_BOXES: usize = 64;
const MAX_ISOBMFF_CHILD_BOXES: usize = 64;
const MAX_INFE_ENTRIES: usize = 4096;
const MAX_ILOC_ITEMS: usize = 4096;
const MAX_ILOC_EXTENTS: usize = 16;
const MAX_IFD_ENTRIES: usize = 512;
const MAX_EXIF_PAYLOAD_SIZE: u64 = 1024 * 1024; // 1 MiB
const MAX_XMP_PAYLOAD_SIZE: u64 = 512 * 1024; // 512 KiB
const MAX_META_BOX_SIZE: u64 = 4 * 1024 * 1024; // 4 MiB
const MAX_TAG_STRING_BYTES: usize = 1024; // cleanText caps at 100 UTF-16 units; raw strings cap at 1 KiB

const EXIF_HEADER: &[u8; 6] = b"Exif\0\0";
const XMP_APP1_HEADER: &[u8; 29] = b"http://ns.adobe.com/xap/1.0/\0";
const PNG_XMP_KEYWORD: &[u8; 18] = b"XML:com.adobe.xmp\0";
const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

// Strict allow-list of TIFF tag IDs for `PhotoExif`.
const TAG_MAKE: u16 = 0x010F;
const TAG_MODEL: u16 = 0x0110;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_EXPOSURE_TIME: u16 = 0x829A;
const TAG_FNUMBER: u16 = 0x829D;
const TAG_ISO: u16 = 0x8827;
const TAG_FOCAL_LENGTH: u16 = 0x920A;
const TAG_LENS_MODEL: u16 = 0xA434;

// Additional TIFF tag IDs extracted ONLY by `extract_ingest_metadata*`.
const TAG_MODIFY_DATE: u16 = 0x0132;
const TAG_ARTIST: u16 = 0x013B;
const TAG_COPYRIGHT: u16 = 0x8298;
const TAG_DATE_TIME_ORIGINAL: u16 = 0x9003;
const TAG_DATE_TIME_DIGITIZED: u16 = 0x9004;
const TAG_OFFSET_TIME: u16 = 0x9010;
const TAG_OFFSET_TIME_ORIGINAL: u16 = 0x9011;
const TAG_OFFSET_TIME_DIGITIZED: u16 = 0x9012;

// TIFF field types.
const TYPE_BYTE: u16 = 1;
const TYPE_ASCII: u16 = 2;
const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;
const TYPE_RATIONAL: u16 = 5;
const TYPE_SBYTE: u16 = 6;
const TYPE_UNDEFINED: u16 = 7;
const TYPE_SSHORT: u16 = 8;
const TYPE_SLONG: u16 = 9;
const TYPE_SRATIONAL: u16 = 10;
const TYPE_FLOAT: u16 = 11;
const TYPE_DOUBLE: u16 = 12;
const TYPE_IFD: u16 = 13;

/// Extract allow-listed EXIF metadata from a file path using bounded I/O.
///
/// Returns:
/// - `Some(PhotoExif)` (possibly empty `{}`) when the file was readable, even
///   if it contains no EXIF or uses an unsupported/corrupt container.
/// - `None` ONLY when the file could not be read due to an OS I/O error
///   (e.g. `ENOENT`, `EACCES`, `EISDIR`).
pub fn extract_photo_exif_from_path(path: &Path) -> Option<PhotoExif> {
    let mut file = File::open(path).ok()?;
    match extract_from_reader(&mut file) {
        Ok(exif) => Some(exif),
        Err(err) if err.kind() == ErrorKind::UnexpectedEof => Some(PhotoExif::default()),
        Err(_) => None,
    }
}

/// Extract allow-listed EXIF metadata from an in-memory buffer.
/// Never panics; returns `{}` if no EXIF is present or parsing fails.
pub fn extract_photo_exif_from_slice(data: &[u8]) -> PhotoExif {
    let mut cursor = Cursor::new(data);
    extract_from_reader(&mut cursor).unwrap_or_default()
}

/// Extract combined ingest metadata (allow-listed EXIF, capture timestamps/offsets,
/// Artist/Copyright, and XMP `dc:creator`) with a single `File::open` and a
/// single bounded container walk.
///
/// Returns:
/// - `Some(IngestMetadata)` (possibly empty) when the file was readable.
/// - `None` ONLY when the file could not be read due to an OS I/O error
///   (e.g. `ENOENT`, `EACCES`, `EISDIR`).
pub fn extract_ingest_metadata_from_path(path: &Path) -> Option<IngestMetadata> {
    let mut file = File::open(path).ok()?;
    match extract_ingest_from_reader(&mut file) {
        Ok(meta) => Some(meta),
        Err(err) if err.kind() == ErrorKind::UnexpectedEof => Some(IngestMetadata::default()),
        Err(_) => None,
    }
}

/// Extract combined ingest metadata from an in-memory buffer.
/// Never panics; returns `{ exif: {}, capture: {}, credit: {} }` on parse errors.
pub fn extract_ingest_metadata_from_slice(data: &[u8]) -> IngestMetadata {
    let mut cursor = Cursor::new(data);
    extract_ingest_from_reader(&mut cursor).unwrap_or_default()
}

fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err),
    }
}

/// Read up to `buf.len()` bytes, returning how many were read.
/// Propagates real OS I/O errors while treating EOF cleanly.
fn read_some_all<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

fn seek_start_safe<R: Seek>(reader: &mut R, pos: u64) -> io::Result<bool> {
    if pos > i64::MAX as u64 {
        return Ok(false);
    }
    reader.seek(SeekFrom::Start(pos))?;
    Ok(true)
}

fn extract_from_reader<R: Read + Seek>(reader: &mut R) -> io::Result<PhotoExif> {
    let mut header = [0u8; 12];
    let n = read_some_all(reader, &mut header)?;
    if n < 2 {
        return Ok(PhotoExif::default());
    }

    // JPEG: FF D8
    if header[0] == 0xFF && header[1] == 0xD8 {
        return parse_jpeg(reader);
    }

    // PNG: 89 50 4E 47 0D 0A 1A 0A
    if n >= 8 && &header[..8] == PNG_SIGNATURE {
        return parse_png(reader);
    }

    // WebP: RIFF <size> WEBP
    if n >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return parse_webp(reader);
    }

    // TIFF / TIFF-based RAW (DNG, CR2, NEF, ARW, PEF, etc.)
    if n >= 8 && parse_tiff_endianness(&header[..4]).is_some() {
        return parse_tiff(reader, 0, None);
    }

    // ISOBMFF (HEIC, HEIF, AVIF)
    if n >= 8 && &header[4..8] == b"ftyp" {
        return parse_isobmff(reader);
    }

    Ok(PhotoExif::default())
}

fn extract_ingest_from_reader<R: Read + Seek>(reader: &mut R) -> io::Result<IngestMetadata> {
    let mut header = [0u8; 12];
    let n = read_some_all(reader, &mut header)?;
    if n < 2 {
        return Ok(IngestMetadata::default());
    }

    // JPEG: FF D8
    if header[0] == 0xFF && header[1] == 0xD8 {
        return parse_jpeg_ingest(reader);
    }

    // PNG: 89 50 4E 47 0D 0A 1A 0A
    if n >= 8 && &header[..8] == PNG_SIGNATURE {
        return parse_png_ingest(reader);
    }

    // WebP: RIFF <size> WEBP
    if n >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP" {
        return parse_webp_ingest(reader);
    }

    // TIFF / TIFF-based RAW (DNG, CR2, NEF, ARW, PEF, etc.)
    if n >= 8 && parse_tiff_endianness(&header[..4]).is_some() {
        return parse_tiff_ingest(reader, 0, None);
    }

    // ISOBMFF (HEIC, HEIF, AVIF)
    if n >= 8 && &header[4..8] == b"ftyp" {
        return parse_isobmff_ingest(reader);
    }

    Ok(IngestMetadata::default())
}

// ---------------------------------------------------------------------------
// JPEG
// ---------------------------------------------------------------------------

fn parse_jpeg<R: Read + Seek>(reader: &mut R) -> io::Result<PhotoExif> {
    let mut offset: u64 = 2;
    let mut head = [0u8; 4];
    let mut id = [0u8; 6];

    for _ in 0..MAX_JPEG_SEGMENTS {
        if !seek_start_safe(reader, offset)? {
            return Ok(PhotoExif::default());
        }
        let got = read_some_all(reader, &mut head)?;
        if got < 2 || head[0] != 0xFF {
            return Ok(PhotoExif::default());
        }

        let marker = head[1];
        // ITU T.81 B.1.1.2: any number of 0xFF fill bytes may precede a marker.
        if marker == 0xFF {
            offset = match offset.checked_add(1) {
                Some(v) => v,
                None => return Ok(PhotoExif::default()),
            };
            continue;
        }

        // Start of Scan (0xDA) or End of Image (0xD9): metadata segments ended.
        if marker == 0xDA || marker == 0xD9 {
            return Ok(PhotoExif::default());
        }

        // Standalone markers with no length field (RST0..RST7, TEM, SOI).
        if matches!(marker, 0xD0..=0xD8 | 0x01) {
            offset = match offset.checked_add(2) {
                Some(v) => v,
                None => return Ok(PhotoExif::default()),
            };
            continue;
        }

        if got < 4 {
            return Ok(PhotoExif::default());
        }

        let length = u16::from_be_bytes([head[2], head[3]]) as u64;
        if length < 2 {
            return Ok(PhotoExif::default());
        }

        // APP1 (0xE1): check the 6-byte identifier first because XMP shares APP1.
        if marker == 0xE1 && length >= 8 {
            if !read_exact_or_eof(reader, &mut id)? {
                return Ok(PhotoExif::default());
            }
            if &id == EXIF_HEADER {
                let payload_len = length - 8;
                if payload_len > MAX_EXIF_PAYLOAD_SIZE {
                    return Ok(PhotoExif::default());
                }
                let mut payload = vec![0u8; payload_len as usize];
                if !read_exact_or_eof(reader, &mut payload)? {
                    return Ok(PhotoExif::default());
                }
                let mut cursor = Cursor::new(payload.as_slice());
                return parse_tiff(&mut cursor, 0, Some(payload.len() as u64));
            }
        }

        offset = match offset.checked_add(2).and_then(|v| v.checked_add(length)) {
            Some(v) => v,
            None => return Ok(PhotoExif::default()),
        };
    }

    Ok(PhotoExif::default())
}

fn parse_jpeg_ingest<R: Read + Seek>(reader: &mut R) -> io::Result<IngestMetadata> {
    let mut out = IngestMetadata::default();
    let mut found_exif = false;
    let mut found_creator = false;
    let mut offset: u64 = 2;
    let mut head = [0u8; 4];
    let mut id = [0u8; 6];
    let mut xmp_rest = [0u8; 23];

    for _ in 0..MAX_JPEG_SEGMENTS {
        if found_exif && found_creator {
            return Ok(out);
        }
        if !seek_start_safe(reader, offset)? {
            return Ok(out);
        }
        let got = read_some_all(reader, &mut head)?;
        if got < 2 || head[0] != 0xFF {
            return Ok(out);
        }

        let marker = head[1];
        // ITU T.81 B.1.1.2: any number of 0xFF fill bytes may precede a marker.
        if marker == 0xFF {
            offset = match offset.checked_add(1) {
                Some(v) => v,
                None => return Ok(out),
            };
            continue;
        }

        // Start of Scan (0xDA) or End of Image (0xD9): metadata segments ended.
        if marker == 0xDA || marker == 0xD9 {
            return Ok(out);
        }

        // Standalone markers with no length field (RST0..RST7, TEM, SOI).
        if matches!(marker, 0xD0..=0xD8 | 0x01) {
            offset = match offset.checked_add(2) {
                Some(v) => v,
                None => return Ok(out),
            };
            continue;
        }

        if got < 4 {
            return Ok(out);
        }

        let length = u16::from_be_bytes([head[2], head[3]]) as u64;
        if length < 2 {
            return Ok(out);
        }

        // APP1 (0xE1): may carry either Exif\0\0 or http://ns.adobe.com/xap/1.0/\0.
        if marker == 0xE1 && length >= 8 {
            if !read_exact_or_eof(reader, &mut id)? {
                return Ok(out);
            }
            if !found_exif && &id == EXIF_HEADER {
                let payload_len = length - 8;
                if payload_len <= MAX_EXIF_PAYLOAD_SIZE {
                    let mut payload = vec![0u8; payload_len as usize];
                    if !read_exact_or_eof(reader, &mut payload)? {
                        return Ok(out);
                    }
                    let mut cursor = Cursor::new(payload.as_slice());
                    if let Ok(parsed) = parse_tiff_ingest(&mut cursor, 0, Some(payload.len() as u64))
                    {
                        out.exif = parsed.exif;
                        out.capture = parsed.capture;
                        out.credit.artist = parsed.credit.artist;
                        out.credit.copyright = parsed.credit.copyright;
                    }
                    found_exif = true;
                }
            } else if !found_creator
                && length >= 2 + (XMP_APP1_HEADER.len() as u64)
                && id == XMP_APP1_HEADER[..6]
            {
                if !read_exact_or_eof(reader, &mut xmp_rest)? {
                    return Ok(out);
                }
                if xmp_rest == XMP_APP1_HEADER[6..] {
                    let payload_len = length - 2 - (XMP_APP1_HEADER.len() as u64);
                    if payload_len > 0 && payload_len <= MAX_XMP_PAYLOAD_SIZE {
                        let mut payload = vec![0u8; payload_len as usize];
                        if !read_exact_or_eof(reader, &mut payload)? {
                            return Ok(out);
                        }
                        if let Some(creator) = extract_xmp_creator(&payload) {
                            out.credit.creator = Some(creator);
                            found_creator = true;
                        }
                    }
                }
            }
        }

        offset = match offset.checked_add(2).and_then(|v| v.checked_add(length)) {
            Some(v) => v,
            None => return Ok(out),
        };
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// PNG
// ---------------------------------------------------------------------------

fn parse_png<R: Read + Seek>(reader: &mut R) -> io::Result<PhotoExif> {
    let mut offset: u64 = 8;
    let mut head = [0u8; 8];

    for _ in 0..MAX_PNG_CHUNKS {
        if !seek_start_safe(reader, offset)? {
            return Ok(PhotoExif::default());
        }
        if !read_exact_or_eof(reader, &mut head)? {
            return Ok(PhotoExif::default());
        }

        let length = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        let chunk_type = [head[4], head[5], head[6], head[7]];

        if &chunk_type == b"IEND" {
            return Ok(PhotoExif::default());
        }

        if &chunk_type == b"eXIf" {
            if !(8..=MAX_EXIF_PAYLOAD_SIZE).contains(&length) {
                return Ok(PhotoExif::default());
            }
            let mut payload = vec![0u8; length as usize];
            if !read_exact_or_eof(reader, &mut payload)? {
                return Ok(PhotoExif::default());
            }
            return parse_exif_payload_bytes(&payload);
        }

        // Skip chunk data + 4-byte CRC without reading it.
        offset = match offset
            .checked_add(8)
            .and_then(|v| v.checked_add(length))
            .and_then(|v| v.checked_add(4))
        {
            Some(v) => v,
            None => return Ok(PhotoExif::default()),
        };
    }

    Ok(PhotoExif::default())
}

fn parse_png_ingest<R: Read + Seek>(reader: &mut R) -> io::Result<IngestMetadata> {
    let mut out = IngestMetadata::default();
    let mut found_exif = false;
    let mut found_creator = false;
    let mut offset: u64 = 8;
    let mut head = [0u8; 8];
    let mut itxt_prefix = [0u8; 20]; // "XML:com.adobe.xmp\0" (18) + compression_flag + method

    for _ in 0..MAX_PNG_CHUNKS {
        if found_exif && found_creator {
            return Ok(out);
        }
        if !seek_start_safe(reader, offset)? {
            return Ok(out);
        }
        if !read_exact_or_eof(reader, &mut head)? {
            return Ok(out);
        }

        let length = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        let chunk_type = [head[4], head[5], head[6], head[7]];

        if &chunk_type == b"IEND" {
            return Ok(out);
        }

        if &chunk_type == b"eXIf" && !found_exif && (8..=MAX_EXIF_PAYLOAD_SIZE).contains(&length) {
            let mut payload = vec![0u8; length as usize];
            if !read_exact_or_eof(reader, &mut payload)? {
                return Ok(out);
            }
            if let Ok(parsed) = parse_exif_ingest_payload_bytes(&payload) {
                out.exif = parsed.exif;
                out.capture = parsed.capture;
                out.credit.artist = parsed.credit.artist;
                out.credit.copyright = parsed.credit.copyright;
            }
            found_exif = true;
        } else if &chunk_type == b"iTXt"
            && !found_creator
            && length > (itxt_prefix.len() as u64)
            && length <= MAX_XMP_PAYLOAD_SIZE
        {
            // Peek keyword + compression flag before allocating the full chunk.
            if !read_exact_or_eof(reader, &mut itxt_prefix)? {
                return Ok(out);
            }
            if &itxt_prefix[..18] == PNG_XMP_KEYWORD && itxt_prefix[18] == 0 {
                let rest_len = (length - (itxt_prefix.len() as u64)) as usize;
                let mut rest = vec![0u8; rest_len];
                if !read_exact_or_eof(reader, &mut rest)? {
                    return Ok(out);
                }
                // Skip language_tag\0 and translated_keyword\0.
                if let Some(lang_end) = rest.iter().position(|&b| b == 0) {
                    if let Some(after_lang) = rest.get(lang_end + 1..) {
                        if let Some(trans_end) = after_lang.iter().position(|&b| b == 0) {
                            if let Some(xmp_bytes) = after_lang.get(trans_end + 1..) {
                                if let Some(creator) = extract_xmp_creator(xmp_bytes) {
                                    out.credit.creator = Some(creator);
                                    found_creator = true;
                                }
                            }
                        }
                    }
                }
            }
        }

        // Skip chunk data + 4-byte CRC without reading it.
        offset = match offset
            .checked_add(8)
            .and_then(|v| v.checked_add(length))
            .and_then(|v| v.checked_add(4))
        {
            Some(v) => v,
            None => return Ok(out),
        };
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// WebP (RIFF)
// ---------------------------------------------------------------------------

fn parse_webp<R: Read + Seek>(reader: &mut R) -> io::Result<PhotoExif> {
    let mut offset: u64 = 12;
    let mut head = [0u8; 8];

    for _ in 0..MAX_RIFF_CHUNKS {
        if !seek_start_safe(reader, offset)? {
            return Ok(PhotoExif::default());
        }
        if !read_exact_or_eof(reader, &mut head)? {
            return Ok(PhotoExif::default());
        }

        let fourcc = [head[0], head[1], head[2], head[3]];
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as u64;

        if &fourcc == b"EXIF" {
            if !(8..=MAX_EXIF_PAYLOAD_SIZE).contains(&size) {
                return Ok(PhotoExif::default());
            }
            let mut payload = vec![0u8; size as usize];
            if !read_exact_or_eof(reader, &mut payload)? {
                return Ok(PhotoExif::default());
            }
            return parse_exif_payload_bytes(&payload);
        }

        // RIFF chunks are padded to even byte boundaries.
        let padded = match size.checked_add(size & 1) {
            Some(v) => v,
            None => return Ok(PhotoExif::default()),
        };
        offset = match offset.checked_add(8).and_then(|v| v.checked_add(padded)) {
            Some(v) => v,
            None => return Ok(PhotoExif::default()),
        };
    }

    Ok(PhotoExif::default())
}

fn parse_webp_ingest<R: Read + Seek>(reader: &mut R) -> io::Result<IngestMetadata> {
    let mut out = IngestMetadata::default();
    let mut found_exif = false;
    let mut found_creator = false;
    let mut offset: u64 = 12;
    let mut head = [0u8; 8];

    for _ in 0..MAX_RIFF_CHUNKS {
        if found_exif && found_creator {
            return Ok(out);
        }
        if !seek_start_safe(reader, offset)? {
            return Ok(out);
        }
        if !read_exact_or_eof(reader, &mut head)? {
            return Ok(out);
        }

        let fourcc = [head[0], head[1], head[2], head[3]];
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as u64;

        if &fourcc == b"EXIF" && !found_exif && (8..=MAX_EXIF_PAYLOAD_SIZE).contains(&size) {
            let mut payload = vec![0u8; size as usize];
            if !read_exact_or_eof(reader, &mut payload)? {
                return Ok(out);
            }
            if let Ok(parsed) = parse_exif_ingest_payload_bytes(&payload) {
                out.exif = parsed.exif;
                out.capture = parsed.capture;
                out.credit.artist = parsed.credit.artist;
                out.credit.copyright = parsed.credit.copyright;
            }
            found_exif = true;
        } else if &fourcc == b"XMP " && !found_creator && size > 0 && size <= MAX_XMP_PAYLOAD_SIZE {
            let mut payload = vec![0u8; size as usize];
            if !read_exact_or_eof(reader, &mut payload)? {
                return Ok(out);
            }
            if let Some(creator) = extract_xmp_creator(&payload) {
                out.credit.creator = Some(creator);
                found_creator = true;
            }
        }

        // RIFF chunks are padded to even byte boundaries.
        let padded = match size.checked_add(size & 1) {
            Some(v) => v,
            None => return Ok(out),
        };
        offset = match offset.checked_add(8).and_then(|v| v.checked_add(padded)) {
            Some(v) => v,
            None => return Ok(out),
        };
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// ISOBMFF (HEIC / HEIF / AVIF)
// ---------------------------------------------------------------------------

fn read_be_uint(buf: &[u8], pos: &mut usize, size: usize) -> Option<u64> {
    match size {
        0 => Some(0),
        4 => {
            let end = pos.checked_add(4)?;
            let slice = buf.get(*pos..end)?;
            *pos = end;
            Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as u64)
        }
        8 => {
            let end = pos.checked_add(8)?;
            let slice = buf.get(*pos..end)?;
            *pos = end;
            Some(u64::from_be_bytes([
                slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
            ]))
        }
        _ => None,
    }
}

fn read_u16_be(buf: &[u8], pos: &mut usize) -> Option<u16> {
    let end = pos.checked_add(2)?;
    let slice = buf.get(*pos..end)?;
    *pos = end;
    Some(u16::from_be_bytes([slice[0], slice[1]]))
}

fn read_u32_be(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let slice = buf.get(*pos..end)?;
    *pos = end;
    Some(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

fn parse_box_header(buf: &[u8], start: usize, end: usize) -> Option<([u8; 4], usize, usize)> {
    if start.checked_add(8)? > end {
        return None;
    }
    let size32 = u32::from_be_bytes([buf[start], buf[start + 1], buf[start + 2], buf[start + 3]]);
    let box_type = [buf[start + 4], buf[start + 5], buf[start + 6], buf[start + 7]];
    let (total_size, hdr_size) = if size32 == 1 {
        if start.checked_add(16)? > end {
            return None;
        }
        let s64 = u64::from_be_bytes([
            buf[start + 8],
            buf[start + 9],
            buf[start + 10],
            buf[start + 11],
            buf[start + 12],
            buf[start + 13],
            buf[start + 14],
            buf[start + 15],
        ]);
        let s = usize::try_from(s64).ok()?;
        (s, 16usize)
    } else if size32 == 0 {
        (end - start, 8usize)
    } else {
        (size32 as usize, 8usize)
    };
    if total_size < hdr_size {
        return None;
    }
    let box_end = start.checked_add(total_size)?;
    if box_end > end {
        return None;
    }
    Some((box_type, start + hdr_size, box_end))
}

#[derive(Clone, Copy)]
struct IlocExtent {
    offset: u64,
    length: u64,
}

struct IlocItem {
    item_id: u32,
    construction_method: u8,
    base_offset: u64,
    extents: Vec<IlocExtent>,
}

fn parse_isobmff_iinf(data: &[u8]) -> Option<u32> {
    if data.len() < 6 {
        return None;
    }
    let version = data[0];
    let (entry_count, mut pos) = if version == 0 {
        let count = u16::from_be_bytes([data[4], data[5]]) as usize;
        (count, 6usize)
    } else {
        if data.len() < 8 {
            return None;
        }
        let count = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
        (count, 8usize)
    };

    let limit = entry_count.min(MAX_INFE_ENTRIES);
    for _ in 0..limit {
        let (box_type, body_start, body_end) = parse_box_header(data, pos, data.len())?;
        pos = body_end;
        if &box_type != b"infe" {
            continue;
        }
        let infe = &data[body_start..body_end];
        if infe.len() < 4 {
            continue;
        }
        let infe_ver = infe[0];
        let mut p = 4usize;
        let item_id = if infe_ver == 2 {
            read_u16_be(infe, &mut p)? as u32
        } else if infe_ver == 3 {
            read_u32_be(infe, &mut p)?
        } else {
            continue;
        };
        // Skip item_protection_index (2 bytes).
        let _ = read_u16_be(infe, &mut p)?;
        let item_type = infe.get(p..p.checked_add(4)?)?;
        if item_type == b"Exif" {
            return Some(item_id);
        }
    }
    None
}

fn parse_isobmff_iloc(data: &[u8], target_id: u32) -> Option<IlocItem> {
    if data.len() < 8 {
        return None;
    }
    let version = data[0];
    let mut pos = 4usize;

    let sizes0 = *data.get(pos)?;
    pos += 1;
    let sizes1 = *data.get(pos)?;
    pos += 1;

    let offset_size = ((sizes0 >> 4) & 0x0F) as usize;
    let length_size = (sizes0 & 0x0F) as usize;
    let base_offset_size = ((sizes1 >> 4) & 0x0F) as usize;
    let index_size = if version == 1 || version == 2 {
        (sizes1 & 0x0F) as usize
    } else {
        0
    };

    let item_count = if version < 2 {
        read_u16_be(data, &mut pos)? as usize
    } else if version == 2 {
        read_u32_be(data, &mut pos)? as usize
    } else {
        return None;
    };

    let limit = item_count.min(MAX_ILOC_ITEMS);
    for _ in 0..limit {
        let item_id = if version < 2 {
            read_u16_be(data, &mut pos)? as u32
        } else {
            read_u32_be(data, &mut pos)?
        };
        let construction_method = if version == 1 || version == 2 {
            let cm = read_u16_be(data, &mut pos)?;
            (cm & 0x0F) as u8
        } else {
            0
        };
        let data_reference_index = read_u16_be(data, &mut pos)?;
        let base_offset = read_be_uint(data, &mut pos, base_offset_size)?;
        let extent_count = read_u16_be(data, &mut pos)? as usize;

        if extent_count > MAX_ILOC_EXTENTS {
            return None;
        }

        let mut extents = if item_id == target_id {
            Vec::with_capacity(extent_count)
        } else {
            Vec::new()
        };

        for _ in 0..extent_count {
            if version == 1 || version == 2 {
                let _ = read_be_uint(data, &mut pos, index_size)?;
            }
            let extent_offset = read_be_uint(data, &mut pos, offset_size)?;
            let extent_length = read_be_uint(data, &mut pos, length_size)?;
            if item_id == target_id {
                extents.push(IlocExtent {
                    offset: extent_offset,
                    length: extent_length,
                });
            }
        }

        if item_id == target_id {
            if data_reference_index != 0 || extents.is_empty() {
                return None;
            }
            return Some(IlocItem {
                item_id,
                construction_method,
                base_offset,
                extents,
            });
        }
    }

    None
}

fn parse_isobmff<R: Read + Seek>(reader: &mut R) -> io::Result<PhotoExif> {
    let mut offset: u64 = 0;
    let mut head = [0u8; 8];
    let mut ext = [0u8; 8];

    for _ in 0..MAX_ISOBMFF_BOXES {
        if !seek_start_safe(reader, offset)? {
            return Ok(PhotoExif::default());
        }
        if !read_exact_or_eof(reader, &mut head)? {
            return Ok(PhotoExif::default());
        }

        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        let box_type = [head[4], head[5], head[6], head[7]];

        let (total_size, hdr_size) = if size32 == 1 {
            if !read_exact_or_eof(reader, &mut ext)? {
                return Ok(PhotoExif::default());
            }
            let s64 = u64::from_be_bytes(ext);
            if s64 < 16 {
                return Ok(PhotoExif::default());
            }
            (Some(s64), 16u64)
        } else if size32 == 0 {
            (None, 8u64)
        } else if size32 < 8 {
            return Ok(PhotoExif::default());
        } else {
            (Some(size32), 8u64)
        };

        if &box_type == b"meta" {
            let meta_payload_len = match total_size {
                Some(s) => s - hdr_size,
                None => return Ok(PhotoExif::default()),
            };
            if !(4..=MAX_META_BOX_SIZE).contains(&meta_payload_len) {
                return Ok(PhotoExif::default());
            }
            let mut meta = vec![0u8; meta_payload_len as usize];
            if !read_exact_or_eof(reader, &mut meta)? {
                return Ok(PhotoExif::default());
            }
            return parse_isobmff_meta(reader, &meta);
        }

        match total_size {
            Some(s) => {
                offset = match offset.checked_add(s) {
                    Some(v) => v,
                    None => return Ok(PhotoExif::default()),
                };
            }
            None => return Ok(PhotoExif::default()),
        }
    }

    Ok(PhotoExif::default())
}

fn parse_isobmff_meta<R: Read + Seek>(reader: &mut R, meta: &[u8]) -> io::Result<PhotoExif> {
    // `meta` is a FullBox: skip 4-byte version/flags.
    let mut pos = 4usize;
    let mut iinf_slice: Option<&[u8]> = None;
    let mut iloc_slice: Option<&[u8]> = None;
    let mut idat_slice: Option<&[u8]> = None;

    for _ in 0..MAX_ISOBMFF_CHILD_BOXES {
        let Some((box_type, body_start, body_end)) = parse_box_header(meta, pos, meta.len()) else {
            break;
        };
        pos = body_end;
        match &box_type {
            b"iinf" => iinf_slice = Some(&meta[body_start..body_end]),
            b"iloc" => iloc_slice = Some(&meta[body_start..body_end]),
            b"idat" => idat_slice = Some(&meta[body_start..body_end]),
            _ => {}
        }
    }

    let (Some(iinf), Some(iloc)) = (iinf_slice, iloc_slice) else {
        return Ok(PhotoExif::default());
    };
    let Some(exif_item_id) = parse_isobmff_iinf(iinf) else {
        return Ok(PhotoExif::default());
    };
    let Some(item) = parse_isobmff_iloc(iloc, exif_item_id) else {
        return Ok(PhotoExif::default());
    };
    let _ = item.item_id;

    let mut payload = Vec::new();
    match item.construction_method {
        0 => {
            // File offsets.
            for extent in item.extents {
                if extent.length == 0 {
                    continue;
                }
                let next_len = match (payload.len() as u64).checked_add(extent.length) {
                    Some(v) if v <= MAX_EXIF_PAYLOAD_SIZE => v as usize,
                    _ => return Ok(PhotoExif::default()),
                };
                let abs_offset = match item.base_offset.checked_add(extent.offset) {
                    Some(v) => v,
                    None => return Ok(PhotoExif::default()),
                };
                if !seek_start_safe(reader, abs_offset)? {
                    return Ok(PhotoExif::default());
                }
                let start = payload.len();
                payload.resize(next_len, 0);
                if !read_exact_or_eof(reader, &mut payload[start..])? {
                    return Ok(PhotoExif::default());
                }
            }
        }
        1 => {
            // Offsets relative to `idat` box payload.
            let Some(idat) = idat_slice else {
                return Ok(PhotoExif::default());
            };
            for extent in item.extents {
                if extent.length == 0 {
                    continue;
                }
                let start_off = match item.base_offset.checked_add(extent.offset) {
                    Some(v) => match usize::try_from(v) {
                        Ok(u) => u,
                        Err(_) => return Ok(PhotoExif::default()),
                    },
                    None => return Ok(PhotoExif::default()),
                };
                let len = match usize::try_from(extent.length) {
                    Ok(u) => u,
                    Err(_) => return Ok(PhotoExif::default()),
                };
                if payload.len().saturating_add(len) as u64 > MAX_EXIF_PAYLOAD_SIZE {
                    return Ok(PhotoExif::default());
                }
                let Some(end_off) = start_off.checked_add(len) else {
                    return Ok(PhotoExif::default());
                };
                let Some(chunk) = idat.get(start_off..end_off) else {
                    return Ok(PhotoExif::default());
                };
                payload.extend_from_slice(chunk);
            }
        }
        _ => return Ok(PhotoExif::default()),
    }

    // ISO/IEC 23008-12 A.2.1: first 4 bytes are `exif_tiff_header_offset` (u32 BE).
    if payload.len() < 12 {
        return Ok(PhotoExif::default());
    }
    let tiff_offset = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
    let start = match 4usize.checked_add(tiff_offset) {
        Some(s) if s < payload.len() => s,
        _ => return Ok(PhotoExif::default()),
    };
    parse_exif_payload_bytes(&payload[start..])
}

fn parse_isobmff_iinf_items(data: &[u8]) -> (Option<u32>, Option<u32>) {
    if data.len() < 6 {
        return (None, None);
    }
    let version = data[0];
    let (entry_count, mut pos) = if version == 0 {
        let count = u16::from_be_bytes([data[4], data[5]]) as usize;
        (count, 6usize)
    } else {
        if data.len() < 8 {
            return (None, None);
        }
        let count = u32::from_be_bytes([data[4], data[5], data[6], data[7]]) as usize;
        (count, 8usize)
    };

    let mut exif_id: Option<u32> = None;
    let mut xmp_id: Option<u32> = None;
    let limit = entry_count.min(MAX_INFE_ENTRIES);

    for _ in 0..limit {
        if exif_id.is_some() && xmp_id.is_some() {
            break;
        }
        let Some((box_type, body_start, body_end)) = parse_box_header(data, pos, data.len()) else {
            break;
        };
        pos = body_end;
        if &box_type != b"infe" {
            continue;
        }
        let infe = &data[body_start..body_end];
        if infe.len() < 4 {
            continue;
        }
        let infe_ver = infe[0];
        let mut p = 4usize;
        let Some(item_id) = (if infe_ver == 2 {
            read_u16_be(infe, &mut p).map(|v| v as u32)
        } else if infe_ver == 3 {
            read_u32_be(infe, &mut p)
        } else {
            continue;
        }) else {
            break;
        };
        // Skip item_protection_index (2 bytes).
        if read_u16_be(infe, &mut p).is_none() {
            break;
        }
        let Some(type_end) = p.checked_add(4) else {
            break;
        };
        let Some(item_type) = infe.get(p..type_end) else {
            break;
        };
        if exif_id.is_none() && item_type == b"Exif" {
            exif_id = Some(item_id);
        } else if xmp_id.is_none() && item_type == b"mime" {
            // ISO/IEC 23008-12 infe mime layout: item_name\0 content_type\0 [content_encoding\0]
            if let Some(after_type) = infe.get(type_end..) {
                if let Some(name_end) = after_type.iter().position(|&b| b == 0) {
                    if let Some(after_name) = after_type.get(name_end + 1..) {
                        let ct_end = after_name
                            .iter()
                            .position(|&b| b == 0)
                            .unwrap_or(after_name.len());
                        let content_type = &after_name[..ct_end];
                        if content_type == b"application/rdf+xml" {
                            let is_uncompressed = matches!(
                                after_name.get(ct_end + 1..),
                                None | Some([]) | Some([0, ..])
                            );
                            if is_uncompressed {
                                xmp_id = Some(item_id);
                            }
                        }
                    }
                }
            }
        }
    }

    (exif_id, xmp_id)
}

fn read_isobmff_item_payload<R: Read + Seek>(
    reader: &mut R,
    iloc: &[u8],
    idat_slice: Option<&[u8]>,
    target_id: u32,
    max_size: u64,
) -> io::Result<Option<Vec<u8>>> {
    let Some(item) = parse_isobmff_iloc(iloc, target_id) else {
        return Ok(None);
    };
    let _ = item.item_id;

    let mut payload = Vec::new();
    match item.construction_method {
        0 => {
            for extent in item.extents {
                if extent.length == 0 {
                    continue;
                }
                let next_len = match (payload.len() as u64).checked_add(extent.length) {
                    Some(v) if v <= max_size => v as usize,
                    _ => return Ok(None),
                };
                let abs_offset = match item.base_offset.checked_add(extent.offset) {
                    Some(v) => v,
                    None => return Ok(None),
                };
                if !seek_start_safe(reader, abs_offset)? {
                    return Ok(None);
                }
                let start = payload.len();
                payload.resize(next_len, 0);
                if !read_exact_or_eof(reader, &mut payload[start..])? {
                    return Ok(None);
                }
            }
        }
        1 => {
            let Some(idat) = idat_slice else {
                return Ok(None);
            };
            for extent in item.extents {
                if extent.length == 0 {
                    continue;
                }
                let start_off = match item.base_offset.checked_add(extent.offset) {
                    Some(v) => match usize::try_from(v) {
                        Ok(u) => u,
                        Err(_) => return Ok(None),
                    },
                    None => return Ok(None),
                };
                let len = match usize::try_from(extent.length) {
                    Ok(u) => u,
                    Err(_) => return Ok(None),
                };
                if payload.len().saturating_add(len) as u64 > max_size {
                    return Ok(None);
                }
                let Some(end_off) = start_off.checked_add(len) else {
                    return Ok(None);
                };
                let Some(chunk) = idat.get(start_off..end_off) else {
                    return Ok(None);
                };
                payload.extend_from_slice(chunk);
            }
        }
        _ => return Ok(None),
    }

    Ok(Some(payload))
}

fn parse_isobmff_ingest<R: Read + Seek>(reader: &mut R) -> io::Result<IngestMetadata> {
    let mut offset: u64 = 0;
    let mut head = [0u8; 8];
    let mut ext = [0u8; 8];

    for _ in 0..MAX_ISOBMFF_BOXES {
        if !seek_start_safe(reader, offset)? {
            return Ok(IngestMetadata::default());
        }
        if !read_exact_or_eof(reader, &mut head)? {
            return Ok(IngestMetadata::default());
        }

        let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as u64;
        let box_type = [head[4], head[5], head[6], head[7]];

        let (total_size, hdr_size) = if size32 == 1 {
            if !read_exact_or_eof(reader, &mut ext)? {
                return Ok(IngestMetadata::default());
            }
            let s64 = u64::from_be_bytes(ext);
            if s64 < 16 {
                return Ok(IngestMetadata::default());
            }
            (Some(s64), 16u64)
        } else if size32 == 0 {
            (None, 8u64)
        } else if size32 < 8 {
            return Ok(IngestMetadata::default());
        } else {
            (Some(size32), 8u64)
        };

        if &box_type == b"meta" {
            let meta_payload_len = match total_size {
                Some(s) => s - hdr_size,
                None => return Ok(IngestMetadata::default()),
            };
            if !(4..=MAX_META_BOX_SIZE).contains(&meta_payload_len) {
                return Ok(IngestMetadata::default());
            }
            let mut meta = vec![0u8; meta_payload_len as usize];
            if !read_exact_or_eof(reader, &mut meta)? {
                return Ok(IngestMetadata::default());
            }
            return parse_isobmff_meta_ingest(reader, &meta);
        }

        match total_size {
            Some(s) => {
                offset = match offset.checked_add(s) {
                    Some(v) => v,
                    None => return Ok(IngestMetadata::default()),
                };
            }
            None => return Ok(IngestMetadata::default()),
        }
    }

    Ok(IngestMetadata::default())
}

fn parse_isobmff_meta_ingest<R: Read + Seek>(
    reader: &mut R,
    meta: &[u8],
) -> io::Result<IngestMetadata> {
    let mut pos = 4usize;
    let mut iinf_slice: Option<&[u8]> = None;
    let mut iloc_slice: Option<&[u8]> = None;
    let mut idat_slice: Option<&[u8]> = None;

    for _ in 0..MAX_ISOBMFF_CHILD_BOXES {
        let Some((box_type, body_start, body_end)) = parse_box_header(meta, pos, meta.len()) else {
            break;
        };
        pos = body_end;
        match &box_type {
            b"iinf" => iinf_slice = Some(&meta[body_start..body_end]),
            b"iloc" => iloc_slice = Some(&meta[body_start..body_end]),
            b"idat" => idat_slice = Some(&meta[body_start..body_end]),
            _ => {}
        }
    }

    let (Some(iinf), Some(iloc)) = (iinf_slice, iloc_slice) else {
        return Ok(IngestMetadata::default());
    };
    let (exif_item_id, xmp_item_id) = parse_isobmff_iinf_items(iinf);
    let mut out = IngestMetadata::default();

    if let Some(exif_id) = exif_item_id {
        if let Some(payload) =
            read_isobmff_item_payload(reader, iloc, idat_slice, exif_id, MAX_EXIF_PAYLOAD_SIZE)?
        {
            if payload.len() >= 12 {
                let tiff_offset =
                    u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
                if let Some(start) = 4usize.checked_add(tiff_offset) {
                    if let Some(tiff_bytes) = payload.get(start..) {
                        if let Ok(parsed) = parse_exif_ingest_payload_bytes(tiff_bytes) {
                            out.exif = parsed.exif;
                            out.capture = parsed.capture;
                            out.credit.artist = parsed.credit.artist;
                            out.credit.copyright = parsed.credit.copyright;
                        }
                    }
                }
            }
        }
    }

    if let Some(xmp_id) = xmp_item_id {
        if let Some(payload) =
            read_isobmff_item_payload(reader, iloc, idat_slice, xmp_id, MAX_XMP_PAYLOAD_SIZE)?
        {
            out.credit.creator = extract_xmp_creator(&payload);
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Minimal safe TIFF / EXIF parser (allow-list only)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    #[inline]
    fn u16(self, b: &[u8]) -> Option<u16> {
        if b.len() < 2 {
            return None;
        }
        Some(match self {
            Endian::Little => u16::from_le_bytes([b[0], b[1]]),
            Endian::Big => u16::from_be_bytes([b[0], b[1]]),
        })
    }

    #[inline]
    fn i16(self, b: &[u8]) -> Option<i16> {
        if b.len() < 2 {
            return None;
        }
        Some(match self {
            Endian::Little => i16::from_le_bytes([b[0], b[1]]),
            Endian::Big => i16::from_be_bytes([b[0], b[1]]),
        })
    }

    #[inline]
    fn u32(self, b: &[u8]) -> Option<u32> {
        if b.len() < 4 {
            return None;
        }
        Some(match self {
            Endian::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Endian::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        })
    }

    #[inline]
    fn i32(self, b: &[u8]) -> Option<i32> {
        if b.len() < 4 {
            return None;
        }
        Some(match self {
            Endian::Little => i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Endian::Big => i32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        })
    }

    #[inline]
    fn f32(self, b: &[u8]) -> Option<f32> {
        if b.len() < 4 {
            return None;
        }
        Some(match self {
            Endian::Little => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            Endian::Big => f32::from_be_bytes([b[0], b[1], b[2], b[3]]),
        })
    }

    #[inline]
    fn f64(self, b: &[u8]) -> Option<f64> {
        if b.len() < 8 {
            return None;
        }
        Some(match self {
            Endian::Little => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            Endian::Big => f64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        })
    }
}

fn parse_tiff_endianness(magic: &[u8]) -> Option<Endian> {
    if magic.len() < 4 {
        return None;
    }
    if magic == b"II\x2A\x00" {
        Some(Endian::Little)
    } else if magic == b"MM\x00\x2A" {
        Some(Endian::Big)
    } else {
        None
    }
}

fn tiff_type_size(field_type: u16) -> Option<u64> {
    match field_type {
        TYPE_BYTE | TYPE_ASCII | TYPE_SBYTE | TYPE_UNDEFINED => Some(1),
        TYPE_SHORT | TYPE_SSHORT => Some(2),
        TYPE_LONG | TYPE_SLONG | TYPE_FLOAT | TYPE_IFD => Some(4),
        TYPE_RATIONAL | TYPE_SRATIONAL | TYPE_DOUBLE => Some(8),
        _ => None,
    }
}

fn parse_exif_payload_bytes(raw: &[u8]) -> io::Result<PhotoExif> {
    let slice = if raw.starts_with(EXIF_HEADER) {
        &raw[EXIF_HEADER.len()..]
    } else {
        raw
    };
    let mut cursor = Cursor::new(slice);
    parse_tiff(&mut cursor, 0, Some(slice.len() as u64))
}

fn parse_exif_ingest_payload_bytes(raw: &[u8]) -> io::Result<IngestMetadata> {
    let slice = if raw.starts_with(EXIF_HEADER) {
        &raw[EXIF_HEADER.len()..]
    } else {
        raw
    };
    let mut cursor = Cursor::new(slice);
    parse_tiff_ingest(&mut cursor, 0, Some(slice.len() as u64))
}

fn decode_raw_exif_bytes(bytes: &[u8]) -> Option<String> {
    // Strip trailing NUL terminator bytes; preserve raw interior text.
    let end = bytes.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let trimmed = &bytes[..end];
    if trimmed.is_empty() {
        return None;
    }
    let decoded = match std::str::from_utf8(trimmed) {
        Ok(s) => s.to_owned(),
        Err(_) => trimmed.iter().map(|&b| b as char).collect(),
    };
    Some(decoded)
}

fn decode_exif_string(bytes: &[u8]) -> Option<String> {
    // Preserve interior control chars so `clean_text` collapses them to spaces
    // just like `photoExif.js`.
    let decoded = decode_raw_exif_bytes(bytes)?;
    clean_text(&decoded)
}

fn decode_raw_exif_string(bytes: &[u8]) -> Option<String> {
    let decoded = decode_raw_exif_bytes(bytes)?;
    let trimmed = decoded.trim();
    if trimmed.is_empty() {
        return None;
    }
    let capped = truncate_utf8_bytes(trimmed, MAX_TAG_STRING_BYTES).trim_end();
    if capped.is_empty() {
        None
    } else {
        Some(capped.to_owned())
    }
}

#[derive(Clone, Copy)]
struct TiffCtx {
    base: u64,
    len: Option<u64>,
    endian: Endian,
}

#[derive(Clone, Copy)]
struct IfdEntry {
    tag: u16,
    field_type: u16,
    count: u32,
    value_or_offset: [u8; 4],
}

fn read_tag_bytes<R: Read + Seek>(
    reader: &mut R,
    ctx: TiffCtx,
    entry: IfdEntry,
    max_len: usize,
) -> io::Result<Option<Vec<u8>>> {
    let Some(elem_size) = tiff_type_size(entry.field_type) else {
        return Ok(None);
    };
    let Some(total_len) = (entry.count as u64).checked_mul(elem_size) else {
        return Ok(None);
    };
    if total_len == 0 {
        return Ok(None);
    }
    let read_len = (total_len.min(max_len as u64)) as usize;
    if total_len <= 4 {
        return Ok(Some(entry.value_or_offset[..read_len].to_vec()));
    }
    let Some(rel_off) = ctx.endian.u32(&entry.value_or_offset).map(|v| v as u64) else {
        return Ok(None);
    };
    if let Some(bound) = ctx.len {
        let Some(end) = rel_off.checked_add(read_len as u64) else {
            return Ok(None);
        };
        if end > bound {
            return Ok(None);
        }
    }
    let Some(abs_off) = ctx.base.checked_add(rel_off) else {
        return Ok(None);
    };
    if !seek_start_safe(reader, abs_off)? {
        return Ok(None);
    }
    let mut buf = vec![0u8; read_len];
    if !read_exact_or_eof(reader, &mut buf)? {
        return Ok(None);
    }
    Ok(Some(buf))
}

fn read_tag_string<R: Read + Seek>(
    reader: &mut R,
    ctx: TiffCtx,
    entry: IfdEntry,
) -> io::Result<Option<String>> {
    if entry.field_type != TYPE_ASCII
        && entry.field_type != TYPE_BYTE
        && entry.field_type != TYPE_UNDEFINED
    {
        return Ok(None);
    }
    let Some(bytes) = read_tag_bytes(reader, ctx, entry, MAX_TAG_STRING_BYTES)? else {
        return Ok(None);
    };
    Ok(decode_exif_string(&bytes))
}

fn read_tag_raw_string<R: Read + Seek>(
    reader: &mut R,
    ctx: TiffCtx,
    entry: IfdEntry,
) -> io::Result<Option<String>> {
    if entry.field_type != TYPE_ASCII
        && entry.field_type != TYPE_BYTE
        && entry.field_type != TYPE_UNDEFINED
    {
        return Ok(None);
    }
    let Some(bytes) = read_tag_bytes(reader, ctx, entry, MAX_TAG_STRING_BYTES)? else {
        return Ok(None);
    };
    Ok(decode_raw_exif_string(&bytes))
}

fn read_tag_number<R: Read + Seek>(
    reader: &mut R,
    ctx: TiffCtx,
    entry: IfdEntry,
) -> io::Result<Option<f64>> {
    if entry.count == 0 {
        return Ok(None);
    }
    // Always read only the first entry (matches `photoExif.js` array[0]).
    let single = IfdEntry { count: 1, ..entry };
    let Some(bytes) = read_tag_bytes(reader, ctx, single, 8)? else {
        return Ok(None);
    };
    let val = match entry.field_type {
        TYPE_BYTE => bytes.first().map(|&b| b as f64),
        TYPE_SBYTE => bytes.first().map(|&b| (b as i8) as f64),
        TYPE_SHORT => ctx.endian.u16(&bytes).map(|v| v as f64),
        TYPE_SSHORT => ctx.endian.i16(&bytes).map(|v| v as f64),
        TYPE_LONG | TYPE_IFD => ctx.endian.u32(&bytes).map(|v| v as f64),
        TYPE_SLONG => ctx.endian.i32(&bytes).map(|v| v as f64),
        TYPE_FLOAT => ctx.endian.f32(&bytes).map(|v| v as f64),
        TYPE_DOUBLE => ctx.endian.f64(&bytes),
        TYPE_RATIONAL => {
            if bytes.len() < 8 {
                None
            } else {
                match (ctx.endian.u32(&bytes[..4]), ctx.endian.u32(&bytes[4..8])) {
                    (Some(num), Some(den)) if den != 0 => Some((num as f64) / (den as f64)),
                    _ => None,
                }
            }
        }
        TYPE_SRATIONAL => {
            if bytes.len() < 8 {
                None
            } else {
                match (ctx.endian.i32(&bytes[..4]), ctx.endian.i32(&bytes[4..8])) {
                    (Some(num), Some(den)) if den != 0 => Some((num as f64) / (den as f64)),
                    _ => None,
                }
            }
        }
        _ => None,
    };
    Ok(val)
}

fn read_ifd_offset_ptr(endian: Endian, entry: IfdEntry) -> Option<u64> {
    if entry.count == 0 {
        return None;
    }
    match entry.field_type {
        TYPE_LONG | TYPE_IFD => endian.u32(&entry.value_or_offset).map(|v| v as u64),
        TYPE_SHORT => endian.u16(&entry.value_or_offset).map(|v| v as u64),
        _ => None,
    }
}

fn read_ifd_entries<R: Read + Seek>(
    reader: &mut R,
    ctx: TiffCtx,
    ifd_rel_offset: u64,
) -> io::Result<Vec<IfdEntry>> {
    if ifd_rel_offset == 0 {
        return Ok(Vec::new());
    }
    if let Some(bound) = ctx.len {
        let Some(end) = ifd_rel_offset.checked_add(2) else {
            return Ok(Vec::new());
        };
        if end > bound {
            return Ok(Vec::new());
        }
    }
    let Some(abs_off) = ctx.base.checked_add(ifd_rel_offset) else {
        return Ok(Vec::new());
    };
    if !seek_start_safe(reader, abs_off)? {
        return Ok(Vec::new());
    }
    let mut count_buf = [0u8; 2];
    if !read_exact_or_eof(reader, &mut count_buf)? {
        return Ok(Vec::new());
    }
    let Some(raw_count) = ctx.endian.u16(&count_buf) else {
        return Ok(Vec::new());
    };
    let count = (raw_count as usize).min(MAX_IFD_ENTRIES);
    let table_bytes_len = count.saturating_mul(12);
    if let Some(bound) = ctx.len {
        let end = ifd_rel_offset
            .saturating_add(2)
            .saturating_add(table_bytes_len as u64);
        if end > bound {
            let avail = bound.saturating_sub(ifd_rel_offset.saturating_add(2));
            let fit = (avail / 12) as usize;
            return read_n_entries(reader, ctx.endian, fit);
        }
    }
    read_n_entries(reader, ctx.endian, count)
}

fn read_n_entries<R: Read>(
    reader: &mut R,
    endian: Endian,
    count: usize,
) -> io::Result<Vec<IfdEntry>> {
    let mut raw = vec![0u8; count.saturating_mul(12)];
    let got = read_some_all(reader, &mut raw)?;
    let full_entries = got / 12;
    let mut entries = Vec::with_capacity(full_entries);
    for chunk in raw[..full_entries * 12].as_chunks::<12>().0 {
        let (Some(tag), Some(field_type), Some(val_count)) = (
            endian.u16(&chunk[0..2]),
            endian.u16(&chunk[2..4]),
            endian.u32(&chunk[4..8]),
        ) else {
            break;
        };
        let value_or_offset = [chunk[8], chunk[9], chunk[10], chunk[11]];
        entries.push(IfdEntry {
            tag,
            field_type,
            count: val_count,
            value_or_offset,
        });
    }
    Ok(entries)
}

fn parse_tiff<R: Read + Seek>(
    reader: &mut R,
    tiff_base: u64,
    tiff_len: Option<u64>,
) -> io::Result<PhotoExif> {
    parse_tiff_inner(reader, tiff_base, tiff_len, None)
}

fn parse_tiff_ingest<R: Read + Seek>(
    reader: &mut R,
    tiff_base: u64,
    tiff_len: Option<u64>,
) -> io::Result<IngestMetadata> {
    let mut capture = CaptureMetadata::default();
    let mut credit = CreditMetadata::default();
    let exif = parse_tiff_inner(reader, tiff_base, tiff_len, Some((&mut capture, &mut credit)))?;
    Ok(IngestMetadata {
        exif,
        capture,
        credit,
    })
}

fn parse_tiff_inner<R: Read + Seek>(
    reader: &mut R,
    tiff_base: u64,
    tiff_len: Option<u64>,
    mut ingest: Option<(&mut CaptureMetadata, &mut CreditMetadata)>,
) -> io::Result<PhotoExif> {
    if !seek_start_safe(reader, tiff_base)? {
        return Ok(PhotoExif::default());
    }
    let mut header = [0u8; 8];
    if !read_exact_or_eof(reader, &mut header)? {
        return Ok(PhotoExif::default());
    }
    let Some(endian) = parse_tiff_endianness(&header[0..4]) else {
        return Ok(PhotoExif::default());
    };
    let Some(ifd0_offset) = endian.u32(&header[4..8]).map(|v| v as u64) else {
        return Ok(PhotoExif::default());
    };

    let ctx = TiffCtx {
        base: tiff_base,
        len: tiff_len,
        endian,
    };

    let mut out = PhotoExif::default();
    let mut exif_ifd_offset: Option<u64> = None;

    // IFD0: Make, Model, pointer to ExifIFD (and in ingest mode: ModifyDate, Artist, Copyright).
    let ifd0 = read_ifd_entries(reader, ctx, ifd0_offset)?;
    for entry in ifd0 {
        match entry.tag {
            TAG_MAKE if out.make.is_none() => {
                out.make = read_tag_string(reader, ctx, entry)?;
            }
            TAG_MODEL if out.model.is_none() => {
                out.model = read_tag_string(reader, ctx, entry)?;
            }
            TAG_EXIF_IFD if exif_ifd_offset.is_none() => {
                exif_ifd_offset = read_ifd_offset_ptr(ctx.endian, entry);
            }
            _ => {
                if let Some((ref mut capture, ref mut credit)) = ingest {
                    match entry.tag {
                        TAG_MODIFY_DATE if capture.modify_date.is_none() => {
                            capture.modify_date = read_tag_raw_string(reader, ctx, entry)?;
                        }
                        TAG_ARTIST if credit.artist.is_none() => {
                            credit.artist = read_tag_raw_string(reader, ctx, entry)?;
                        }
                        TAG_COPYRIGHT if credit.copyright.is_none() => {
                            credit.copyright = read_tag_raw_string(reader, ctx, entry)?;
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    // ExifIFD: LensModel, FocalLength, FNumber, ExposureTime, ISO
    // (and in ingest mode: DateTimeOriginal, CreateDate, OffsetTime*).
    if let Some(sub_offset) = exif_ifd_offset {
        // Avoid trivial self-cycle.
        if sub_offset != ifd0_offset {
            let exif_ifd = read_ifd_entries(reader, ctx, sub_offset)?;
            for entry in exif_ifd {
                match entry.tag {
                    TAG_LENS_MODEL if out.lens.is_none() => {
                        out.lens = read_tag_string(reader, ctx, entry)?;
                    }
                    TAG_FOCAL_LENGTH if out.focal_length.is_none() => {
                        out.focal_length = read_tag_number(reader, ctx, entry)?
                            .and_then(clean_focal_length);
                    }
                    TAG_FNUMBER if out.aperture.is_none() => {
                        out.aperture = read_tag_number(reader, ctx, entry)?
                            .and_then(clean_aperture);
                    }
                    TAG_EXPOSURE_TIME if out.exposure_time.is_none() => {
                        out.exposure_time = read_tag_number(reader, ctx, entry)?
                            .and_then(clean_exposure_time);
                    }
                    TAG_ISO if out.iso.is_none() => {
                        out.iso = read_tag_number(reader, ctx, entry)?.and_then(clean_iso);
                    }
                    _ => {
                        if let Some((ref mut capture, _)) = ingest {
                            match entry.tag {
                                TAG_DATE_TIME_ORIGINAL if capture.date_time_original.is_none() => {
                                    capture.date_time_original =
                                        read_tag_raw_string(reader, ctx, entry)?;
                                }
                                TAG_DATE_TIME_DIGITIZED if capture.create_date.is_none() => {
                                    capture.create_date = read_tag_raw_string(reader, ctx, entry)?;
                                }
                                TAG_OFFSET_TIME if capture.offset_time.is_none() => {
                                    capture.offset_time = read_tag_raw_string(reader, ctx, entry)?;
                                }
                                TAG_OFFSET_TIME_ORIGINAL
                                    if capture.offset_time_original.is_none() =>
                                {
                                    capture.offset_time_original =
                                        read_tag_raw_string(reader, ctx, entry)?;
                                }
                                TAG_OFFSET_TIME_DIGITIZED
                                    if capture.offset_time_digitized.is_none() =>
                                {
                                    capture.offset_time_digitized =
                                        read_tag_raw_string(reader, ctx, entry)?;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_junk_raf_and_empty() {
        assert_eq!(extract_photo_exif_from_slice(b""), PhotoExif::default());
        assert_eq!(
            extract_photo_exif_from_slice(b"FUJIFILMCCD-RAW not a real file, long enough to be sniffed"),
            PhotoExif::default()
        );
    }

    #[test]
    fn test_heic_fixture() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../__tests__/fixtures/hevc-rotated-exif.heic");
        let parsed = extract_photo_exif_from_path(&path);
        assert_eq!(
            parsed,
            Some(PhotoExif {
                make: Some("PicPeak Test".to_owned()),
                ..PhotoExif::default()
            })
        );
    }

    #[test]
    fn test_heic_no_camera_fields() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../__tests__/fixtures/hevc-display-p3.heic");
        assert_eq!(extract_photo_exif_from_path(&path), Some(PhotoExif::default()));
    }

    #[test]
    fn test_missing_file_returns_none() {
        let path = Path::new("/tmp/definitely-does-not-exist-photo-exif-12345.jpg");
        assert_eq!(extract_photo_exif_from_path(path), None);
    }

    #[test]
    fn test_directory_returns_none() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert_eq!(extract_photo_exif_from_path(path), None);
        assert_eq!(extract_ingest_metadata_from_path(path), None);
    }

    // -----------------------------------------------------------------------
    // Synthetic container builders for ingest metadata tests
    // -----------------------------------------------------------------------

    fn push_le_entry(buf: &mut Vec<u8>, tag: u16, ty: u16, count: u32, val: [u8; 4]) {
        buf.extend_from_slice(&tag.to_le_bytes());
        buf.extend_from_slice(&ty.to_le_bytes());
        buf.extend_from_slice(&count.to_le_bytes());
        buf.extend_from_slice(&val);
    }

    fn build_tiff_with_ingest_tags() -> Vec<u8> {
        let mut tiff = Vec::new();
        // Header: II 0x002A, IFD0 at offset 8.
        tiff.extend_from_slice(b"II\x2A\x00");
        tiff.extend_from_slice(&8u32.to_le_bytes());

        // IFD0: 8 entries (Make, Model, Software, ModifyDate, Artist, Copyright, ExifIFD, GPSInfo).
        let ifd0_count: u16 = 8;
        let exif_ifd_offset: u32 = 8 + 2 + (ifd0_count as u32) * 12 + 4;
        // ExifIFD: 9 entries (ExposureTime, FNumber, ISO, DateTimeOriginal, CreateDate,
        // OffsetTime, OffsetTimeOriginal, OffsetTimeDigitized, FocalLength, LensModel -> 10 entries).
        let exif_ifd_count: u16 = 12; // + BodySerialNumber + CameraOwnerName
        let mut data_offset: u32 = exif_ifd_offset + 2 + (exif_ifd_count as u32) * 12 + 4;
        let mut data = Vec::new();

        let add_bytes = |data: &mut Vec<u8>, data_offset: &mut u32, bytes: &[u8]| -> (u32, [u8; 4]) {
            let count = bytes.len() as u32;
            let val = if bytes.len() <= 4 {
                let mut v = [0u8; 4];
                v[..bytes.len()].copy_from_slice(bytes);
                v
            } else {
                let off = *data_offset;
                data.extend_from_slice(bytes);
                *data_offset += count;
                off.to_le_bytes()
            };
            (count, val)
        };

        let make = add_bytes(&mut data, &mut data_offset, b"Canon\0");
        let model = add_bytes(&mut data, &mut data_offset, b"EOS R5\0");
        let software = add_bytes(&mut data, &mut data_offset, b"SecretEdit 9.0\0");
        let modify = add_bytes(&mut data, &mut data_offset, b"2026:07:04 12:30:45\0");
        let artist = add_bytes(&mut data, &mut data_offset, b"  Jane Doe  \0\0");
        let copyright = add_bytes(&mut data, &mut data_offset, b"\xA9 2026 Ren\xE9 Studio\0");

        let exposure = {
            let off = data_offset;
            data.extend_from_slice(&1u32.to_le_bytes());
            data.extend_from_slice(&250u32.to_le_bytes());
            data_offset += 8;
            off.to_le_bytes()
        };
        let fnumber = {
            let off = data_offset;
            data.extend_from_slice(&28u32.to_le_bytes());
            data.extend_from_slice(&10u32.to_le_bytes());
            data_offset += 8;
            off.to_le_bytes()
        };
        let focal = {
            let off = data_offset;
            data.extend_from_slice(&50u32.to_le_bytes());
            data.extend_from_slice(&1u32.to_le_bytes());
            data_offset += 8;
            off.to_le_bytes()
        };
        let dto = add_bytes(&mut data, &mut data_offset, b"2026:07:04 10:15:30\0");
        let create = add_bytes(&mut data, &mut data_offset, b"2026:07:04 10:15:31\0");
        let off_time = add_bytes(&mut data, &mut data_offset, b"+01:00\0");
        let off_orig = add_bytes(&mut data, &mut data_offset, b"+02:00\0");
        let off_dig = add_bytes(&mut data, &mut data_offset, b"-05:00\0");
        let serial = add_bytes(&mut data, &mut data_offset, b"SN123456789\0");
        let owner = add_bytes(&mut data, &mut data_offset, b"Private Owner\0");
        let lens = add_bytes(&mut data, &mut data_offset, b"RF50mm F1.2 L USM\0");

        // Write IFD0.
        tiff.extend_from_slice(&ifd0_count.to_le_bytes());
        push_le_entry(&mut tiff, TAG_MAKE, TYPE_ASCII, make.0, make.1);
        push_le_entry(&mut tiff, TAG_MODEL, TYPE_ASCII, model.0, model.1);
        push_le_entry(&mut tiff, 0x0131, TYPE_ASCII, software.0, software.1); // Software (must never leak)
        push_le_entry(&mut tiff, TAG_MODIFY_DATE, TYPE_ASCII, modify.0, modify.1);
        push_le_entry(&mut tiff, TAG_ARTIST, TYPE_ASCII, artist.0, artist.1);
        push_le_entry(&mut tiff, TAG_COPYRIGHT, TYPE_ASCII, copyright.0, copyright.1);
        push_le_entry(&mut tiff, TAG_EXIF_IFD, TYPE_LONG, 1, exif_ifd_offset.to_le_bytes());
        push_le_entry(&mut tiff, 0x8825, TYPE_LONG, 1, 0u32.to_le_bytes()); // GPSInfo (must never leak)
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD

        // Write ExifIFD.
        tiff.extend_from_slice(&exif_ifd_count.to_le_bytes());
        push_le_entry(&mut tiff, TAG_EXPOSURE_TIME, TYPE_RATIONAL, 1, exposure);
        push_le_entry(&mut tiff, TAG_FNUMBER, TYPE_RATIONAL, 1, fnumber);
        push_le_entry(&mut tiff, TAG_ISO, TYPE_SHORT, 1, [0x90, 0x01, 0, 0]); // ISO 400
        push_le_entry(&mut tiff, TAG_DATE_TIME_ORIGINAL, TYPE_ASCII, dto.0, dto.1);
        push_le_entry(&mut tiff, TAG_DATE_TIME_DIGITIZED, TYPE_ASCII, create.0, create.1);
        push_le_entry(&mut tiff, TAG_OFFSET_TIME, TYPE_ASCII, off_time.0, off_time.1);
        push_le_entry(&mut tiff, TAG_OFFSET_TIME_ORIGINAL, TYPE_ASCII, off_orig.0, off_orig.1);
        push_le_entry(&mut tiff, TAG_OFFSET_TIME_DIGITIZED, TYPE_ASCII, off_dig.0, off_dig.1);
        push_le_entry(&mut tiff, TAG_FOCAL_LENGTH, TYPE_RATIONAL, 1, focal);
        push_le_entry(&mut tiff, 0xA431, TYPE_ASCII, serial.0, serial.1); // BodySerialNumber
        push_le_entry(&mut tiff, 0xA430, TYPE_ASCII, owner.0, owner.1); // CameraOwnerName
        push_le_entry(&mut tiff, TAG_LENS_MODEL, TYPE_ASCII, lens.0, lens.1);
        tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD

        tiff.extend_from_slice(&data);
        tiff
    }

    fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
        let mut seg = Vec::with_capacity(4 + payload.len());
        seg.push(0xFF);
        seg.push(marker);
        seg.extend_from_slice(&((payload.len() + 2) as u16).to_be_bytes());
        seg.extend_from_slice(payload);
        seg
    }

    fn png_chunk(chunk_type: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = Vec::with_capacity(12 + data.len());
        c.extend_from_slice(&(data.len() as u32).to_be_bytes());
        c.extend_from_slice(chunk_type);
        c.extend_from_slice(data);
        c.extend_from_slice(&0u32.to_be_bytes()); // CRC not checked by scanner
        c
    }

    fn webp_chunk(fourcc: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut c = Vec::with_capacity(8 + data.len() + (data.len() & 1));
        c.extend_from_slice(fourcc);
        c.extend_from_slice(&(data.len() as u32).to_le_bytes());
        c.extend_from_slice(data);
        if data.len() & 1 == 1 {
            c.push(0);
        }
        c
    }

    fn assert_full_ingest(meta: &IngestMetadata, expect_creator: Option<&str>) {
        assert_eq!(
            meta.exif,
            PhotoExif {
                make: Some("Canon".to_owned()),
                model: Some("EOS R5".to_owned()),
                lens: Some("RF50mm F1.2 L USM".to_owned()),
                focal_length: Some(50.0),
                aperture: Some(2.8),
                exposure_time: Some(0.004),
                iso: Some(400.0),
            }
        );
        assert_eq!(
            meta.capture,
            CaptureMetadata {
                date_time_original: Some("2026:07:04 10:15:30".to_owned()),
                create_date: Some("2026:07:04 10:15:31".to_owned()),
                modify_date: Some("2026:07:04 12:30:45".to_owned()),
                offset_time_original: Some("+02:00".to_owned()),
                offset_time_digitized: Some("-05:00".to_owned()),
                offset_time: Some("+01:00".to_owned()),
            }
        );
        assert_eq!(
            meta.credit,
            CreditMetadata {
                artist: Some("Jane Doe".to_owned()),
                creator: expect_creator.map(|s| s.to_owned()),
                copyright: Some("© 2026 René Studio".to_owned()),
            }
        );
    }

    #[test]
    fn test_tiff_ingest_and_strict_allowlist_isolation() {
        let tiff = build_tiff_with_ingest_tags();
        let ingest = extract_ingest_metadata_from_slice(&tiff);
        assert_full_ingest(&ingest, None);

        // `extract_photo_exif_from_slice` MUST still return ONLY the 7 allow-listed tags.
        let exif_only = extract_photo_exif_from_slice(&tiff);
        assert_eq!(exif_only, ingest.exif);
        let json = exif_only.to_json_string();
        for forbidden in [
            "artist",
            "Jane Doe",
            "copyright",
            "René",
            "date",
            "2026:07:04",
            "offset",
            "+02:00",
            "SecretEdit",
            "SN123456789",
            "Private Owner",
            "gps",
        ] {
            assert!(!json.contains(forbidden), "unexpected leak: {forbidden}");
        }
    }

    #[test]
    fn test_jpeg_exif_then_late_xmp_and_fill_bytes() {
        let tiff = build_tiff_with_ingest_tags();
        let mut exif_payload = EXIF_HEADER.to_vec();
        exif_payload.extend_from_slice(&tiff);

        let xmp_xml = br#"<x:xmpmeta><rdf:RDF><rdf:Description><dc:creator><rdf:Seq><rdf:li>Alice &amp; Bob</rdf:li><rdf:li>Carol</rdf:li></rdf:Seq></dc:creator></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        let mut xmp_payload = XMP_APP1_HEADER.to_vec();
        xmp_payload.extend_from_slice(xmp_xml);

        let app2_pad = vec![0xAB; 40_000];

        let mut jpg = vec![0xFF, 0xD8];
        jpg.extend_from_slice(&[0xFF, 0xFF, 0xFF]); // fill bytes
        jpg.extend_from_slice(&jpeg_segment(0xE1, &exif_payload));
        jpg.extend_from_slice(&jpeg_segment(0xE2, &app2_pad));
        jpg.extend_from_slice(&jpeg_segment(0xE1, &xmp_payload));
        jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02]); // SOS

        let ingest = extract_ingest_metadata_from_slice(&jpg);
        assert_full_ingest(&ingest, Some("Alice & Bob, Carol"));
        assert_eq!(extract_photo_exif_from_slice(&jpg), ingest.exif);
    }

    #[test]
    fn test_jpeg_xmp_then_late_exif() {
        let tiff = build_tiff_with_ingest_tags();
        let mut exif_payload = EXIF_HEADER.to_vec();
        exif_payload.extend_from_slice(&tiff);

        let xmp_xml = br#"<rdf:Description dc:creator="Late EXIF Photographer"/>"#;
        let mut xmp_payload = XMP_APP1_HEADER.to_vec();
        xmp_payload.extend_from_slice(xmp_xml);

        let mut jpg = vec![0xFF, 0xD8];
        jpg.extend_from_slice(&jpeg_segment(0xE1, &xmp_payload));
        jpg.extend_from_slice(&jpeg_segment(0xE2, &vec![0u8; 50_000]));
        jpg.extend_from_slice(&jpeg_segment(0xE1, &exif_payload));
        jpg.extend_from_slice(&[0xFF, 0xD9]); // EOI

        let ingest = extract_ingest_metadata_from_slice(&jpg);
        assert_full_ingest(&ingest, Some("Late EXIF Photographer"));
    }

    #[test]
    fn test_png_exif_and_uncompressed_itxt_ignores_compressed() {
        let tiff = build_tiff_with_ingest_tags();
        let mut compressed_itxt = PNG_XMP_KEYWORD.to_vec();
        compressed_itxt.extend_from_slice(&[1, 0, 0, 0]); // compression_flag = 1
        compressed_itxt.extend_from_slice(br#"<rdf:Description dc:creator="Compressed"/>"#);

        let mut valid_itxt = PNG_XMP_KEYWORD.to_vec();
        valid_itxt.extend_from_slice(&[0, 0]); // uncompressed
        valid_itxt.extend_from_slice(b"en\0"); // language_tag
        valid_itxt.extend_from_slice(b"\0"); // translated_keyword
        valid_itxt.extend_from_slice(
            br#"<rdf:Description><dc:creator><rdf:Bag><rdf:li>PNG Author</rdf:li></rdf:Bag></dc:creator></rdf:Description>"#,
        );

        let mut png = PNG_SIGNATURE.to_vec();
        png.extend_from_slice(&png_chunk(b"IHDR", &[0u8; 13]));
        png.extend_from_slice(&png_chunk(b"iTXt", &compressed_itxt));
        png.extend_from_slice(&png_chunk(b"eXIf", &tiff));
        png.extend_from_slice(&png_chunk(b"iTXt", &valid_itxt));
        png.extend_from_slice(&png_chunk(b"IEND", &[]));

        let ingest = extract_ingest_metadata_from_slice(&png);
        assert_full_ingest(&ingest, Some("PNG Author"));
    }

    #[test]
    fn test_webp_exif_and_xmp() {
        let tiff = build_tiff_with_ingest_tags();
        // Odd length XMP payload tests RIFF even padding.
        let xmp_xml = br#"<rdf:Description dc:creator="WebP Artist"/>"#;
        let mut body = b"WEBP".to_vec();
        body.extend_from_slice(&webp_chunk(b"XMP ", xmp_xml));
        body.extend_from_slice(&webp_chunk(b"EXIF", &tiff));

        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&(body.len() as u32).to_le_bytes());
        webp.extend_from_slice(&body);

        let ingest = extract_ingest_metadata_from_slice(&webp);
        assert_full_ingest(&ingest, Some("WebP Artist"));
    }

    #[test]
    fn test_isobmff_exif_and_xmp_mime_item() {
        let box_bytes = |ty: &[u8; 4], body: &[u8]| -> Vec<u8> {
            let mut b = Vec::with_capacity(8 + body.len());
            b.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            b.extend_from_slice(ty);
            b.extend_from_slice(body);
            b
        };

        let tiff = build_tiff_with_ingest_tags();
        let mut exif_item = 0u32.to_be_bytes().to_vec(); // exif_tiff_header_offset = 0
        exif_item.extend_from_slice(&tiff);
        let xmp_item = br#"<rdf:Description dc:creator="HEIC Author"/>"#.to_vec();

        // infe v2 for item 1 (Exif)
        let mut infe1 = vec![2, 0, 0, 0];
        infe1.extend_from_slice(&1u16.to_be_bytes());
        infe1.extend_from_slice(&0u16.to_be_bytes());
        infe1.extend_from_slice(b"Exif\0");
        // infe v2 for item 2 (mime application/rdf+xml)
        let mut infe2 = vec![2, 0, 0, 0];
        infe2.extend_from_slice(&2u16.to_be_bytes());
        infe2.extend_from_slice(&0u16.to_be_bytes());
        infe2.extend_from_slice(b"mime\0application/rdf+xml\0");

        let mut iinf_body = vec![0, 0, 0, 0];
        iinf_body.extend_from_slice(&2u16.to_be_bytes());
        iinf_body.extend_from_slice(&box_bytes(b"infe", &infe1));
        iinf_body.extend_from_slice(&box_bytes(b"infe", &infe2));

        // idat holds both payloads (construction_method = 1).
        let mut idat_body = Vec::new();
        idat_body.extend_from_slice(&exif_item);
        let xmp_off = idat_body.len() as u32;
        idat_body.extend_from_slice(&xmp_item);

        // iloc v1, offset_size=4, length_size=4, base_offset_size=0, index_size=0.
        let mut iloc_body = vec![1, 0, 0, 0, 0x44, 0x00];
        iloc_body.extend_from_slice(&2u16.to_be_bytes());
        // item 1
        iloc_body.extend_from_slice(&1u16.to_be_bytes());
        iloc_body.extend_from_slice(&1u16.to_be_bytes()); // construction_method = idat
        iloc_body.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index
        iloc_body.extend_from_slice(&1u16.to_be_bytes()); // extent_count
        iloc_body.extend_from_slice(&0u32.to_be_bytes());
        iloc_body.extend_from_slice(&(exif_item.len() as u32).to_be_bytes());
        // item 2
        iloc_body.extend_from_slice(&2u16.to_be_bytes());
        iloc_body.extend_from_slice(&1u16.to_be_bytes());
        iloc_body.extend_from_slice(&0u16.to_be_bytes());
        iloc_body.extend_from_slice(&1u16.to_be_bytes());
        iloc_body.extend_from_slice(&xmp_off.to_be_bytes());
        iloc_body.extend_from_slice(&(xmp_item.len() as u32).to_be_bytes());

        let mut meta_body = vec![0, 0, 0, 0];
        meta_body.extend_from_slice(&box_bytes(b"iinf", &iinf_body));
        meta_body.extend_from_slice(&box_bytes(b"iloc", &iloc_body));
        meta_body.extend_from_slice(&box_bytes(b"idat", &idat_body));

        let mut heic = box_bytes(b"ftyp", b"heic\0\0\0\0heic");
        heic.extend_from_slice(&box_bytes(b"meta", &meta_body));

        let ingest = extract_ingest_metadata_from_slice(&heic);
        assert_full_ingest(&ingest, Some("HEIC Author"));
        assert_eq!(extract_photo_exif_from_slice(&heic), ingest.exif);
    }

    #[test]
    fn test_ingest_empty_and_missing() {
        assert_eq!(extract_ingest_metadata_from_slice(b""), IngestMetadata::default());
        assert_eq!(
            extract_ingest_metadata_from_slice(b"not an image"),
            IngestMetadata::default()
        );
        let path = Path::new("/tmp/definitely-does-not-exist-photo-exif-12345.jpg");
        assert_eq!(extract_ingest_metadata_from_path(path), None);
    }
}
