#![deny(unsafe_code)]

#[forbid(unsafe_code)]
mod error;
#[forbid(unsafe_code)]
mod rules;
#[forbid(unsafe_code)]
mod xml;
#[forbid(unsafe_code)]
mod zip;

use std::collections::HashMap;
use std::path::Path;

use napi::bindgen_prelude::AsyncTask;
use napi::{Env, Result as NapiResult, Task};
use napi_derive::napi;

use crate::error::{active, encrypted, not_valid, too_complex, InspectErr};
use crate::rules::{
  check_sheet_formulas, check_word_fields, is_active_content_type, is_active_entry,
  is_active_relationship, is_embeddings_entry, is_external_href, is_image_ext,
  is_odf_active_element, is_odf_document_part, is_odf_embedded_media_type, is_odf_formula_attr,
  matches_active_formula_keyword, OLE_MAGIC, ZIP_MAGIC,
};
use crate::xml::{attr_of, decode_text, for_each_token, is_xml_ws, local_name, XmlToken};
use crate::zip::{is_valid_entry_name, ZipArchive};

const DEFAULT_MAX_ENTRIES: usize = 2000;
const DEFAULT_MAX_EXPANDED_BYTES: u64 = 200 * 1024 * 1024;
const DEFAULT_MAX_PART_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_MAX_WORD_PART_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Format {
  Docx,
  Xlsx,
  Odt,
  Ods,
}

impl Format {
  fn parse(extension: &str) -> Result<Self, InspectErr> {
    let ext = extension.strip_prefix('.').unwrap_or(extension);
    if ext.eq_ignore_ascii_case("docx") {
      Ok(Self::Docx)
    } else if ext.eq_ignore_ascii_case("xlsx") {
      Ok(Self::Xlsx)
    } else if ext.eq_ignore_ascii_case("odt") {
      Ok(Self::Odt)
    } else if ext.eq_ignore_ascii_case("ods") {
      Ok(Self::Ods)
    } else {
      Err(not_valid("Unsupported format"))
    }
  }

  fn ooxml_main(self) -> Option<(&'static str, &'static str)> {
    match self {
      Self::Docx => Some((
        "/word/document.xml",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml",
      )),
      Self::Xlsx => Some((
        "/xl/workbook.xml",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml",
      )),
      Self::Odt | Self::Ods => None,
    }
  }

  fn odf_mimetype(self) -> Option<&'static str> {
    match self {
      Self::Odt => Some("application/vnd.oasis.opendocument.text"),
      Self::Ods => Some("application/vnd.oasis.opendocument.spreadsheet"),
      Self::Docx | Self::Xlsx => None,
    }
  }
}

#[derive(Clone, Copy, Debug)]
struct ResolvedLimits {
  max_entries: usize,
  max_expanded_bytes: u64,
  max_part_bytes: usize,
  max_word_part_bytes: usize,
}

impl Default for ResolvedLimits {
  fn default() -> Self {
    Self {
      max_entries: DEFAULT_MAX_ENTRIES,
      max_expanded_bytes: DEFAULT_MAX_EXPANDED_BYTES,
      max_part_bytes: DEFAULT_MAX_PART_BYTES,
      max_word_part_bytes: DEFAULT_MAX_WORD_PART_BYTES,
    }
  }
}

#[napi(object)]
#[derive(Clone, Debug, Default)]
pub struct OfficeLimits {
  pub max_entries: Option<u32>,
  pub max_expanded_bytes: Option<f64>,
  pub max_part_bytes: Option<u32>,
  pub max_word_part_bytes: Option<u32>,
}

impl OfficeLimits {
  fn resolve(&self) -> ResolvedLimits {
    let max_entries = self
      .max_entries
      .map_or(DEFAULT_MAX_ENTRIES, |v| v as usize);
    let max_expanded_bytes = match self.max_expanded_bytes {
      Some(v) if v.is_finite() && v >= 0.0 => v.min(u64::MAX as f64) as u64,
      _ => DEFAULT_MAX_EXPANDED_BYTES,
    };
    let max_part_bytes = self
      .max_part_bytes
      .map_or(DEFAULT_MAX_PART_BYTES, |v| v as usize);
    let max_word_part_bytes = self
      .max_word_part_bytes
      .map_or(DEFAULT_MAX_WORD_PART_BYTES, |v| v as usize);

    ResolvedLimits {
      max_entries,
      max_expanded_bytes,
      max_part_bytes,
      max_word_part_bytes,
    }
  }
}

