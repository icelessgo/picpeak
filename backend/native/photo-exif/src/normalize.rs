use napi_derive::napi;
use serde_json::{Map, Value};

pub const MAX_TEXT_LENGTH: usize = 100;

/// Strict allow-list of the 7 EXIF fields.
/// Serialized with exact snake_case names matching `photoExif.js`.
#[napi(object)]
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PhotoExif {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    #[napi(js_name = "focal_length")]
    pub focal_length: Option<f64>,
    pub aperture: Option<f64>,
    #[napi(js_name = "exposure_time")]
    pub exposure_time: Option<f64>,
    pub iso: Option<f64>,
}

/// Raw EXIF capture timestamps and timezone offsets for JS-side local-TZ
/// revival (`reviveExifDate` and `exifWallClock`).
#[napi(object)]
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CaptureMetadata {
    /// ExifIFD 0x9003
    pub date_time_original: Option<String>,
    /// ExifIFD 0x9004 (DateTimeDigitized / CreateDate)
    pub create_date: Option<String>,
    /// IFD0 0x0132
    pub modify_date: Option<String>,
    /// ExifIFD 0x9011
    pub offset_time_original: Option<String>,
    /// ExifIFD 0x9012
    pub offset_time_digitized: Option<String>,
    /// ExifIFD 0x9010
    pub offset_time: Option<String>,
}

/// Raw credit metadata extracted from EXIF IFD0 and XMP `dc:creator`.
#[napi(object)]
#[derive(Debug, Default, Clone, PartialEq)]
pub struct CreditMetadata {
    /// IFD0 0x013B (raw trimmed ASCII/UTF-8 string, max 1 KiB)
    pub artist: Option<String>,
    /// XMP dc:creator (joined by ", ", XML-unescaped, max 1 KiB)
    pub creator: Option<String>,
    /// IFD0 0x8298 (raw trimmed ASCII/UTF-8 string, max 1 KiB)
    pub copyright: Option<String>,
}

/// Combined single-open ingest metadata payload.
#[napi(object)]
#[derive(Debug, Default, Clone, PartialEq)]
pub struct IngestMetadata {
    pub exif: PhotoExif,
    pub capture: CaptureMetadata,
    pub credit: CreditMetadata,
}

/// Truncate a UTF-8 string slice to at most `max_bytes` on a character boundary.
pub fn truncate_utf8_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

impl PhotoExif {
    pub fn is_empty(&self) -> bool {
        self.make.is_none()
            && self.model.is_none()
            && self.lens.is_none()
            && self.focal_length.is_none()
            && self.aperture.is_none()
            && self.exposure_time.is_none()
            && self.iso.is_none()
    }

    /// Serialize to compact JSON matching `photoExif.js` key order and
    /// JS-style integer formatting (e.g. `50` rather than `50.0`).
    pub fn to_json_string(&self) -> String {
        let mut out = String::with_capacity(128);
        out.push('{');
        let mut first = true;

        fn push_sep(out: &mut String, first: &mut bool) {
            if !*first {
                out.push(',');
            }
            *first = false;
        }

        fn push_str_field(out: &mut String, first: &mut bool, key: &str, val: &str) {
            push_sep(out, first);
            out.push('"');
            out.push_str(key);
            out.push_str("\":");
            if let Ok(escaped) = serde_json::to_string(val) {
                out.push_str(&escaped);
            } else {
                out.push_str("\"\"");
            }
        }

        fn push_num_field(out: &mut String, first: &mut bool, key: &str, val: f64) {
            if !val.is_finite() {
                return;
            }
            push_sep(out, first);
            out.push('"');
            out.push_str(key);
            out.push_str("\":");
            if val.fract() == 0.0 && val.abs() < 1e21 {
                // Format integer-valued numbers without `.0` to match JS `JSON.stringify`.
                let s = format!("{val:.0}");
                out.push_str(&s);
            } else {
                let s = format!("{val}");
                out.push_str(&s);
            }
        }

        if let Some(ref v) = self.make {
            push_str_field(&mut out, &mut first, "make", v);
        }
        if let Some(ref v) = self.model {
            push_str_field(&mut out, &mut first, "model", v);
        }
        if let Some(ref v) = self.lens {
            push_str_field(&mut out, &mut first, "lens", v);
        }
        if let Some(v) = self.focal_length {
            push_num_field(&mut out, &mut first, "focal_length", v);
        }
        if let Some(v) = self.aperture {
            push_num_field(&mut out, &mut first, "aperture", v);
        }
        if let Some(v) = self.exposure_time {
            push_num_field(&mut out, &mut first, "exposure_time", v);
        }
        if let Some(v) = self.iso {
            push_num_field(&mut out, &mut first, "iso", v);
        }

        out.push('}');
        out
    }
}

