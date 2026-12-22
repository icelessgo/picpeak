use std::borrow::Cow;

use crate::normalize::truncate_utf8_bytes;

pub const MAX_XMP_CREATOR_BYTES: usize = 1024;

/// Extract `dc:creator` from an XMP XML packet without external XML libraries.
///
/// Supports:
/// - `<dc:creator><rdf:Seq><rdf:li>...</rdf:li></rdf:Seq></dc:creator>`
/// - `<dc:creator><rdf:Bag><rdf:li>...</rdf:li></rdf:Bag></dc:creator>`
/// - `<dc:creator><rdf:Alt><rdf:li xml:lang="...">...</rdf:li></rdf:Alt></dc:creator>`
/// - Direct text `<dc:creator>...</dc:creator>`
/// - Attribute form `dc:creator="..."` / `dc:creator='...'`
///
/// Multiple `rdf:li` values are joined with `", "`. XML entities (`&amp;`,
/// `&lt;`, `&gt;`, `&quot;`, `&apos;`, decimal and hex numeric character refs)
/// are unescaped in a single pass. Result is capped at `MAX_XMP_CREATOR_BYTES`
/// on a UTF-8 character boundary.
pub fn extract_xmp_creator(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(raw);
    let mut pos = 0usize;
    let bytes = text.as_bytes();

    while pos < bytes.len() {
        let Some(rel_lt) = text.get(pos..)?.find('<') else {
            break;
        };
        let lt = pos + rel_lt;
        let rest = text.get(lt..)?;

        // XML comment: <!-- ... -->
        if rest.starts_with("<!--") {
            let search = lt + 4;
            let Some(rel_end) = text.get(search..).and_then(|s| s.find("-->")) else {
                break;
            };
            pos = search + rel_end + 3;
            continue;
        }

        // CDATA section: <![CDATA[ ... ]]>
        if rest.starts_with("<![CDATA[") {
            let search = lt + 9;
            let Some(rel_end) = text.get(search..).and_then(|s| s.find("]]>")) else {
                break;
            };
            pos = search + rel_end + 3;
            continue;
        }

        // Processing instruction: <? ... ?>
        if rest.starts_with("<?") {
            let search = lt + 2;
            let Some(rel_end) = text.get(search..).and_then(|s| s.find("?>")) else {
                break;
            };
            pos = search + rel_end + 2;
            continue;
        }

        // End tag or declaration: </...> or <!...>
        if rest.starts_with("</") || rest.starts_with("<!") {
            let Some(rel_gt) = rest.find('>') else {
                break;
            };
            pos = lt + rel_gt + 1;
            continue;
        }

        // Start tag: <name ...> or <name .../>
        let name_start = lt + 1;
        let Some(name_end) = scan_name_end(text.as_ref(), name_start) else {
            break;
        };
        let tag_name = text.get(name_start..name_end)?;
        if tag_name.is_empty() {
            pos = lt + 1;
            continue;
        }

        if tag_name == "dc:creator" {
            let Some((tag_end, self_closing)) = skip_tag_header(text.as_ref(), name_end) else {
                break;
            };
            pos = tag_end;
            if self_closing {
                continue;
            }
            let Some((body_end, after_close)) = find_element_end(text.as_ref(), tag_end, "dc:creator")
            else {
                break;
            };
            let body = text.get(tag_end..body_end)?;
            pos = after_close;
            if let Some(creator) = parse_creator_element_body(body) {
                return Some(creator);
            }
            continue;
        }

        // Other start tag: inspect attributes for `dc:creator="..."`.
        let Some((tag_end, attr_creator)) = scan_attributes_for_creator(text.as_ref(), name_end)
        else {
            break;
        };
        pos = tag_end;
        if let Some(creator) = attr_creator {
            return Some(creator);
        }
    }

    None
}

fn is_xml_ws_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\r' | b'\n')
}

fn scan_name_end(text: &str, start: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        let b = bytes[i];
        if is_xml_ws_byte(b) || matches!(b, b'>' | b'/' | b'=') {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && is_xml_ws_byte(bytes[i]) {
        i += 1;
    }
    i
}

/// Skip from right after a tag name to right after `>` or `/>`.
/// Returns `(index_after_gt, is_self_closing)`.
fn skip_tag_header(text: &str, start: usize) -> Option<(usize, bool)> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' => {
                let quote = bytes[i];
                i += 1;
                while i < bytes.len() && bytes[i] != quote {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                } else {
                    return None;
                }
            }
            b'/' => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                    return Some((i + 2, true));
                }
                i += 1;
            }
            b'>' => {
                return Some((i + 1, false));
            }
            _ => i += 1,
        }
    }
    None
}

