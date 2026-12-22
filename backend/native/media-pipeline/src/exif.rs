use crate::types::ImageFormat;

/// Detect image format from magic bytes (JPEG, PNG, WebP).
pub fn detect_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.len() >= 8 && bytes[..8] == [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A] {
        return Some(ImageFormat::Png);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::Webp);
    }
    None
}

/// Extract EXIF orientation tag `0x0112` (1..=8) from JPEG, PNG, or WebP bytes.
/// Returns `1` when missing, malformed, or out of range.
pub fn read_exif_orientation(bytes: &[u8], format: ImageFormat) -> u8 {
    let raw = match format {
        ImageFormat::Jpeg => extract_jpeg_exif(bytes).and_then(parse_tiff_orientation),
        ImageFormat::Png => extract_png_exif(bytes).and_then(parse_tiff_orientation),
        ImageFormat::Webp => extract_webp_exif(bytes).and_then(parse_tiff_orientation),
    };
    match raw {
        Some(v) if (1..=8).contains(&v) => v,
        _ => 1,
    }
}

/// Locate the TIFF payload inside a JPEG APP1 `Exif\0\0` segment.
fn extract_jpeg_exif(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut pos = 2usize;
    while pos + 1 < bytes.len() {
        // Skip fill bytes before marker.
        if bytes[pos] != 0xFF {
            pos += 1;
            continue;
        }
        while pos < bytes.len() && bytes[pos] == 0xFF {
            pos += 1;
        }
        let marker = *bytes.get(pos)?;
        pos += 1;

        // End of image or start of scan — EXIF APP1 precedes SOS.
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        // Standalone markers (TEM, RST0..RST7, SOI).
        if marker == 0x01 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }

        let len_bytes = bytes.get(pos..pos.checked_add(2)?)?;
        let seg_len = u16::from_be_bytes([len_bytes[0], len_bytes[1]]) as usize;
        if seg_len < 2 {
            return None;
        }
        let data_start = pos.checked_add(2)?;
        let data_end = pos.checked_add(seg_len)?;
        let payload = bytes.get(data_start..data_end)?;

        if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
            return payload.get(6..);
        }

        pos = data_end;
    }
    None
}

/// Locate the raw TIFF payload inside a PNG `eXIf` chunk.
fn extract_png_exif(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 8 {
        return None;
    }
    let mut pos = 8usize;
    while pos.checked_add(8)? <= bytes.len() {
        let len_bytes = bytes.get(pos..pos + 4)?;
        let chunk_len =
            u32::from_be_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        let chunk_type = bytes.get(pos + 4..pos + 8)?;
        let data_start = pos.checked_add(8)?;
        let data_end = data_start.checked_add(chunk_len)?;
        let next_pos = data_end.checked_add(4)?; // skip CRC
        if data_end > bytes.len() {
            return None;
        }
        if chunk_type == b"eXIf" {
            let payload = bytes.get(data_start..data_end)?;
            return Some(payload.strip_prefix(b"Exif\0\0").unwrap_or(payload));
        }
        if chunk_type == b"IEND" {
            return None;
        }
        pos = next_pos;
    }
    None
}

/// Locate the TIFF payload inside a WebP `EXIF` RIFF chunk.
fn extract_webp_exif(bytes: &[u8]) -> Option<&[u8]> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let mut pos = 12usize;
    while pos.checked_add(8)? <= bytes.len() {
        let chunk_id = bytes.get(pos..pos + 4)?;
        let len_bytes = bytes.get(pos + 4..pos + 8)?;
        let chunk_len =
            u32::from_le_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        let data_start = pos.checked_add(8)?;
        let data_end = data_start.checked_add(chunk_len)?;
        if data_end > bytes.len() {
            return None;
        }
        if chunk_id == b"EXIF" {
            let payload = bytes.get(data_start..data_end)?;
            return Some(payload.strip_prefix(b"Exif\0\0").unwrap_or(payload));
        }
        // RIFF chunks are padded to even byte boundaries.
        let padded = chunk_len.checked_add(chunk_len & 1)?;
        pos = data_start.checked_add(padded)?;
    }
    None
}

fn read_u16(data: &[u8], offset: usize, little_endian: bool) -> Option<u16> {
    let b = data.get(offset..offset.checked_add(2)?)?;
    Some(if little_endian {
        u16::from_le_bytes([b[0], b[1]])
    } else {
        u16::from_be_bytes([b[0], b[1]])
    })
}

fn read_u32(data: &[u8], offset: usize, little_endian: bool) -> Option<u32> {
    let b = data.get(offset..offset.checked_add(4)?)?;
    Some(if little_endian {
        u32::from_le_bytes([b[0], b[1], b[2], b[3]])
    } else {
        u32::from_be_bytes([b[0], b[1], b[2], b[3]])
    })
}

