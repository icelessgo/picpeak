use std::borrow::Cow;

use crate::error::{not_valid, InspectErr};

const ERR_ENCODING: &str = "The document uses a text encoding that cannot be checked";
const ERR_MALFORMED: &str = "The document contains a part that is not well-formed XML";
const ERR_DTD: &str = "The document contains a DTD, which office documents do not use";

#[inline]
pub fn is_xml_ws(c: char) -> bool {
  c.is_whitespace() || c == '\u{feff}'
}

/// Decodes a part the same way `officeInspect.js`'s `decodeText` does:
/// UTF-16 by its BOM, UTF-8 otherwise; rejects UTF-32, odd-length UTF-16BE,
/// non-ASCII-compatible declared encodings, and any decoded NUL char.
pub fn decode_text(buf: &[u8]) -> Result<Cow<'_, str>, InspectErr> {
  let text: Cow<'_, str> = if buf.len() >= 4 {
    let le = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    let be = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if le == 0x0000_feff || be == 0x0000_feff {
      return Err(not_valid(ERR_ENCODING));
    }
    decode_utf16_or_utf8(buf)?
  } else {
    decode_utf16_or_utf8(buf)?
  };

  if text.contains('\0') {
    return Err(not_valid(ERR_ENCODING));
  }
  Ok(text)
}

fn decode_utf16_or_utf8(buf: &[u8]) -> Result<Cow<'_, str>, InspectErr> {
  if buf.len() >= 2 && buf[0] == 0xff && buf[1] == 0xfe {
    let body = &buf[2..];
    let iter = body.as_chunks::<2>().0.iter().map(|&p| u16::from_le_bytes(p));
    let mut s = String::with_capacity(body.len() / 2);
    for ch in char::decode_utf16(iter) {
      s.push(ch.unwrap_or('\u{fffd}'));
    }
    Ok(Cow::Owned(s))
  } else if buf.len() >= 2 && buf[0] == 0xfe && buf[1] == 0xff {
    let body = &buf[2..];
    if !body.len().is_multiple_of(2) {
      return Err(not_valid(ERR_ENCODING));
    }
    let iter = body.as_chunks::<2>().0.iter().map(|&p| u16::from_be_bytes(p));
    let mut s = String::with_capacity(body.len() / 2);
    for ch in char::decode_utf16(iter) {
      s.push(ch.unwrap_or('\u{fffd}'));
    }
    Ok(Cow::Owned(s))
  } else {
    let s = String::from_utf8_lossy(buf);
    if let Some(enc) = xml_declared_encoding(&s) {
      if !is_ascii_compatible_encoding(enc.trim()) {
        return Err(not_valid(ERR_ENCODING));
      }
    }
    Ok(s)
  }
}

/// Matches `/^\uFEFF?\s*<\?xml[^>]*?\bencoding\s*=\s*["']([^"']*)["']/`
fn xml_declared_encoding(text: &str) -> Option<&str> {
  let s = text.strip_prefix('\u{feff}').unwrap_or(text);
  let s = s.trim_start_matches(is_xml_ws);
  let rest = s.strip_prefix("<?xml")?;
  let end = rest.find('>')?;
  let decl = &rest[..end];
  let bytes = decl.as_bytes();
  let needle = b"encoding";
  let mut i = 0usize;
  while i + needle.len() <= bytes.len() {
    if bytes[i..].starts_with(needle) {
      let before_ok = i == 0 || !is_word_byte(bytes[i - 1]);
      if before_ok {
        let mut after = &decl[i + needle.len()..];
        after = after.trim_start_matches(is_xml_ws);
        if let Some(after_eq) = after.strip_prefix('=') {
          let after_eq = after_eq.trim_start_matches(is_xml_ws);
          if let Some(val_start) = after_eq
            .strip_prefix('"')
            .or_else(|| after_eq.strip_prefix('\''))
          {
            let val_end = val_start.find(['"', '\''])?;
            return Some(&val_start[..val_end]);
          }
        }
      }
    }
    i += 1;
  }
  None
}

#[inline]
fn is_word_byte(b: u8) -> bool {
  b.is_ascii_alphanumeric() || b == b'_'
}

