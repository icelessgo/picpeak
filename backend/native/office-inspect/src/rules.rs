use std::borrow::Cow;

use crate::error::{active, InspectErr};
use crate::xml::{for_each_token, is_xml_ws, local_name, XmlToken};

pub const OLE_MAGIC: [u8; 8] = [0xd0, 0xcf, 0x11, 0xe0, 0xa1, 0xb1, 0x1a, 0xe1];
pub const ZIP_MAGIC: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];

#[inline]
fn is_word_byte(b: u8) -> bool {
  b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn eq_tail_after_slash_ci(name: &str, leaf: &str) -> bool {
  let nb = name.as_bytes();
  let lb = leaf.as_bytes();
  if nb.len() < lb.len() {
    return false;
  }
  let start = nb.len() - lb.len();
  nb[start..].eq_ignore_ascii_case(lb) && (start == 0 || nb[start - 1] == b'/')
}

#[inline]
fn starts_with_office_dir_ci(name: &str, subdir: &str) -> bool {
  let nb = name.as_bytes();
  for prefix in [b"word/".as_slice(), b"xl/".as_slice(), b"ppt/".as_slice()] {
    let total = prefix.len() + subdir.len();
    if nb.len() >= total
      && nb[..prefix.len()].eq_ignore_ascii_case(prefix)
      && nb[prefix.len()..total].eq_ignore_ascii_case(subdir.as_bytes())
    {
      return true;
    }
  }
  false
}

/// Matches `ACTIVE_ENTRY` in `officeInspect.js`.
pub fn is_active_entry(name: &str) -> bool {
  if eq_tail_after_slash_ci(name, "vbaProject.bin")
    || eq_tail_after_slash_ci(name, "vbaData.xml")
    || starts_with_office_dir_ci(name, "activeX/")
    || name.starts_with("Basic/")
    || name.starts_with("Scripts/")
  {
    return true;
  }
  if let Some(rest) = name.strip_prefix("Object ") {
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 && rest.as_bytes().get(digits) == Some(&b'/') {
      return true;
    }
  }
  false
}

/// Matches `EMBEDDINGS = /^(word|xl|ppt)\/embeddings\//i`.
pub fn is_embeddings_entry(name: &str) -> bool {
  starts_with_office_dir_ci(name, "embeddings/")
}

/// Matches `IMAGE_EXT = /\.(png|jpe?g|gif|bmp|emf|wmf|tiff?|svg)$/i`.
pub fn is_image_ext(name: &str) -> bool {
  let lower_ext = match name.rfind('.') {
    Some(idx) => &name[idx + 1..],
    None => return false,
  };
  lower_ext.eq_ignore_ascii_case("png")
    || lower_ext.eq_ignore_ascii_case("jpg")
    || lower_ext.eq_ignore_ascii_case("jpeg")
    || lower_ext.eq_ignore_ascii_case("gif")
    || lower_ext.eq_ignore_ascii_case("bmp")
    || lower_ext.eq_ignore_ascii_case("emf")
    || lower_ext.eq_ignore_ascii_case("wmf")
    || lower_ext.eq_ignore_ascii_case("tif")
    || lower_ext.eq_ignore_ascii_case("tiff")
    || lower_ext.eq_ignore_ascii_case("svg")
}

/// Matches `ACTIVE_TYPE = /macroEnabled|vbaProject|vbaData|activeX|oleObject|\.package\b|macrosheet|dialogsheet/i`.
pub fn is_active_content_type(value: &str) -> bool {
  let bytes = value.as_bytes();
  let needles: [&[u8]; 7] = [
    b"macroenabled",
    b"vbaproject",
    b"vbadata",
    b"activex",
    b"oleobject",
    b"macrosheet",
    b"dialogsheet",
  ];
  for i in 0..bytes.len() {
    let rem = &bytes[i..];
    for needle in needles {
      if rem.len() >= needle.len() && rem[..needle.len()].eq_ignore_ascii_case(needle) {
        return true;
      }
    }
    if rem.len() >= 8 && rem[..8].eq_ignore_ascii_case(b".package") {
      let next_is_word = rem.get(8).is_some_and(|&b| is_word_byte(b));
      if !next_is_word {
        return true;
      }
    }
  }
  false
}

/// Matches `ACTIVE_RELATIONSHIP` in `officeInspect.js`.
pub fn is_active_relationship(value: &str) -> bool {
  let Some(slash) = value.rfind('/') else {
    return false;
  };
  let tail = &value[slash + 1..];
  if tail.eq_ignore_ascii_case("oleObject")
    || tail.eq_ignore_ascii_case("package")
    || tail.eq_ignore_ascii_case("control")
    || tail.eq_ignore_ascii_case("wordVbaData")
    || tail.eq_ignore_ascii_case("keyMapCustomizations")
    || tail.eq_ignore_ascii_case("externalLink")
    || tail.eq_ignore_ascii_case("aFChunk")
    || tail.eq_ignore_ascii_case("xlMacrosheet")
    || tail.eq_ignore_ascii_case("xlIntlMacrosheet")
    || tail.eq_ignore_ascii_case("dialogsheet")
  {
    return true;
  }
  let tb = tail.as_bytes();
  if tb.len() >= 14
    && tb[..14].eq_ignore_ascii_case(b"activeXControl")
    && tb[14..].iter().all(|&b| is_word_byte(b))
  {
    return true;
  }
  if tb.len() >= 10
    && tb[..10].eq_ignore_ascii_case(b"vbaProject")
    && tb[10..].iter().all(|&b| is_word_byte(b))
  {
    return true;
  }
  false
}

/// Matches `ACTIVE_FIELD = /^\s*(DDE|DDEAUTO|INCLUDETEXT|INCLUDEPICTURE|IMPORT|LINK)\b|^\s*QUOTE\s+\d/i`.
pub fn is_active_field(instr: &str) -> bool {
  let trimmed = instr.trim_start_matches(is_xml_ws);
  let bytes = trimmed.as_bytes();
  for kw in [
    b"ddeauto".as_slice(),
    b"includetext".as_slice(),
    b"includepicture".as_slice(),
    b"import".as_slice(),
    b"link".as_slice(),
    b"dde".as_slice(),
  ] {
    if bytes.len() >= kw.len() && bytes[..kw.len()].eq_ignore_ascii_case(kw) {
      let next_is_word = bytes.get(kw.len()).is_some_and(|&b| is_word_byte(b));
      if !next_is_word {
        return true;
      }
    }
  }
  if bytes.len() > 5 && bytes[..5].eq_ignore_ascii_case(b"quote") {
    let rest = &trimmed[5..];
    let after_ws = rest.trim_start_matches(is_xml_ws);
    if after_ws.len() < rest.len() && after_ws.as_bytes().first().is_some_and(|b| b.is_ascii_digit())
    {
      return true;
    }
  }
  false
}

/// Matches `ACTIVE_FORMULA = /\b(?:_xlfn\.|_xludf\.)?(WEBSERVICE|IMAGE|RTD|CALL|REGISTER(?:\.ID)?|EXEC|HYPERLINK|FILTERXML|DDE)\s*\(/i`.
pub fn matches_active_formula_keyword(formula: &str) -> bool {
  let bytes = formula.as_bytes();
  let keywords: [&[u8]; 10] = [
    b"webservice",
    b"image",
    b"rtd",
    b"call",
    b"register.id",
    b"register",
    b"exec",
    b"hyperlink",
    b"filterxml",
    b"dde",
  ];

  let mut i = 0usize;
  while i < bytes.len() {
    let at_word_start = (i == 0 || !is_word_byte(bytes[i - 1])) && is_word_byte(bytes[i]);
    if at_word_start {
      let mut pos = i;
      if bytes[pos..].len() >= 6 && bytes[pos..pos + 6].eq_ignore_ascii_case(b"_xlfn.") {
        pos += 6;
      } else if bytes[pos..].len() >= 7 && bytes[pos..pos + 7].eq_ignore_ascii_case(b"_xludf.") {
        pos += 7;
      }
      let rem = &bytes[pos..];
      for kw in keywords {
        if rem.len() >= kw.len() && rem[..kw.len()].eq_ignore_ascii_case(kw) {
          let after = &formula[pos + kw.len()..];
          if after.trim_start_matches(is_xml_ws).starts_with('(') {
            return true;
          }
        }
      }
    }
    i += 1;
  }
  false
}

/// Linear-time replacement matching JS `s.replace(/"(?:[^"]|"")*"/g, '')`
/// (or single-quote variant).
fn strip_doubled_quoted(s: &str, quote: char) -> String {
  let mut out = String::with_capacity(s.len());
  let q = quote as u8;
  let bytes = s.as_bytes();
  let mut i = 0usize;
  let mut copied = 0usize;

  while i < bytes.len() {
    if bytes[i] == q {
      let mut j = i + 1;
      let mut closed_at: Option<usize> = None;
      let mut last_pair_first: Option<usize> = None;

      while j < bytes.len() {
        if bytes[j] == q {
          if j + 1 < bytes.len() && bytes[j + 1] == q {
            last_pair_first = Some(j);
            j += 2;
            continue;
          }
          closed_at = Some(j);
          break;
        }
        j += 1;
      }

      if let Some(end) = closed_at.or(last_pair_first) {
        out.push_str(&s[copied..i]);
        i = end + 1;
        copied = i;
        continue;
      }
      // No other quote exists in the remainder of the string.
      break;
    }
    i += 1;
  }

  out.push_str(&s[copied..]);
  out
}

pub fn is_active_formula(formula: &str) -> bool {
  if matches_active_formula_keyword(formula) {
    return true;
  }
  if !formula.contains('|') {
    return false;
  }
  let no_double = strip_doubled_quoted(formula, '"');
  if !no_double.contains('|') {
    return false;
  }
  let no_single = strip_doubled_quoted(&no_double, '\'');
  no_single.contains('|')
}

/// Matches `ODF_DOCUMENT_PART = /(^|\/)(content|styles|meta|settings)\.xml$/i`.
pub fn is_odf_document_part(name: &str) -> bool {
  eq_tail_after_slash_ci(name, "content.xml")
    || eq_tail_after_slash_ci(name, "styles.xml")
    || eq_tail_after_slash_ci(name, "meta.xml")
    || eq_tail_after_slash_ci(name, "settings.xml")
}

/// Matches `ODF_ACTIVE_ELEMENT`.
pub fn is_odf_active_element(local: &str) -> bool {
  local.eq_ignore_ascii_case("object")
    || local.eq_ignore_ascii_case("object-ole")
    || local.eq_ignore_ascii_case("applet")
    || local.eq_ignore_ascii_case("plugin")
    || local.eq_ignore_ascii_case("script")
    || local.eq_ignore_ascii_case("event-listener")
    || local.eq_ignore_ascii_case("dde-connection-decl")
    || local.eq_ignore_ascii_case("dde-connection")
    || local.eq_ignore_ascii_case("dde-source")
    || local.eq_ignore_ascii_case("dde-link")
}

/// Matches `ODF_FORMULA_ATTR`.
pub fn is_odf_formula_attr(local: &str) -> bool {
  local.eq_ignore_ascii_case("formula")
    || local.eq_ignore_ascii_case("expression")
    || local.eq_ignore_ascii_case("condition")
    || local.eq_ignore_ascii_case("condition-source")
    || local.eq_ignore_ascii_case("base-cell-address")
}

/// Matches `EXTERNAL_HREF = /^\s*([A-Za-z][A-Za-z0-9+.-]*:|\/|\\)|(^|[/\\])\.\.([/\\]|$)/`.
fn matches_external_href(href: &str) -> bool {
  let trimmed = href.trim_start_matches(is_xml_ws);
  let tb = trimmed.as_bytes();
  if let Some(&first) = tb.first() {
    if first == b'/' || first == b'\\' {
      return true;
    }
    if first.is_ascii_alphabetic() {
      let mut i = 1usize;
      while i < tb.len() {
        let b = tb[i];
        if b == b':' {
          return true;
        }
        if !(b.is_ascii_alphanumeric() || b == b'+' || b == b'.' || b == b'-') {
          break;
        }
        i += 1;
      }
    }
  }

  // Check `(^|[/\\])\.\.([/\\]|$)`
  let bytes = href.as_bytes();
  let mut i = 0usize;
  while i + 2 <= bytes.len() {
    if bytes[i] == b'.' && bytes[i + 1] == b'.' {
      let before_ok = i == 0 || bytes[i - 1] == b'/' || bytes[i - 1] == b'\\';
      let after_ok = i + 2 == bytes.len() || bytes[i + 2] == b'/' || bytes[i + 2] == b'\\';
      if before_ok && after_ok {
        return true;
      }
    }
    i += 1;
  }
  false
}

fn decode_percent_dot_slash(href: &str) -> Cow<'_, str> {
  if !href.contains('%') {
    return Cow::Borrowed(href);
  }
  let bytes = href.as_bytes();
  let mut out = String::with_capacity(href.len());
  let mut i = 0usize;
  let mut copied = 0usize;
  while i + 3 <= bytes.len() {
    if bytes[i] == b'%' {
      let rep = if bytes[i + 1..i + 3].eq_ignore_ascii_case(b"2e") {
        Some('.')
      } else if bytes[i + 1..i + 3].eq_ignore_ascii_case(b"2f") {
        Some('/')
      } else if bytes[i + 1..i + 3].eq_ignore_ascii_case(b"5c") {
        Some('\\')
      } else {
        None
      };
      if let Some(ch) = rep {
        out.push_str(&href[copied..i]);
        out.push(ch);
        i += 3;
        copied = i;
        continue;
      }
    }
    i += 1;
  }
  if copied == 0 {
    return Cow::Borrowed(href);
  }
  out.push_str(&href[copied..]);
  Cow::Owned(out)
}