#[napi(object)]
#[derive(Clone, Debug)]
pub struct InspectOutcome {
  pub ok: bool,
  pub code: Option<String>,
  pub message: Option<String>,
  pub entries: Option<u32>,
  pub expanded_bytes: Option<f64>,
}

impl InspectOutcome {
  fn success(entries: usize, expanded_bytes: u64) -> Self {
    Self {
      ok: true,
      code: None,
      message: None,
      entries: Some(entries.min(u32::MAX as usize) as u32),
      expanded_bytes: Some(expanded_bytes as f64),
    }
  }

  fn failure(err: InspectErr) -> Self {
    Self {
      ok: false,
      code: Some(err.code.as_str().to_owned()),
      message: Some(err.message),
      entries: None,
      expanded_bytes: None,
    }
  }
}

fn file_ext_lower(name: &str) -> String {
  match name.rfind('.') {
    Some(idx) => name[idx + 1..].to_ascii_lowercase(),
    None => name.to_ascii_lowercase(),
  }
}

fn ends_with_ci(s: &str, suffix: &str) -> bool {
  let sb = s.as_bytes();
  let xb = suffix.as_bytes();
  sb.len() >= xb.len() && sb[sb.len() - xb.len()..].eq_ignore_ascii_case(xb)
}

fn inspect_office(
  file_path: &Path,
  extension: &str,
  limits: ResolvedLimits,
) -> Result<(usize, u64), InspectErr> {
  let format = Format::parse(extension)?;
  let mut zip = ZipArchive::open(file_path, limits.max_entries)?;

  let mut declared: u64 = 0;
  for entry in &zip.entries {
    if entry.encrypted {
      return Err(encrypted("Password-protected documents cannot be uploaded"));
    }
    if !is_valid_entry_name(&entry.name) {
      return Err(not_valid("The document contains an invalid part name"));
    }
    if is_active_entry(&entry.name) {
      return Err(active("The document contains macros or embedded code"));
    }
    if is_embeddings_entry(&entry.name) && !entry.is_directory && !is_image_ext(&entry.name) {
      return Err(active("The document contains an embedded document"));
    }
    if !entry.is_directory {
      declared = declared.saturating_add(entry.uncomp_size);
    }
    if declared > limits.max_expanded_bytes {
      return Err(too_complex(
        "The document expands to more than can be checked",
      ));
    }
  }

  let entry_count = zip.entries.len();

  if let Some((main_part, main_type)) = format.ooxml_main() {
    inspect_ooxml(&mut zip, format, main_part, main_type, limits)?;
  } else if let Some(expected_mime) = format.odf_mimetype() {
    inspect_odf(&mut zip, expected_mime, limits)?;
  }

  Ok((entry_count, declared))
}

