//! Strict Adobe/Resolve `.cube` 3D LUT parser matching `photoEditFilters.parseCube`.

use crate::math::{apply_lut_f64, js_round};

pub const MIN_SIZE: usize = 2;
pub const MAX_SIZE: usize = 65;
pub const MAX_CUBE_BYTES: usize = 8 * 1024 * 1024;
const NAME_MAX_UTF16: usize = 80;
const VALUE_MIN: f64 = -1.0;
const VALUE_MAX: f64 = 2.0;

#[derive(Clone, Debug)]
pub struct CubeParsed {
    pub title: Option<String>,
    pub size: usize,
    pub values: Vec<f64>,
}

/// Splits on `\r\n`, `\r`, or `\n` matching JS `text.split(/\r\n|\r|\n/)`.
fn split_js_lines(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                lines.push(&text[start..i]);
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    i += 2;
                } else {
                    i += 1;
                }
                start = i;
            }
            b'\n' => {
                lines.push(&text[start..i]);
                i += 1;
                start = i;
            }
            _ => i += 1,
        }
    }
    lines.push(&text[start..]);
    lines
}

fn strip_prefix_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    if s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Matches `/^\s*TITLE\s+"([^"]*)"/i`.
fn parse_quoted_title(line: &str) -> Option<&str> {
    let rest = line.trim_start();
    let after_kw = strip_prefix_ascii_case(rest, "TITLE")?;
    let first_ws = after_kw.chars().next()?;
    if !first_ws.is_whitespace() {
        return None;
    }
    let after_ws = after_kw.trim_start();
    let inner = after_ws.strip_prefix('"')?;
    let end = inner.find('"')?;
    Some(&inner[..end])
}