/// Scan attributes of a non-`dc:creator` start tag for an attribute named
/// exactly `dc:creator`. Returns `(index_after_gt, Option<creator>)`.
fn scan_attributes_for_creator(text: &str, start: usize) -> Option<(usize, Option<String>)> {
    let bytes = text.as_bytes();
    let mut i = start;
    let mut found: Option<String> = None;

    while i < bytes.len() {
        i = skip_ws(bytes, i);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'>' {
            return Some((i + 1, found));
        }
        if bytes[i] == b'/' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'>' {
                return Some((i + 2, found));
            }
            i += 1;
            continue;
        }

        let name_start = i;
        let name_end = scan_name_end(text, name_start)?;
        let attr_name = text.get(name_start..name_end)?;
        i = skip_ws(bytes, name_end);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] != b'=' {
            if name_end == name_start {
                i += 1;
            }
            continue;
        }
        i = skip_ws(bytes, i + 1);
        if i >= bytes.len() {
            return None;
        }

        let raw_val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            let val_start = i + 1;
            let mut j = val_start;
            while j < bytes.len() && bytes[j] != quote {
                j += 1;
            }
            if j >= bytes.len() {
                return None;
            }
            i = j + 1;
            text.get(val_start..j)?
        } else {
            let val_start = i;
            while i < bytes.len() && !is_xml_ws_byte(bytes[i]) && bytes[i] != b'>' {
                i += 1;
            }
            text.get(val_start..i)?
        };

        if found.is_none() && attr_name == "dc:creator" {
            found = normalize_creator_value(&unescape_xml(raw_val));
        }
    }

    None
}

/// Find the closing tag `</tag_name>` starting at `start`, skipping comments
/// and CDATA sections. Returns `(body_end, index_after_close_tag)`.
fn find_element_end(text: &str, start: usize, tag_name: &str) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        let rel_lt = text.get(i..)?.find('<')?;
        let lt = i + rel_lt;
        let rest = text.get(lt..)?;

        if rest.starts_with("<!--") {
            let search = lt + 4;
            let rel_end = text.get(search..)?.find("-->")?;
            i = search + rel_end + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let search = lt + 9;
            let rel_end = text.get(search..)?.find("]]>")?;
            i = search + rel_end + 3;
            continue;
        }
        if let Some(after_slash) = rest.strip_prefix("</") {
            if let Some(after_name) = after_slash.strip_prefix(tag_name) {
                let trimmed = after_name.trim_start_matches(|c: char| {
                    matches!(c, ' ' | '\t' | '\r' | '\n')
                });
                if trimmed.starts_with('>') {
                    let close_gt_rel = rest.find('>')?;
                    return Some((lt, lt + close_gt_rel + 1));
                }
            }
        }
        i = lt + 1;
    }
    None
}

/// Parse the inner body of `<dc:creator>...</dc:creator>`.
fn parse_creator_element_body(body: &str) -> Option<String> {
    let mut items: Vec<String> = Vec::new();
    let mut saw_rdf_container = false;
    let mut pos = 0usize;
    let bytes = body.as_bytes();

    while pos < bytes.len() {
        let Some(rel_lt) = body.get(pos..)?.find('<') else {
            break;
        };
        let lt = pos + rel_lt;
        let rest = body.get(lt..)?;

        if rest.starts_with("<!--") {
            let search = lt + 4;
            let Some(rel_end) = body.get(search..).and_then(|s| s.find("-->")) else {
                break;
            };
            pos = search + rel_end + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let search = lt + 9;
            let Some(rel_end) = body.get(search..).and_then(|s| s.find("]]>")) else {
                break;
            };
            pos = search + rel_end + 3;
            continue;
        }
        if rest.starts_with("</") || rest.starts_with("<?") || rest.starts_with("<!") {
            let Some(rel_gt) = rest.find('>') else {
                break;
            };
            pos = lt + rel_gt + 1;
            continue;
        }

        let name_start = lt + 1;
        let Some(name_end) = scan_name_end(body, name_start) else {
            break;
        };
        let tag_name = body.get(name_start..name_end)?;
        if matches!(tag_name, "rdf:Seq" | "rdf:Bag" | "rdf:Alt") {
            saw_rdf_container = true;
            let Some((tag_end, _)) = skip_tag_header(body, name_end) else {
                break;
            };
            pos = tag_end;
            continue;
        }
        if tag_name == "rdf:li" {
            saw_rdf_container = true;
            let Some((tag_end, self_closing)) = skip_tag_header(body, name_end) else {
                break;
            };
            pos = tag_end;
            if self_closing {
                continue;
            }
            let Some((li_end, after_close)) = find_element_end(body, tag_end, "rdf:li") else {
                break;
            };
            let li_body = body.get(tag_end..li_end)?;
            pos = after_close;
            let text = extract_text_content(li_body);
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                items.push(trimmed.to_owned());
                // Avoid unbounded growth when joining with ", ".
                let total: usize = items.iter().map(|s| s.len() + 2).sum();
                if total > MAX_XMP_CREATOR_BYTES + 2 {
                    break;
                }
            }
            continue;
        }

        let Some((tag_end, _)) = skip_tag_header(body, name_end) else {
            break;
        };
        pos = tag_end;
    }

    if !items.is_empty() {
        let joined = items.join(", ");
        return normalize_creator_value(&joined);
    }

    if saw_rdf_container {
        return None;
    }

    // Fallback: direct text content inside `<dc:creator>...</dc:creator>`.
    let direct = extract_text_content(body);
    normalize_creator_value(&direct)
}