#[inline]
fn is_js_whitespace(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

/// Normalize a raw EXIF text value matching `photoExif.js` `cleanText`:
/// - Replace control chars (`[\u0000-\u001f\u007f-\u009f]`) with space.
/// - Collapse whitespace runs to a single space and trim.
/// - Truncate to at most `MAX_TEXT_LENGTH` (100) UTF-16 code units without
///   splitting a UTF-8 scalar value, then trim again.
/// - Return `None` if empty.
pub fn clean_text(value: &str) -> Option<String> {
    let mut normalized = String::with_capacity(value.len().min(MAX_TEXT_LENGTH * 2));
    let mut pending_space = false;
    let mut utf16_len = 0usize;

    for ch in value.chars() {
        let mapped = if ch.is_control() { ' ' } else { ch };
        if is_js_whitespace(mapped) {
            if !normalized.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if utf16_len + 1 > MAX_TEXT_LENGTH {
                break;
            }
            normalized.push(' ');
            utf16_len += 1;
            pending_space = false;
        }
        let ch_utf16 = ch.len_utf16();
        if utf16_len + ch_utf16 > MAX_TEXT_LENGTH {
            break;
        }
        normalized.push(mapped);
        utf16_len += ch_utf16;
    }

    let trimmed = normalized.trim_end_matches(is_js_whitespace);
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == normalized.len() {
        Some(normalized)
    } else {
        Some(trimmed.to_owned())
    }
}

/// Normalize a numeric EXIF value matching `photoExif.js` `cleanNumber`:
/// - Must be finite, `> 0.0`, and `<= max`.
/// - Rounded to `decimals` decimal places (half away from zero to match JS
///   `Number.prototype.toFixed`).
/// - Returns `None` if rounding collapses the value to `0.0`.
pub fn clean_number(n: f64, max: f64, decimals: u32) -> Option<f64> {
    if !n.is_finite() || n <= 0.0 || n > max {
        return None;
    }
    let rounded = if decimals == 0 {
        n.round()
    } else if n.fract() == 0.0 {
        n
    } else {
        let factor = 10_f64.powi(decimals as i32);
        let scaled = n * factor;
        // Guard against losing integer precision above 2^52.
        if scaled.is_finite() && scaled < 4_503_599_627_370_496.0 {
            scaled.round() / factor
        } else {
            format!("{n:.prec$}", prec = decimals as usize)
                .parse::<f64>()
                .unwrap_or(n)
        }
    };
    if !rounded.is_finite() || rounded == 0.0 {
        None
    } else {
        Some(rounded)
    }
}

pub fn clean_focal_length(n: f64) -> Option<f64> {
    clean_number(n, 10_000.0, 1)
}

pub fn clean_aperture(n: f64) -> Option<f64> {
    clean_number(n, 1_000.0, 2)
}

pub fn clean_exposure_time(n: f64) -> Option<f64> {
    clean_number(n, 86_400.0, 12)
}

pub fn clean_iso(n: f64) -> Option<f64> {
    clean_number(n, 100_000_000.0, 0)
}

/// Nullish coalescing lookup on a JSON object (`src[primary] ?? src[fallback]`).
fn json_coalesce<'a>(map: &'a Map<String, Value>, primary: &str, fallback: &str) -> Option<&'a Value> {
    match map.get(primary) {
        Some(Value::Null) | None => map.get(fallback),
        Some(v) => Some(v),
    }
}