/// Parse TIFF header and IFD0 for Orientation tag (`0x0112`).
fn parse_tiff_orientation(tiff: &[u8]) -> Option<u8> {
    let byte_order = tiff.get(0..2)?;
    let little_endian = match byte_order {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };

    if read_u16(tiff, 2, little_endian)? != 0x002A {
        return None;
    }

    let ifd0_offset = read_u32(tiff, 4, little_endian)? as usize;
    let entry_count = read_u16(tiff, ifd0_offset, little_endian)? as usize;
    let entries_start = ifd0_offset.checked_add(2)?;

    // Cap iterations in case of malformed TIFF counts.
    let max_entries = entry_count.min(256);
    for i in 0..max_entries {
        let off = entries_start.checked_add(i.checked_mul(12)?)?;
        let tag = read_u16(tiff, off, little_endian)?;
        if tag == 0x0112 {
            let field_type = read_u16(tiff, off + 2, little_endian)?;
            let count = read_u32(tiff, off + 4, little_endian)?;
            // Standard Orientation is SHORT (type 3), count 1, inline at offset + 8.
            if field_type == 3 && count == 1 {
                let value = read_u16(tiff, off + 8, little_endian)?;
                return u8::try_from(value).ok();
            }
            return None;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_tiff_orientation(orientation: u16, little_endian: bool) -> Vec<u8> {
        let mut tiff = Vec::new();
        if little_endian {
            tiff.extend_from_slice(b"II");
            tiff.extend_from_slice(&0x002Au16.to_le_bytes());
            tiff.extend_from_slice(&8u32.to_le_bytes());
            tiff.extend_from_slice(&1u16.to_le_bytes());
            tiff.extend_from_slice(&0x0112u16.to_le_bytes());
            tiff.extend_from_slice(&3u16.to_le_bytes());
            tiff.extend_from_slice(&1u32.to_le_bytes());
            tiff.extend_from_slice(&orientation.to_le_bytes());
            tiff.extend_from_slice(&0u16.to_le_bytes());
        } else {
            tiff.extend_from_slice(b"MM");
            tiff.extend_from_slice(&0x002Au16.to_be_bytes());
            tiff.extend_from_slice(&8u32.to_be_bytes());
            tiff.extend_from_slice(&1u16.to_be_bytes());
            tiff.extend_from_slice(&0x0112u16.to_be_bytes());
            tiff.extend_from_slice(&3u16.to_be_bytes());
            tiff.extend_from_slice(&1u32.to_be_bytes());
            tiff.extend_from_slice(&orientation.to_be_bytes());
            tiff.extend_from_slice(&0u16.to_be_bytes());
        }
        tiff
    }

    #[test]
    fn parses_jpeg_exif_all_orientations_le_and_be() {
        for &le in &[true, false] {
            for orient in 1u16..=8u16 {
                let mut app1 = b"Exif\0\0".to_vec();
                app1.extend_from_slice(&build_tiff_orientation(orient, le));
                let seg_len = (app1.len() + 2) as u16;
                let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
                jpeg.extend_from_slice(&seg_len.to_be_bytes());
                jpeg.extend_from_slice(&app1);
                jpeg.extend_from_slice(&[0xFF, 0xD9]);
                assert_eq!(detect_format(&jpeg), Some(ImageFormat::Jpeg));
                assert_eq!(read_exif_orientation(&jpeg, ImageFormat::Jpeg), orient as u8);
            }
        }
    }

    #[test]
    fn parses_png_and_webp_exif_orientation() {
        let tiff = build_tiff_orientation(6, true);

        // PNG eXIf chunk
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        png.extend_from_slice(&(tiff.len() as u32).to_be_bytes());
        png.extend_from_slice(b"eXIf");
        png.extend_from_slice(&tiff);
        png.extend_from_slice(&[0, 0, 0, 0]); // dummy CRC
        assert_eq!(detect_format(&png), Some(ImageFormat::Png));
        assert_eq!(read_exif_orientation(&png, ImageFormat::Png), 6);

        // WebP EXIF chunk (odd-length padding checked implicitly with standard len)
        let mut webp = b"RIFF".to_vec();
        let body_len = 4 + 8 + tiff.len();
        webp.extend_from_slice(&(body_len as u32).to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(b"EXIF");
        webp.extend_from_slice(&(tiff.len() as u32).to_le_bytes());
        webp.extend_from_slice(&tiff);
        assert_eq!(detect_format(&webp), Some(ImageFormat::Webp));
        assert_eq!(read_exif_orientation(&webp, ImageFormat::Webp), 6);
    }

    #[test]
    fn malformed_or_out_of_range_exif_defaults_to_1() {
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&build_tiff_orientation(99, true));
        let seg_len = (app1.len() + 2) as u16;
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&seg_len.to_be_bytes());
        jpeg.extend_from_slice(&app1);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        assert_eq!(read_exif_orientation(&jpeg, ImageFormat::Jpeg), 1);
        assert_eq!(read_exif_orientation(&[0xFF, 0xD8, 0xFF, 0xE1], ImageFormat::Jpeg), 1);
    }
}