fn inspect_ooxml(
  zip: &mut ZipArchive,
  format: Format,
  main_part: &str,
  main_type: &str,
  limits: ResolvedLimits,
) -> Result<(), InspectErr> {
  let ct_entry = zip
    .get_entry("[Content_Types].xml")
    .filter(|e| !e.is_directory)
    .cloned()
    .ok_or_else(|| not_valid("The file is not a valid document of this type"))?;

  let ct_bytes = zip.read_part_bytes(&ct_entry, limits.max_part_bytes)?;
  let ct_xml = decode_text(&ct_bytes)?;

  let mut defaults: HashMap<String, String> = HashMap::new();
  let mut overrides: HashMap<String, String> = HashMap::new();
  let mut main_override_count: usize = 0;
  let mut main_override_type = String::new();

  for_each_token(&ct_xml, |tok| {
    if let XmlToken::Open { name, attrs } = tok {
      let ln = local_name(name);
      let is_default = ln.eq_ignore_ascii_case("default");
      let is_override = ln.eq_ignore_ascii_case("override");
      if is_default || is_override {
        for (k, v) in attrs {
          if local_name(k).eq_ignore_ascii_case("contenttype")
            && is_active_content_type(v.trim_matches(is_xml_ws))
          {
            return Err(active(
              "Macro-enabled documents and embedded objects cannot be uploaded",
            ));
          }
        }
        let content_type = attr_of(attrs, "ContentType")
          .unwrap_or("")
          .trim_matches(is_xml_ws);
        if is_override {
          let part_name = attr_of(attrs, "PartName")
            .unwrap_or("")
            .trim_matches(is_xml_ws)
            .to_lowercase();
          if part_name == main_part.to_lowercase() {
            main_override_count += 1;
            main_override_type.clear();
            main_override_type.push_str(content_type);
          }
          overrides.insert(part_name, content_type.to_owned());
        } else {
          let ext = attr_of(attrs, "Extension")
            .unwrap_or("")
            .trim_matches(is_xml_ws)
            .to_lowercase();
          defaults.insert(ext, content_type.to_owned());
        }
      }
    }
    Ok(())
  })?;

  if main_override_count != 1 || main_override_type != main_type {
    return Err(not_valid("The file is not a valid document of this type"));
  }

  let entries = zip.entries.clone();

  // Check embeddings: declared type must be image/* and bytes cannot be OLE/ZIP.
  for entry in &entries {
    if !is_embeddings_entry(&entry.name) || entry.is_directory {
      continue;
    }
    let ext = file_ext_lower(&entry.name);
    let key = format!("/{}", entry.name.to_lowercase());
    let declared_type = overrides
      .get(&key)
      .or_else(|| defaults.get(&ext))
      .map(String::as_str)
      .unwrap_or("");
    let is_image_type = declared_type
      .as_bytes()
      .get(..6)
      .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"image/"));
    if !is_image_type {
      return Err(active("The document contains an embedded document"));
    }
    let head = zip.read_head(entry, 8)?;
    if head == OLE_MAGIC || (head.len() >= 4 && head[..4] == ZIP_MAGIC) {
      return Err(active("The document contains an embedded document"));
    }
  }

  // Check every *.rels part for TargetMode="External" and active relationship types.
  for entry in &entries {
    if !ends_with_ci(&entry.name, ".rels") || entry.is_directory {
      continue;
    }
    let rels_bytes = zip.read_part_bytes(entry, limits.max_part_bytes)?;
    let rels_xml = decode_text(&rels_bytes)?;
    for_each_token(&rels_xml, |tok| {
      if let XmlToken::Open { name, attrs } = tok {
        if local_name(name).eq_ignore_ascii_case("relationship") {
          for (k, v) in attrs {
            let kn = local_name(k);
            let tv = v.trim_matches(is_xml_ws);
            if kn.eq_ignore_ascii_case("targetmode") && tv.eq_ignore_ascii_case("external") {
              return Err(active(
                "The document links to external content (such as a remote template) and cannot be uploaded",
              ));
            }
            if kn.eq_ignore_ascii_case("type") && is_active_relationship(tv) {
              return Err(active("The document contains macros or embedded objects"));
            }
          }
        }
      }
      Ok(())
    })?;
  }

  // Check every XML part (declared as *xml or undeclared *.xml) except relationships.
  for entry in &entries {
    if entry.is_directory || entry.name == "[Content_Types].xml" {
      continue;
    }
    let ext = file_ext_lower(&entry.name);
    let key = format!("/{}", entry.name.to_lowercase());
    let part_type = overrides
      .get(&key)
      .or_else(|| defaults.get(&ext))
      .map(String::as_str);
    let is_xml_part = match part_type {
      None => ends_with_ci(&entry.name, ".xml"),
      Some(t) => ends_with_ci(t, "xml"),
    };
    if !is_xml_part
      || part_type.is_some_and(|t| ends_with_ci(t, "relationships+xml"))
      || ends_with_ci(&entry.name, ".rels")
    {
      continue;
    }
    let xml_bytes = zip.read_part_bytes(entry, limits.max_word_part_bytes)?;
    let xml = decode_text(&xml_bytes)?;
    match format {
      Format::Docx => check_word_fields(&xml)?,
      Format::Xlsx => check_sheet_formulas(&xml)?,
      Format::Odt | Format::Ods => {}
    }
  }

  Ok(())
}