fn json_text(val: Option<&Value>) -> Option<String> {
    match val {
        Some(Value::String(s)) => clean_text(s),
        _ => None,
    }
}

fn json_number(val: Option<&Value>, max: f64, decimals: u32) -> Option<f64> {
    let elem = match val {
        Some(Value::Array(arr)) => arr.first(),
        other => other,
    };
    match elem {
        Some(Value::Number(num)) => num.as_f64().and_then(|n| clean_number(n, max, decimals)),
        _ => None,
    }
}

pub fn normalize_json_value(value: &Value) -> PhotoExif {
    let Some(map) = value.as_object() else {
        return PhotoExif::default();
    };
    PhotoExif {
        make: json_text(json_coalesce(map, "Make", "make")),
        model: json_text(json_coalesce(map, "Model", "model")),
        lens: json_text(json_coalesce(map, "LensModel", "lens")),
        focal_length: json_number(json_coalesce(map, "FocalLength", "focal_length"), 10_000.0, 1),
        aperture: json_number(json_coalesce(map, "FNumber", "aperture"), 1_000.0, 2),
        exposure_time: json_number(
            json_coalesce(map, "ExposureTime", "exposure_time"),
            86_400.0,
            12,
        ),
        iso: json_number(json_coalesce(map, "ISO", "iso"), 100_000_000.0, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_clean_text() {
        assert_eq!(
            clean_text("  NIKON\u{0000} CORPORATION\n").as_deref(),
            Some("NIKON CORPORATION")
        );
        assert_eq!(clean_text("\u{0007}"), None);
        assert_eq!(clean_text(&"x".repeat(300)), Some("x".repeat(100)));
        assert_eq!(clean_text("   \t\r\n  "), None);
        assert_eq!(clean_text(""), None);
    }

    #[test]
    fn test_clean_text_utf16_boundary() {
        // 99 ASCII chars + 1 emoji (2 UTF-16 code units) => keep 99 chars cleanly.
        let mut s = "a".repeat(99);
        s.push('📷');
        let cleaned = clean_text(&s);
        assert_eq!(cleaned.as_deref(), Some("a".repeat(99).as_str()));
    }

    #[test]
    fn test_clean_number_js_parity() {
        assert_eq!(clean_focal_length(35.04), Some(35.0));
        assert_eq!(clean_focal_length(0.25), Some(0.3));
        assert_eq!(clean_aperture(0.95), Some(0.95));
        assert_eq!(clean_aperture(1.005), Some(1.0));
        assert_eq!(clean_aperture(-1.0), None);
        assert_eq!(clean_exposure_time(f64::INFINITY), None);
        assert_eq!(clean_exposure_time(1e-15), None);
        assert_eq!(clean_exposure_time(1.0 / 8000.0), Some(0.000125));
        assert_eq!(clean_iso(3200.0), Some(3200.0));

        for speed in [3u32, 60, 250, 1250, 3200, 6400, 8000, 16000, 32000, 180000] {
            let stored = clean_exposure_time(1.0 / (speed as f64)).unwrap_or(0.0);
            assert!((1.0 / stored).round() as u32 == speed);
        }
    }

    #[test]
    fn test_json_serialization() {
        let exif = PhotoExif {
            make: Some("Canon".to_owned()),
            model: Some("Canon EOS R5".to_owned()),
            lens: Some("RF24-70mm F2.8 L IS USM".to_owned()),
            focal_length: Some(50.0),
            aperture: Some(2.8),
            exposure_time: Some(0.004),
            iso: Some(400.0),
        };
        assert_eq!(
            exif.to_json_string(),
            r#"{"make":"Canon","model":"Canon EOS R5","lens":"RF24-70mm F2.8 L IS USM","focal_length":50,"aperture":2.8,"exposure_time":0.004,"iso":400}"#
        );
    }
}