pub fn is_external_href(href: &str) -> bool {
  if matches_external_href(href) {
    return true;
  }
  let decoded = decode_percent_dot_slash(href);
  matches!(decoded, Cow::Owned(_)) && matches_external_href(&decoded)
}

/// Matches manifest embedded document media-type regex:
/// `/^application\/vnd\.(oasis\.opendocument|sun\.xml\.(writer|calc|draw|impress|math))/i`
pub fn is_odf_embedded_media_type(value: &str) -> bool {
  let b = value.as_bytes();
  for prefix in [
    b"application/vnd.oasis.opendocument".as_slice(),
    b"application/vnd.sun.xml.writer".as_slice(),
    b"application/vnd.sun.xml.calc".as_slice(),
    b"application/vnd.sun.xml.draw".as_slice(),
    b"application/vnd.sun.xml.impress".as_slice(),
    b"application/vnd.sun.xml.math".as_slice(),
  ] {
    if b.len() >= prefix.len() && b[..prefix.len()].eq_ignore_ascii_case(prefix) {
      return true;
    }
  }
  false
}

struct FieldFrame {
  instr: String,
  closed: bool,
}

/// Streaming Word field instruction validator matching `fieldInstructions(xml)`.
pub fn check_word_fields(xml: &str) -> Result<(), InspectErr> {
  let mut stack: Vec<FieldFrame> = Vec::new();
  let mut loose = String::new();
  let mut in_instr: usize = 0;

  for_each_token(xml, |tok| {
    match tok {
      XmlToken::Open { name, attrs } => {
        let ln = local_name(name);
        if ln.eq_ignore_ascii_case("fldsimple") {
          for (k, v) in attrs {
            if local_name(k).eq_ignore_ascii_case("instr") && is_active_field(v.trim()) {
              return Err(active(
                "The document contains fields that run programs or load outside content",
              ));
            }
          }
        } else if ln.eq_ignore_ascii_case("instrtext") {
          in_instr += 1;
        } else if ln.eq_ignore_ascii_case("fldchar") {
          let fld_type = attrs
            .iter()
            .find(|(k, _)| local_name(k).eq_ignore_ascii_case("fldCharType"))
            .map(|(_, v)| v.trim())
            .unwrap_or("");
          if fld_type.eq_ignore_ascii_case("begin") {
            if let Some(outer) = stack.last() {
              if !outer.closed && outer.instr.trim_matches(is_xml_ws).is_empty() {
                return Err(active("The document contains a field whose type is computed"));
              }
            }
            stack.push(FieldFrame {
              instr: String::new(),
              closed: false,
            });
          } else if fld_type.eq_ignore_ascii_case("separate") {
            if let Some(top) = stack.last_mut() {
              top.closed = true;
            }
          } else if fld_type.eq_ignore_ascii_case("end") {
            if let Some(frame) = stack.pop() {
              if is_active_field(&frame.instr) {
                return Err(active(
                  "The document contains fields that run programs or load outside content",
                ));
              }
            }
          }
        }
      }
      XmlToken::Close { name } => {
        if local_name(name).eq_ignore_ascii_case("instrtext") && in_instr > 0 {
          in_instr -= 1;
        }
      }
      XmlToken::Text(text) => {
        if in_instr > 0 {
          if let Some(top) = stack.last_mut().filter(|f| !f.closed) {
            top.instr.push_str(&text);
          } else {
            loose.push_str(&text);
          }
        }
      }
    }
    Ok(())
  })?;

  for frame in &stack {
    if is_active_field(&frame.instr) {
      return Err(active(
        "The document contains fields that run programs or load outside content",
      ));
    }
  }
  if is_active_field(&loose) {
    return Err(active(
      "The document contains fields that run programs or load outside content",
    ));
  }
  Ok(())
}

#[inline]
fn is_formula_element(local: &str) -> bool {
  local.eq_ignore_ascii_case("f")
    || local.eq_ignore_ascii_case("formula")
    || local.eq_ignore_ascii_case("formula1")
    || local.eq_ignore_ascii_case("formula2")
    || local.eq_ignore_ascii_case("definedname")
}

/// Streaming SpreadsheetML formula validator matching `formulas(xml)` + `isActiveFormula`.
pub fn check_sheet_formulas(xml: &str) -> Result<(), InspectErr> {
  let mut current: Option<String> = None;

  for_each_token(xml, |tok| {
    match tok {
      XmlToken::Open { name, .. } => {
        if is_formula_element(local_name(name)) {
          current = Some(String::new());
        }
      }
      XmlToken::Close { name } => {
        if is_formula_element(local_name(name)) {
          if let Some(buf) = current.take() {
            if is_active_formula(&buf) {
              return Err(active(
                "The workbook contains formulas that reach outside the file",
              ));
            }
          }
        }
      }
      XmlToken::Text(text) => {
        if let Some(buf) = current.as_mut() {
          buf.push_str(&text);
        }
      }
    }
    Ok(())
  })
}