fn inspect_odf(
  zip: &mut ZipArchive,
  expected_mime: &str,
  limits: ResolvedLimits,
) -> Result<(), InspectErr> {
  if zip.first_entry_name != "mimetype" {
    return Err(not_valid("The file is not a valid document of this type"));
  }
  let mime_entry = zip
    .get_entry("mimetype")
    .filter(|e| !e.is_directory)
    .cloned()
    .ok_or_else(|| not_valid("The file is not a valid document of this type"))?;
  let mime_bytes = zip.read_part_bytes(&mime_entry, 256)?;
  let mime = decode_text(&mime_bytes)?;
  if mime.trim_matches(is_xml_ws) != expected_mime {
    return Err(not_valid("The file is not a valid document of this type"));
  }

  for entry in &zip.entries {
    if entry.name.contains('/')
      && !entry.name.starts_with("META-INF/")
      && is_odf_document_part(&entry.name)
    {
      return Err(active("The document contains an embedded document"));
    }
  }

  for part_name in ["content.xml", "styles.xml"] {
    let Some(entry) = zip.get_entry(part_name).filter(|e| !e.is_directory).cloned() else {
      continue;
    };
    let bytes = zip.read_part_bytes(&entry, limits.max_part_bytes)?;
    let xml = decode_text(&bytes)?;
    for_each_token(&xml, |tok| {
      if let XmlToken::Open { name, attrs } = tok {
        if is_odf_active_element(local_name(name)) {
          return Err(active(
            "The document contains embedded objects, scripts or macro bindings",
          ));
        }
        for (k, v) in attrs {
          let kn = local_name(k);
          if is_odf_formula_attr(kn) && matches_active_formula_keyword(v) {
            return Err(active(
              "The document contains formulas that reach outside the file",
            ));
          }
          if kn.eq_ignore_ascii_case("href") && is_external_href(v) {
            return Err(active(
              "The document links to external content and cannot be uploaded",
            ));
          }
        }
      }
      Ok(())
    })?;
  }

  if let Some(manifest) = zip
    .get_entry("META-INF/manifest.xml")
    .filter(|e| !e.is_directory)
    .cloned()
  {
    let bytes = zip.read_part_bytes(&manifest, limits.max_part_bytes)?;
    let xml = decode_text(&bytes)?;
    for_each_token(&xml, |tok| {
      if let XmlToken::Open { name, attrs } = tok {
        let ln = local_name(name);
        if ln.eq_ignore_ascii_case("encryption-data") {
          return Err(encrypted("Password-protected documents cannot be uploaded"));
        }
        if ln.eq_ignore_ascii_case("file-entry") {
          let embedded = attrs
            .iter()
            .any(|(k, v)| local_name(k).eq_ignore_ascii_case("media-type") && is_odf_embedded_media_type(v.trim_matches(is_xml_ws)));
          if embedded
            && attrs
              .iter()
              .any(|(k, v)| local_name(k).eq_ignore_ascii_case("full-path") && v.trim_matches(is_xml_ws) != "/")
          {
            return Err(active("The document contains an embedded document"));
          }
        }
      }
      Ok(())
    })?;
  }

  Ok(())
}

pub struct InspectTask {
  file_path: String,
  extension: String,
  limits: ResolvedLimits,
}

#[napi]
impl Task for InspectTask {
  type Output = InspectOutcome;
  type JsValue = InspectOutcome;

  fn compute(&mut self) -> NapiResult<Self::Output> {
    let outcome = match inspect_office(Path::new(&self.file_path), &self.extension, self.limits) {
      Ok((entries, expanded_bytes)) => InspectOutcome::success(entries, expanded_bytes),
      Err(err) => InspectOutcome::failure(err),
    };
    Ok(outcome)
  }

  fn resolve(&mut self, _env: Env, output: Self::Output) -> NapiResult<Self::JsValue> {
    Ok(output)
  }
}

#[napi]
pub fn inspect_office_file(
  file_path: String,
  extension: String,
  limits: Option<OfficeLimits>,
) -> AsyncTask<InspectTask> {
  AsyncTask::new(InspectTask {
    file_path,
    extension,
    limits: limits.unwrap_or_default().resolve(),
  })
}

#[cfg(test)]
mod tests {
  use super::error::InspectErrorCode;
  use super::rules::*;
  use super::xml::*;
  use super::zip::is_valid_entry_name;

  #[test]
  fn path_traversal_checks() {
    assert!(is_valid_entry_name("word/document.xml"));
    assert!(is_valid_entry_name("word/sub/../document.xml"));
    assert!(is_valid_entry_name("word/"));
    assert!(!is_valid_entry_name(""));
    assert!(!is_valid_entry_name("."));
    assert!(!is_valid_entry_name("a/.."));
    assert!(!is_valid_entry_name("../evil.xml"));
    assert!(!is_valid_entry_name("word/../../evil.xml"));
    assert!(!is_valid_entry_name("/etc/passwd"));
    assert!(!is_valid_entry_name("word\0.xml"));
  }