/// Matches `/^(utf-?8|us-ascii|ascii|iso-8859-\d+|latin-?1|windows-125\d)$/i`
fn is_ascii_compatible_encoding(enc: &str) -> bool {
  if enc.eq_ignore_ascii_case("utf8")
    || enc.eq_ignore_ascii_case("utf-8")
    || enc.eq_ignore_ascii_case("us-ascii")
    || enc.eq_ignore_ascii_case("ascii")
    || enc.eq_ignore_ascii_case("latin1")
    || enc.eq_ignore_ascii_case("latin-1")
  {
    return true;
  }
  let b = enc.as_bytes();
  if b.len() > 9 && b[..9].eq_ignore_ascii_case(b"iso-8859-") {
    return b[9..].iter().all(|c| c.is_ascii_digit());
  }
  if b.len() == 12 && b[..11].eq_ignore_ascii_case(b"windows-125") {
    return b[11].is_ascii_digit();
  }
  false
}

/// Single-pass XML entity decoder matching `officeInspect.js`'s `decodeXml`.
pub fn decode_xml(value: &str) -> Cow<'_, str> {
  if !value.contains('&') {
    return Cow::Borrowed(value);
  }
  let mut out = String::with_capacity(value.len());
  let bytes = value.as_bytes();
  let mut i = 0usize;
  let mut last_copied = 0usize;

  while i < bytes.len() {
    if bytes[i] == b'&' {
      if let Some((consumed, replacement)) = decode_entity(&value[i..]) {
        out.push_str(&value[last_copied..i]);
        match replacement {
          EntityReplacement::Char(c) => out.push(c),
          EntityReplacement::Verbatim => out.push_str(&value[i..i + consumed]),
        }
        i += consumed;
        last_copied = i;
        continue;
      }
    }
    i += 1;
  }

  if last_copied == 0 {
    return Cow::Borrowed(value);
  }
  out.push_str(&value[last_copied..]);
  Cow::Owned(out)
}

enum EntityReplacement {
  Char(char),
  Verbatim,
}

fn decode_entity(s: &str) -> Option<(usize, EntityReplacement)> {
  let rest = s.strip_prefix('&')?;
  let semi = rest.find(';')?;
  let body = &rest[..semi];
  let total = 1 + semi + 1;

  if let Some(num) = body.strip_prefix('#') {
    if num.len() >= 2 && (num.starts_with('x') || num.starts_with('X')) {
      let hex = &num[1..];
      if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        let ch = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32);
        return Some((
          total,
          ch.map_or(EntityReplacement::Verbatim, EntityReplacement::Char),
        ));
      }
    } else if !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit()) {
      let ch = num.parse::<u32>().ok().and_then(char::from_u32);
      return Some((
        total,
        ch.map_or(EntityReplacement::Verbatim, EntityReplacement::Char),
      ));
    }
    return None;
  }

  if body.eq_ignore_ascii_case("amp") {
    Some((total, EntityReplacement::Char('&')))
  } else if body.eq_ignore_ascii_case("lt") {
    Some((total, EntityReplacement::Char('<')))
  } else if body.eq_ignore_ascii_case("gt") {
    Some((total, EntityReplacement::Char('>')))
  } else if body.eq_ignore_ascii_case("quot") {
    Some((total, EntityReplacement::Char('"')))
  } else if body.eq_ignore_ascii_case("apos") {
    Some((total, EntityReplacement::Char('\'')))
  } else {
    None
  }
}