/// Matches `photoEditFilters.cleanName(raw)`: strips ASCII control chars, trims,
/// slices to at most 80 UTF-16 code units; returns `None` when empty.
pub fn clean_name(raw: Option<&str>) -> Option<String> {
    let s = raw?;
    let filtered: String = s
        .chars()
        .filter(|&c| {
            let code = c as u32;
            !(code <= 0x1f || code == 0x7f)
        })
        .collect();
    let trimmed = filtered.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut utf16_len = 0usize;
    let mut out = String::new();
    for c in trimmed.chars() {
        let n = c.len_utf16();
        if utf16_len + n > NAME_MAX_UTF16 {
            break;
        }
        out.push(c);
        utf16_len += n;
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn parse_numbers(parts: &[&str], count: usize, what: &str) -> Result<Vec<f64>, String> {
    if parts.len() != count {
        return Err(format!("{what} needs {count} numbers"));
    }
    let mut out = Vec::with_capacity(count);
    for &p in parts {
        let v = p
            .parse::<f64>()
            .map_err(|_| format!("{what} has a value that is not a number"))?;
        if !v.is_finite() {
            return Err(format!("{what} has a value that is not a number"));
        }
        out.push(v);
    }
    Ok(out)
}

/// Exact match to `photoEditFilters.resampleSize(size, min, max)`.
pub fn resample_size(size: usize, min: [f64; 3], max: [f64; 3]) -> usize {
    let on_grid = |k: usize, x: f64| -> bool {
        let scaled = x * (k - 1) as f64;
        (scaled - js_round(scaled)).abs() < 1e-9
    };
    let inside = |x: f64| -> bool { x > 0.0 && x < 1.0 };

    let mut edges = Vec::with_capacity(6);
    for &v in &min {
        if inside(v) {
            edges.push(v);
        }
    }
    for &v in &max {
        if inside(v) {
            edges.push(v);
        }
    }

    let mut knots = Vec::with_capacity(size * 3);
    let denom = (size - 1) as f64;
    for c in 0..3 {
        let range = max[c] - min[c];
        for j in 0..size {
            let knot = min[c] + (j as f64 * range) / denom;
            if inside(knot) {
                knots.push(knot);
            }
        }
    }

    let span = (max[0] - min[0])
        .min(max[1] - min[1])
        .min(max[2] - min[2]);
    let needed = (((size - 1) as f64 / span).ceil() as usize)
        .saturating_add(1)
        .max(size)
        .min(MAX_SIZE);

    for k in needed..=MAX_SIZE {
        if knots.iter().all(|&x| on_grid(k, x)) {
            return k;
        }
    }
    for k in (needed..=MAX_SIZE).rev() {
        if edges.iter().all(|&x| on_grid(k, x)) {
            return k;
        }
    }
    MAX_SIZE
}

/// Exact match to `photoEditFilters.resample(values, size, min, max)`.
pub fn resample(values: &[f64], size: usize, min: [f64; 3], max: [f64; 3]) -> (usize, Vec<f64>) {
    let n = resample_size(size, min, max);
    let mut out = vec![0.0_f64; n * n * n * 3];
    let denom = (n - 1) as f64;
    let inv_span = [max[0] - min[0], max[1] - min[1], max[2] - min[2]];

    for b in 0..n {
        let pb = (b as f64 / denom - min[2]) / inv_span[2];
        for g in 0..n {
            let pg = (g as f64 / denom - min[1]) / inv_span[1];
            for r in 0..n {
                let pr = (r as f64 / denom - min[0]) / inv_span[0];
                let mut point = [pr, pg, pb];
                apply_lut_f64(values, size, 1.0, &mut point);
                let idx = ((b * n + g) * n + r) * 3;
                out[idx] = point[0];
                out[idx + 1] = point[1];
                out[idx + 2] = point[2];
            }
        }
    }
    (n, out)
}

/// Exact match to `photoEditFilters.parseCube(text)`.
pub fn parse_cube(text: &str) -> Result<CubeParsed, String> {
    if text.trim().is_empty() {
        return Err("The .cube file is empty".to_string());
    }
    if text.len() > MAX_CUBE_BYTES {
        return Err(format!(
            "A .cube file may be at most {} MB",
            MAX_CUBE_BYTES / 1024 / 1024
        ));
    }

    let mut title: Option<String> = None;
    let mut size: Option<usize> = None;
    let mut min = [0.0_f64; 3];
    let mut max = [1.0_f64; 3];
    let mut values: Vec<f64> = Vec::new();
    let mut row_count: usize = 0;

    for (i, raw_line) in split_js_lines(text).into_iter().enumerate() {
        // Quoted TITLE is read whole before comments are stripped.
        if let Some(quoted) = parse_quoted_title(raw_line) {
            title = Some(quoted.to_string());
            continue;
        }
        let no_comment = match raw_line.find('#') {
            Some(pos) => &raw_line[..pos],
            None => raw_line,
        };
        let line = no_comment.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        let word = parts[0].to_ascii_uppercase();

        if word == "TITLE" {
            let stripped = match strip_prefix_ascii_case(line, "TITLE") {
                Some(after) => {
                    let trimmed_after = after.trim_start();
                    if trimmed_after.len() < after.len() {
                        trimmed_after
                    } else {
                        line
                    }
                }
                None => line,
            };
            let stripped = stripped.strip_prefix('"').unwrap_or(stripped).trim();
            title = if stripped.is_empty() {
                None
            } else {
                Some(stripped.to_string())
            };
        } else if word == "LUT_1D_SIZE" || word == "LUT_1D_INPUT_RANGE" {
            return Err("This is a 1D LUT; a filter needs a 3D LUT (LUT_3D_SIZE)".to_string());
        } else if word == "LUT_3D_SIZE" {
            if size.is_some() {
                return Err("LUT_3D_SIZE is given twice".to_string());
            }
            let nums = parse_numbers(&parts[1..], 1, "LUT_3D_SIZE")?;
            let n = nums[0];
            if !n.is_finite() || n.fract() != 0.0 || n < MIN_SIZE as f64 || n > MAX_SIZE as f64 {
                return Err(format!("LUT_3D_SIZE must be {MIN_SIZE} to {MAX_SIZE}"));
            }
            let s = n as usize;
            size = Some(s);
            values.reserve(s * s * s * 3);
        } else if word == "DOMAIN_MIN" {
            let nums = parse_numbers(&parts[1..], 3, "DOMAIN_MIN")?;
            min = [nums[0], nums[1], nums[2]];
        } else if word == "DOMAIN_MAX" {
            let nums = parse_numbers(&parts[1..], 3, "DOMAIN_MAX")?;
            max = [nums[0], nums[1], nums[2]];
        } else if word == "LUT_3D_INPUT_RANGE" {
            let nums = parse_numbers(&parts[1..], 2, "LUT_3D_INPUT_RANGE")?;
            min = [nums[0], nums[0], nums[0]];
            max = [nums[1], nums[1], nums[1]];
        } else if matches!(
            parts[0].as_bytes().first(),
            Some(b'-' | b'+' | b'.' | b'0'..=b'9')
        ) {
            let s = size.ok_or_else(|| "The data starts before LUT_3D_SIZE".to_string())?;
            let expected_rows = s * s * s;
            let what = format!("Line {}", i + 1);
            let nums = parse_numbers(&parts, 3, &what)?;
            if nums.iter().any(|&v| v < VALUE_MIN || v > VALUE_MAX) {
                return Err(format!("Line {} has a value out of range", i + 1));
            }
            row_count += 1;
            if row_count > expected_rows {
                return Err(format!(
                    "The file has more than {expected_rows} lines of data"
                ));
            }
            values.push(nums[0]);
            values.push(nums[1]);
            values.push(nums[2]);
        } else {
            let preview: String = parts[0].chars().take(30).collect();
            return Err(format!("Unknown keyword {preview}"));
        }
    }

    let size = size.ok_or_else(|| "The file has no LUT_3D_SIZE: it is not a 3D LUT".to_string())?;
    let expected_rows = size * size * size;
    if row_count != expected_rows {
        return Err(format!(
            "The file has {row_count} lines of data; LUT_3D_SIZE {size} needs {expected_rows}"
        ));
    }
    if (0..3).any(|c| max[c].partial_cmp(&min[c]) != Some(std::cmp::Ordering::Greater)) {
        return Err("DOMAIN_MAX must be above DOMAIN_MIN".to_string());
    }

    let clean_title = clean_name(title.as_deref());
    let plain = min.iter().all(|&v| v == 0.0) && max.iter().all(|&v| v == 1.0);
    if plain {
        Ok(CubeParsed {
            title: clean_title,
            size,
            values,
        })
    } else {
        let (out_size, out_values) = resample(&values, size, min, max);
        Ok(CubeParsed {
            title: clean_title,
            size: out_size,
            values: out_values,
        })
    }
}