/// Extract text content from an element body: unescapes XML entities in text
/// nodes, preserves raw text in `<![CDATA[...]]>`, and skips comments and any
/// nested tags.
fn extract_text_content(body: &str) -> String {
    let mut out = String::with_capacity(body.len().min(256));
    let mut pos = 0usize;
    let bytes = body.as_bytes();

    while pos < bytes.len() && out.len() <= MAX_XMP_CREATOR_BYTES * 2 {
        let Some(rel_lt) = body.get(pos..).and_then(|s| s.find('<')) else {
            if let Some(tail) = body.get(pos..) {
                out.push_str(unescape_xml(tail).as_ref());
            }
            break;
        };
        let lt = pos + rel_lt;
        if let Some(chunk) = body.get(pos..lt) {
            if !chunk.is_empty() {
                out.push_str(unescape_xml(chunk).as_ref());
            }
        }
        let Some(rest) = body.get(lt..) else {
            break;
        };
        if rest.starts_with("<!--") {
            let search = lt + 4;
            let Some(rel_end) = body.get(search..).and_then(|s| s.find("-->")) else {
                break;
            };
            pos = search + rel_end + 3;
            continue;
        }
        if rest.starts_with("<![CDATA[") {
            let search = lt + 9;
            let Some(rel_end) = body.get(search..).and_then(|s| s.find("]]>")) else {
                break;
            };
            if let Some(cdata) = body.get(search..search + rel_end) {
                out.push_str(cdata);
            }
            pos = search + rel_end + 3;
            continue;
        }
        if rest.starts_with("<?") {
            let search = lt + 2;
            let Some(rel_end) = body.get(search..).and_then(|s| s.find("?>")) else {
                break;
            };
            pos = search + rel_end + 2;
            continue;
        }
        let Some(rel_gt) = rest.find('>') else {
            break;
        };
        pos = lt + rel_gt + 1;
    }

    out
}

fn normalize_creator_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let capped = truncate_utf8_bytes(trimmed, MAX_XMP_CREATOR_BYTES).trim_end();
    if capped.is_empty() {
        None
    } else {
        Some(capped.to_owned())
    }
}

/// Single-pass XML entity unescaping for standard named entities and numeric
/// character references (`&#DEC;` and `&#xHEX;` / `&#XHEX;`).
fn unescape_xml(input: &str) -> Cow<'_, str> {
    if !input.as_bytes().contains(&b'&') {
        return Cow::Borrowed(input);
    }

    let mut out = String::with_capacity(input.len());
    let mut pos = 0usize;

    while let Some(rel_amp) = input.get(pos..).and_then(|s| s.find('&')) {
        let amp = pos + rel_amp;
        if let Some(before) = input.get(pos..amp) {
            out.push_str(before);
        }
        let Some(after_amp) = input.get(amp + 1..) else {
            out.push('&');
            pos = input.len();
            break;
        };

        // Limit entity lookahead so a stray '&' in a large packet stays O(1).
        let search_len = after_amp.len().min(16);
        let window = after_amp.get(..search_len).unwrap_or("");
        if let Some(semi_rel) = window.find(';') {
            let entity = window.get(..semi_rel).unwrap_or("");
            if let Some(ch) = decode_xml_entity(entity) {
                out.push(ch);
                pos = amp + 1 + semi_rel + 1;
                continue;
            }
        }

        out.push('&');
        pos = amp + 1;
    }

    if let Some(tail) = input.get(pos..) {
        out.push_str(tail);
    }
    Cow::Owned(out)
}