pub enum XmlToken<'a, 'b> {
  Open {
    name: &'a str,
    attrs: &'b [(&'a str, Cow<'a, str>)],
  },
  Close {
    name: &'a str,
  },
  Text(Cow<'a, str>),
}

/// Exact local name semantics of `officeInspect.js`: substring after the first `:`.
#[inline]
pub fn local_name(name: &str) -> &str {
  match name.find(':') {
    Some(idx) => &name[idx + 1..],
    None => name,
  }
}

/// Exact unprefixed attribute lookup (for positive checks).
pub fn attr_of<'a>(attrs: &'a [(&str, Cow<'_, str>)], exact_name: &str) -> Option<&'a str> {
  attrs
    .iter()
    .find(|(k, _)| *k == exact_name)
    .map(|(_, v)| v.as_ref())
}

/// Streaming XML tokenizer matching `officeInspect.js`'s `xmlTokens` generator:
/// - comments and processing instructions skipped whole
/// - CDATA emitted as raw text (not entity-decoded)
/// - DTD (`<!...` other than comment/CDATA) refused
/// - malformed syntax refused
/// - `xmlns` and `xmlns:*` declarations omitted from `attrs`
/// - self-closing tags emit `Open` followed by `Close`
pub fn for_each_token<'a, F>(xml: &'a str, mut on_token: F) -> Result<(), InspectErr>
where
  F: FnMut(XmlToken<'a, '_>) -> Result<(), InspectErr>,
{
  let mut i = 0usize;
  let mut attrs: Vec<(&'a str, Cow<'a, str>)> = Vec::with_capacity(8);

  loop {
    let lt_rel = xml[i..].find('<');
    match lt_rel {
      None => {
        if i < xml.len() {
          on_token(XmlToken::Text(decode_xml(&xml[i..])))?;
        }
        return Ok(());
      }
      Some(rel) => {
        let lt = i + rel;
        if lt > i {
          on_token(XmlToken::Text(decode_xml(&xml[i..lt])))?;
        }
        let rest = &xml[lt..];

        if let Some(after_open) = rest.strip_prefix("<!--") {
          let end = after_open.find("-->").ok_or_else(|| not_valid(ERR_MALFORMED))?;
          i = lt + 4 + end + 3;
          continue;
        }
        if let Some(after_open) = rest.strip_prefix("<![CDATA[") {
          let end = after_open.find("]]>").ok_or_else(|| not_valid(ERR_MALFORMED))?;
          on_token(XmlToken::Text(Cow::Borrowed(&after_open[..end])))?;
          i = lt + 9 + end + 3;
          continue;
        }
        if let Some(after_open) = rest.strip_prefix("<?") {
          let end = after_open.find("?>").ok_or_else(|| not_valid(ERR_MALFORMED))?;
          i = lt + 2 + end + 2;
          continue;
        }
        let after_lt = &rest[1..];
        if after_lt.starts_with('!') {
          return Err(not_valid(ERR_DTD));
        }
        if let Some(after_slash) = after_lt.strip_prefix('/') {
          let end = after_slash.find('>').ok_or_else(|| not_valid(ERR_MALFORMED))?;
          let close_name = after_slash[..end].trim_matches(is_xml_ws);
          on_token(XmlToken::Close { name: close_name })?;
          i = lt + 2 + end + 1;
          continue;
        }

        // Start tag name: 1+ chars not ws, '/', '>'
        let name_end = after_lt
          .find(|c: char| is_xml_ws(c) || c == '/' || c == '>')
          .unwrap_or(after_lt.len());
        if name_end == 0 {
          return Err(not_valid(ERR_MALFORMED));
        }
        let elem_name = &after_lt[..name_end];
        let mut j = lt + 1 + name_end;
        attrs.clear();
        let self_closing;

        loop {
          let rem = xml[j..].trim_start_matches(is_xml_ws);
          j = xml.len() - rem.len();

          if rem.starts_with('>') {
            self_closing = false;
            j += 1;
            break;
          }
          if rem.starts_with("/>") {
            self_closing = true;
            j += 2;
            break;
          }

          let attr_name_end = rem
            .find(|c: char| is_xml_ws(c) || c == '=' || c == '/' || c == '>')
            .ok_or_else(|| not_valid(ERR_MALFORMED))?;
          if attr_name_end == 0 {
            return Err(not_valid(ERR_MALFORMED));
          }
          let attr_name = &rem[..attr_name_end];
          let after_name = rem[attr_name_end..].trim_start_matches(is_xml_ws);
          let after_eq = after_name
            .strip_prefix('=')
            .ok_or_else(|| not_valid(ERR_MALFORMED))?
            .trim_start_matches(is_xml_ws);

          let (quote, val_start) = if let Some(v) = after_eq.strip_prefix('"') {
            ('"', v)
          } else if let Some(v) = after_eq.strip_prefix('\'') {
            ('\'', v)
          } else {
            return Err(not_valid(ERR_MALFORMED));
          };

          let val_end = val_start.find(quote).ok_or_else(|| not_valid(ERR_MALFORMED))?;
          let raw_val = &val_start[..val_end];
          if raw_val.contains('<') {
            return Err(not_valid(ERR_MALFORMED));
          }

          let consumed_after_val = xml.len() - (val_start.len() - val_end - 1);
          j = consumed_after_val;

          if attr_name == "xmlns" || attr_name.starts_with("xmlns:") {
            continue;
          }
          attrs.push((attr_name, decode_xml(raw_val)));
        }

        on_token(XmlToken::Open {
          name: elem_name,
          attrs: &attrs,
        })?;
        if self_closing {
          on_token(XmlToken::Close { name: elem_name })?;
        }
        i = j;
      }
    }
  }
}