  #[test]
  fn active_entry_and_embeddings() {
    assert!(is_active_entry("word/vbaProject.bin"));
    assert!(is_active_entry("vbaProject.bin"));
    assert!(is_active_entry("xl/vbaData.xml"));
    assert!(is_active_entry("word/activeX/activeX1.xml"));
    assert!(is_active_entry("Basic/Standard/Module1.xml"));
    assert!(is_active_entry("Scripts/python/run.py"));
    assert!(is_active_entry("Object 1/content.xml"));
    assert!(!is_active_entry("basic/readme.txt"));
    assert!(!is_active_entry("Object X/content.xml"));

    assert!(is_embeddings_entry("word/embeddings/oleObject1.bin"));
    assert!(is_embeddings_entry("XL/EMBEDDINGS/book.xlsm"));
    assert!(is_image_ext("image1.PNG"));
    assert!(is_image_ext("a.jpeg"));
    assert!(is_image_ext("b.tiff"));
    assert!(!is_image_ext("oleObject1.bin"));
    assert!(!is_image_ext("x.docm"));
    assert!(!is_image_ext("script"));
  }

  #[test]
  fn content_type_and_relationship_rules() {
    assert!(is_active_content_type(
      "application/vnd.ms-word.document.macroEnabled.main+xml"
    ));
    assert!(is_active_content_type("application/vnd.ms-office.vbaProject"));
    assert!(is_active_content_type(
      "application/vnd.openxmlformats-officedocument.oleObject"
    ));
    assert!(is_active_content_type(
      "application/vnd.openxmlformats-officedocument.package"
    ));
    assert!(!is_active_content_type(
      "application/vnd.openxmlformats-officedocument.packageX"
    ));
    assert!(is_active_relationship(
      "http://schemas.openxmlformats.org/officeDocument/2006/relationships/oleObject"
    ));
    assert!(is_active_relationship(
      "http://schemas.openxmlformats.org/officeDocument/2006/relationships/activeXControlBinary"
    ));
    assert!(is_active_relationship(
      "http://schemas.openxmlformats.org/officeDocument/2006/relationships/externalLink"
    ));
    assert!(is_active_relationship(
      "http://schemas.openxmlformats.org/officeDocument/2006/relationships/aFChunk"
    ));
    assert!(!is_active_relationship(
      "http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles"
    ));
  }

  #[test]
  fn xml_decode_and_encoding() {
    assert_eq!(decode_xml("&#69;xternal"), "External");
    assert_eq!(decode_xml("&#x45;xternal"), "External");
    assert_eq!(decode_xml("Ext&#101;rnal"), "External");
    assert_eq!(decode_xml("a&amp;b&lt;c&gt;&quot;&apos;"), "a&b<c>\"'");
    // Single-pass: must not double-decode.
    assert_eq!(decode_xml("&amp;#69;"), "&#69;");
    // Invalid numeric ref preserved verbatim.
    assert_eq!(decode_xml("&#x999999999;"), "&#x999999999;");

    // UTF-16LE BOM
    let src = "<?xml version=\"1.0\" encoding=\"UTF-16\"?><a/>";
    let mut le = vec![0xff, 0xfe];
    for u in src.encode_utf16() {
      le.extend_from_slice(&u.to_le_bytes());
    }
    assert_eq!(decode_text(&le).as_deref(), Ok(src));

    // UTF-16 without BOM -> rejected due to NUL byte
    let mut no_bom = Vec::new();
    for u in src.encode_utf16() {
      no_bom.extend_from_slice(&u.to_le_bytes());
    }
    assert_eq!(
      decode_text(&no_bom).err().map(|e| e.code),
      Some(InspectErrorCode::NotValid)
    );

    // UTF-7 declared encoding rejected
    assert_eq!(
      decode_text(b"<?xml version=\"1.0\" encoding=\"UTF-7\"?><a/>")
        .err()
        .map(|e| e.code),
      Some(InspectErrorCode::NotValid)
    );

    // UTF-32LE BOM rejected
    assert_eq!(
      decode_text(&[0xff, 0xfe, 0x00, 0x00, b'<', 0, 0, 0])
        .err()
        .map(|e| e.code),
      Some(InspectErrorCode::NotValid)
    );
  }