fn decode_xml_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let num = entity.strip_prefix('#')?;
            let code = if let Some(hex) = num.strip_prefix('x').or_else(|| num.strip_prefix('X')) {
                if hex.is_empty() {
                    return None;
                }
                u32::from_str_radix(hex, 16).ok()?
            } else {
                if num.is_empty() {
                    return None;
                }
                num.parse::<u32>().ok()?
            };
            // Reject null character and invalid scalar values.
            if code == 0 {
                return None;
            }
            char::from_u32(code)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rdf_seq_single_and_multiple() {
        let single = br#"<x:xmpmeta><rdf:RDF><rdf:Description><dc:creator><rdf:Seq><rdf:li>Jane Doe</rdf:li></rdf:Seq></dc:creator></rdf:Description></rdf:RDF></x:xmpmeta>"#;
        assert_eq!(extract_xmp_creator(single).as_deref(), Some("Jane Doe"));

        let multi = br#"
          <x:xmpmeta xmlns:x="adobe:ns:meta/">
            <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
              <rdf:Description xmlns:dc="http://purl.org/dc/elements/1.1/">
                <dc:creator>
                  <rdf:Seq>
                    <rdf:li>  Alice Example  </rdf:li>
                    <rdf:li>   </rdf:li>
                    <rdf:li xml:lang="x-default">Bob Sample</rdf:li>
                  </rdf:Seq>
                </dc:creator>
              </rdf:Description>
            </rdf:RDF>
          </x:xmpmeta>"#;
        assert_eq!(
            extract_xmp_creator(multi).as_deref(),
            Some("Alice Example, Bob Sample")
        );
    }

    #[test]
    fn test_rdf_bag_and_entities() {
        let xmp = br#"<rdf:Description><dc:creator><rdf:Bag><rdf:li>Tom &amp; Jerry &lt;Studio&gt; &quot;Pro&quot; &apos;99 &#233; &#x00E9; &#X2665;</rdf:li></rdf:Bag></dc:creator></rdf:Description>"#;
        assert_eq!(
            extract_xmp_creator(xmp).as_deref(),
            Some("Tom & Jerry <Studio> \"Pro\" '99 \u{00E9} \u{00E9} \u{2665}")
        );
    }

    #[test]
    fn test_single_pass_entity_unescaping() {
        let xmp = br#"<rdf:Description dc:creator="A &amp;lt; B &amp;amp; C"/>"#;
        assert_eq!(
            extract_xmp_creator(xmp).as_deref(),
            Some("A &lt; B &amp; C")
        );
    }

    #[test]
    fn test_attribute_form_double_and_single_quotes() {
        let d = br#"<rdf:Description rdf:about="" dc:creator="M&#xFC;ller &amp; Co."/>"#;
        assert_eq!(extract_xmp_creator(d).as_deref(), Some("Müller & Co."));

        let s = br#"<rdf:Description dc:creator = 'Single Quoted' />"#;
        assert_eq!(extract_xmp_creator(s).as_deref(), Some("Single Quoted"));
    }

    #[test]
    fn test_ignores_comments_cdata_and_name_collisions() {
        let xmp = br#"
          <!-- <dc:creator><rdf:Seq><rdf:li>Commented Out</rdf:li></rdf:Seq></dc:creator> -->
          <![CDATA[ dc:creator="Inside CData" ]]>
          <rdf:Description x:note='dc:creator="In Other Attr"' dc:creatorExtra="Wrong1" mydc:creator="Wrong2">
            <dc:creatorExtra><rdf:Seq><rdf:li>Wrong3</rdf:li></rdf:Seq></dc:creatorExtra>
            <dc:creator/>
            <dc:creator><rdf:Seq/></dc:creator>
            <dc:creator><rdf:Seq><rdf:li><![CDATA[Real <Creator>]]></rdf:li></rdf:Seq></dc:creator>
          </rdf:Description>"#;
        assert_eq!(extract_xmp_creator(xmp).as_deref(), Some("Real <Creator>"));
    }

    #[test]
    fn test_empty_and_malformed() {
        assert_eq!(extract_xmp_creator(b""), None);
        assert_eq!(extract_xmp_creator(b"<dc:creator>"), None);
        assert_eq!(extract_xmp_creator(b"<dc:creator><rdf:Seq><rdf:li/>"), None);
        assert_eq!(extract_xmp_creator(b"not xml at all"), None);
        assert_eq!(extract_xmp_creator(br#"<dc:creator>   </dc:creator>"#), None);
        assert_eq!(
            extract_xmp_creator(br#"<dc:creator><rdf:Seq><rdf:li>  </rdf:li></rdf:Seq></dc:creator>"#),
            None
        );
    }

    #[test]
    fn test_truncation_respects_utf8_boundary() {
        let long_name = "é".repeat(700); // 1400 bytes, 2 bytes each
        let xml = format!("<rdf:Description dc:creator=\"{long_name}\"/>");
        let got = extract_xmp_creator(xml.as_bytes());
        assert_eq!(got.as_ref().map(|s| s.len()), Some(1024));
        assert!(got.as_ref().is_some_and(|s| s.chars().all(|c| c == 'é')));
    }

    #[test]
    fn test_unknown_entity_preserved() {
        let xml = br#"<rdf:Description dc:creator="A &unknown; B &noend"/>"#;
        assert_eq!(
            extract_xmp_creator(xml).as_deref(),
            Some("A &unknown; B &noend")
        );
    }
}