  #[test]
  fn xml_tokenizer_security() {
    // DTD rejected
    assert_eq!(
      for_each_token("<!DOCTYPE r [<!ENTITY e \"External\">]><r/>", |_| Ok(()))
        .err()
        .map(|e| e.code),
      Some(InspectErrorCode::NotValid)
    );
    // Malformed `<` in attr value rejected
    assert_eq!(
      for_each_token("<r a=\"<x\"/>", |_| Ok(()))
        .err()
        .map(|e| e.code),
      Some(InspectErrorCode::NotValid)
    );
    // xmlns omitted, comments skipped, CDATA raw
    let xml = "<!-- x=\" --><r xmlns:TargetMode=\"urn:b\" TargetMode=\"&#69;xternal\"><![CDATA[&amp;]]></r>";
    let mut saw_attr = false;
    let mut saw_cdata = false;
    let res = for_each_token(xml, |tok| {
      match tok {
        XmlToken::Open { attrs, .. } => {
          assert_eq!(attrs.len(), 1);
          assert_eq!(attrs[0].0, "TargetMode");
          assert_eq!(attrs[0].1.as_ref(), "External");
          saw_attr = true;
        }
        XmlToken::Text(t) => {
          assert_eq!(t.as_ref(), "&amp;");
          saw_cdata = true;
        }
        XmlToken::Close { .. } => {}
      }
      Ok(())
    });
    assert!(res.is_ok());
    assert!(saw_attr && saw_cdata);
  }

  #[test]
  fn word_fields_and_formulas() {
    let split_dde = "<w:document><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:instrText> DD</w:instrText></w:r><w:r><w:instrText>EAUTO c:\\x.exe</w:instrText></w:r><w:r><w:fldChar w:fldCharType=\"end\"/></w:r></w:document>";
    assert_eq!(
      check_word_fields(split_dde).err().map(|e| e.code),
      Some(InspectErrorCode::ActiveContent)
    );

    let nested_computed = "<w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:instrText> IF 1=1 </w:instrText></w:r><w:r><w:fldChar w:fldCharType=\"end\"/></w:r><w:r><w:fldChar w:fldCharType=\"end\"/></w:r>";
    assert_eq!(
      check_word_fields(nested_computed).err().map(|e| e.code),
      Some(InspectErrorCode::ActiveContent)
    );

    let ok_fields = "<w:fldSimple w:instr=\" DATE \\@ &quot;d.M.yyyy&quot; \"/><w:r><w:fldChar w:fldCharType=\"begin\"/></w:r><w:r><w:instrText> HYPERLINK \\l \"DDE_notes\" </w:instrText></w:r><w:r><w:fldChar w:fldCharType=\"end\"/></w:r><w:r><w:t>DDE and QUOTE 1</w:t></w:r>";
    assert!(check_word_fields(ok_fields).is_ok());

    assert!(is_active_formula("_xlfn.WEBSERVICE(\"https://e.invalid\")"));
    assert!(is_active_formula("IMAGE(\"https://e.invalid/p.png\")"));
    assert!(is_active_formula("RTD(\"prog.id\",,\"x\")"));
    assert!(is_active_formula("REGISTER.ID(\"lib\",\"fn\")"));
    assert!(is_active_formula("cmd|' /c calc'!A0"));
    assert!(is_active_formula("\" \"\" \"\"|a"));
    assert!(!is_active_formula("\"|a\"\"b"));
    assert!(!is_active_formula("SUM(B1:B9)"));
    assert!(!is_active_formula("A1&\"a|b\""));
    assert!(!is_active_formula("'x|y'!A1"));
    assert!(check_sheet_formulas("<workbook><definedNames><definedName name=\"x\">WEBSERVICE(\"https://e.invalid\")</definedName></definedNames></workbook>").is_err());
  }

  #[test]
  fn odf_href_and_elements() {
    assert!(is_external_href("https://evil.example/t.ott"));
    assert!(is_external_href("vnd.sun.star.script:Lib.Mod.run"));
    assert!(is_external_href("macro:///Standard.Module1.Main"));
    assert!(is_external_href("/etc/passwd"));
    assert!(is_external_href("C:\\Windows\\x"));
    assert!(is_external_href("Pictures/%2e%2e/%2e%2e/x"));
    assert!(is_external_href("./../secret.odt"));
    assert!(!is_external_href("Pictures/a.png"));
    assert!(!is_external_href("#bookmark"));
    assert!(is_odf_document_part("embedded/content.xml"));
    assert!(is_odf_active_element("dde-connection-decl"));
    assert!(is_odf_embedded_media_type("application/vnd.oasis.opendocument.spreadsheet"));
    assert!(!is_odf_embedded_media_type("application/vnd.sun.xml.ui.configuration"));
  }
}
