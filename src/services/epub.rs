//! Minimal EPUB reader: container → OPF → spine.
//!
//! The spine's cumulative inflated sizes are what the reader treats as "position in book", so
//! they are what a percentage is computed from (see `Epub::calculateProgress` in the firmware).

use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};
use zip::ZipArchive;

#[derive(Debug)]
pub struct Error(String);

impl Error {
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self(error.to_string())
    }
}

impl From<zip::result::ZipError> for Error {
    fn from(error: zip::result::ZipError) -> Self {
        Self(error.to_string())
    }
}

impl From<quick_xml::events::attributes::AttrError> for Error {
    fn from(error: quick_xml::events::attributes::AttrError) -> Self {
        Self(error.to_string())
    }
}

impl From<quick_xml::Error> for Error {
    fn from(error: quick_xml::Error) -> Self {
        Self(error.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpineEntry {
    /// Zip entry name, already resolved against the OPF's directory.
    pub href: String,
    /// Inflated size in bytes.
    pub size: u64,
    /// Sum of this and every earlier spine item's size.
    pub cumulative: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub title: String,
    pub authors: String,
    pub spine: Vec<SpineEntry>,
    /// Zip path of the table of contents: the NCX or the EPUB 3 navigation document.
    pub nav: Option<String>,
}

/// One table-of-contents entry, resolved against the OPF's directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavPoint {
    pub title: String,
    /// Zip entry the entry points into.
    pub href: String,
    /// Element id inside that entry, when the TOC points at a place and not at a whole file.
    pub fragment: Option<String>,
}

impl Meta {
    pub fn book_size(&self) -> u64 {
        self.spine.last().map_or(0, |entry| entry.cumulative)
    }

    /// Fraction of the book before `spine`, matching the firmware's `calculateProgress`.
    pub fn progress_before(&self, spine: usize) -> f64 {
        let size = self.book_size();
        if size == 0 || spine == 0 {
            return 0.0;
        }
        let cumulative = self
            .spine
            .get(spine - 1)
            .map_or(0, |entry| entry.cumulative);
        cumulative as f64 / size as f64
    }

    pub fn progress_at(&self, spine: usize, intra: f64) -> f64 {
        let size = self.book_size();
        let Some(entry) = self.spine.get(spine) else {
            return if size == 0 { 0.0 } else { 1.0 };
        };
        if size == 0 {
            return 0.0;
        }
        let before = self
            .spine
            .get(spine.wrapping_sub(1))
            .map_or(0, |e| e.cumulative);
        let chapter = entry.size as f64;
        ((before as f64 + intra.clamp(0.0, 1.0) * chapter) / size as f64).clamp(0.0, 1.0)
    }

    /// The spine item a book-level percentage falls into, plus the position inside it.
    pub fn locate(&self, percentage: f64) -> (usize, f64) {
        let size = self.book_size();
        if size == 0 || self.spine.is_empty() {
            return (0, 0.0);
        }

        let target = percentage.clamp(0.0, 1.0) * size as f64;
        for (index, entry) in self.spine.iter().enumerate() {
            if target <= entry.cumulative as f64 {
                let before = index
                    .checked_sub(1)
                    .map_or(0, |previous| self.spine[previous].cumulative);
                let within = target - before as f64;
                let intra = if entry.size == 0 {
                    0.0
                } else {
                    (within / entry.size as f64).clamp(0.0, 1.0)
                };
                return (index, intra);
            }
        }

        (self.spine.len() - 1, 1.0)
    }
}

pub fn read_meta(path: &Path) -> Result<Meta, Error> {
    let mut archive = ZipArchive::new(File::open(path)?)?;

    let opf_path = read_opf_path(&mut archive)?;
    let opf = read_entry_text(&mut archive, &opf_path)?;

    parse_opf(&opf, &opf_path, &mut archive)
}

pub fn read_item(path: &Path, href: &str) -> Result<String, Error> {
    let mut archive = ZipArchive::new(File::open(path)?)?;
    read_entry_text(&mut archive, href)
}

fn read_entry_text(archive: &mut ZipArchive<File>, name: &str) -> Result<String, Error> {
    let mut entry = archive
        .by_name(name)
        .map_err(|_| Error::new(format!("EPUB is missing `{name}`")))?;
    let mut bytes = Vec::new();
    entry.read_to_end(&mut bytes)?;

    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn read_opf_path(archive: &mut ZipArchive<File>) -> Result<String, Error> {
    let container = read_entry_text(archive, "META-INF/container.xml")?;
    let mut reader = Reader::from_str(&container);

    loop {
        match reader.read_event()? {
            Event::Start(element) | Event::Empty(element) => {
                if local_name(element.name().as_ref()) != "rootfile" {
                    continue;
                }
                for attribute in element.attributes() {
                    let attribute = attribute?;
                    if local_name(attribute.key.as_ref()) == "full-path" {
                        return Ok(attribute_value(&attribute));
                    }
                }
            }
            Event::Eof => return Err(Error::new("container.xml has no rootfile")),
            _ => {}
        }
    }
}

fn parse_opf(opf: &str, opf_path: &str, archive: &mut ZipArchive<File>) -> Result<Meta, Error> {
    let base = opf_path
        .rsplit_once('/')
        .map_or("", |(directory, _)| directory);
    let mut reader = Reader::from_str(opf);

    let mut title = String::new();
    let mut authors: Vec<String> = Vec::new();
    let mut manifest: HashMap<String, String> = HashMap::new();
    let mut nav: Option<String> = None;
    let mut ids: Vec<String> = Vec::new();
    let mut current: Vec<String> = Vec::new();

    loop {
        match reader.read_event()? {
            Event::Start(element) => {
                let name = local_name(element.name().as_ref()).to_owned();
                if name == "item" {
                    let mut id = String::new();
                    let mut href = String::new();
                    let mut media_type = String::new();
                    let mut properties = String::new();
                    for attribute in element.attributes() {
                        let attribute = attribute?;
                        match local_name(attribute.key.as_ref()) {
                            "id" => id = attribute_value(&attribute),
                            "href" => href = attribute_value(&attribute),
                            "media-type" => media_type = attribute_value(&attribute),
                            "properties" => properties = attribute_value(&attribute),
                            _ => {}
                        }
                    }
                    if !id.is_empty() && !href.is_empty() {
                        let resolved = resolve_href(base, &href);
                        let is_ncx = media_type.eq_ignore_ascii_case("application/x-dtbncx+xml");
                        let is_nav_document =
                            properties.split_whitespace().any(|value| value == "nav");
                        // An NCX always wins over a navigation document: it is the older, and the
                        // one Moon+ is built against.
                        if is_ncx || (is_nav_document && nav.is_none()) {
                            nav = Some(resolved.clone());
                        }
                        manifest.insert(id, resolved);
                    }
                }
                if name == "itemref" {
                    for attribute in element.attributes() {
                        let attribute = attribute?;
                        if local_name(attribute.key.as_ref()) == "idref" {
                            ids.push(attribute_value(&attribute));
                        }
                    }
                }
                current.push(name);
            }
            Event::Empty(element) => {
                let name = local_name(element.name().as_ref()).to_owned();
                if name == "item" {
                    let mut id = String::new();
                    let mut href = String::new();
                    let mut media_type = String::new();
                    let mut properties = String::new();
                    for attribute in element.attributes() {
                        let attribute = attribute?;
                        match local_name(attribute.key.as_ref()) {
                            "id" => id = attribute_value(&attribute),
                            "href" => href = attribute_value(&attribute),
                            "media-type" => media_type = attribute_value(&attribute),
                            "properties" => properties = attribute_value(&attribute),
                            _ => {}
                        }
                    }
                    if !id.is_empty() && !href.is_empty() {
                        let resolved = resolve_href(base, &href);
                        let is_ncx = media_type.eq_ignore_ascii_case("application/x-dtbncx+xml");
                        let is_nav_document =
                            properties.split_whitespace().any(|value| value == "nav");
                        // An NCX always wins over a navigation document: it is the older, and the
                        // one Moon+ is built against.
                        if is_ncx || (is_nav_document && nav.is_none()) {
                            nav = Some(resolved.clone());
                        }
                        manifest.insert(id, resolved);
                    }
                }
                if name == "itemref" {
                    for attribute in element.attributes() {
                        let attribute = attribute?;
                        if local_name(attribute.key.as_ref()) == "idref" {
                            ids.push(attribute_value(&attribute));
                        }
                    }
                }
            }
            Event::Text(text) => {
                let in_title = current.iter().any(|name| name == "title");
                let in_creator = current.iter().any(|name| name == "creator");
                if in_title || in_creator {
                    let value = decode(&text);
                    let value = value.trim();
                    if value.is_empty() {
                        continue;
                    }
                    if in_title && title.is_empty() {
                        title = value.to_owned();
                    } else if in_creator && !authors.iter().any(|author| author == value) {
                        authors.push(value.to_owned());
                    }
                }
            }
            Event::End(_) => {
                current.pop();
            }
            Event::Eof => break,
            _ => {}
        }
    }

    let mut sizes: HashMap<String, u64> = HashMap::new();
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index)?;
        sizes.insert(entry.name()?.into_owned(), entry.size());
    }

    let mut spine = Vec::with_capacity(ids.len());
    let mut cumulative = 0;
    for id in &ids {
        let Some(href) = manifest.get(id) else {
            continue;
        };
        let size = sizes.get(href).copied().unwrap_or(0);
        cumulative += size;
        spine.push(SpineEntry {
            href: href.clone(),
            size,
            cumulative,
        });
    }

    Ok(Meta {
        title,
        authors: authors.join(", "),
        spine,
        nav,
    })
}

/// Resolve a manifest href against the OPF's directory and decode escapes.
pub fn resolve_href(base: &str, href: &str) -> String {
    let decoded = percent_encoding::percent_decode_str(href)
        .decode_utf8_lossy()
        .into_owned();
    let href = decoded.split('#').next().unwrap_or(&decoded);

    if href.starts_with('/') {
        return href.trim_start_matches('/').to_owned();
    }
    if base.is_empty() {
        return href.to_owned();
    }

    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for segment in href.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

fn attribute_value(attribute: &quick_xml::events::attributes::Attribute<'_>) -> String {
    attribute.value.to_string()
}

fn decode(text: &quick_xml::events::BytesText<'_>) -> String {
    text.xml10_content().into_owned()
}

/// The table of contents, in the order the reader's own chapter list shows it.
///
/// Moon+ numbers its chapters 1-based over exactly this list, so the order and the set of entries
/// matter more than the titles do.
pub fn read_nav(path: &Path) -> Result<Vec<NavPoint>, Error> {
    let mut archive = ZipArchive::new(File::open(path)?)?;

    let opf_path = read_opf_path(&mut archive)?;
    let opf = read_entry_text(&mut archive, &opf_path)?;
    let meta = parse_opf(&opf, &opf_path, &mut archive)?;

    let Some(nav) = meta.nav else {
        return Ok(Vec::new());
    };
    let body = read_entry_text(&mut archive, &nav)?;

    let entries = if nav.to_ascii_lowercase().ends_with(".ncx") {
        parse_ncx(&body)
    } else {
        parse_nav_document(&body)
    };

    let opf_base = opf_path
        .rsplit_once('/')
        .map_or("", |(directory, _)| directory);
    let nav_base = nav.rsplit_once('/').map_or("", |(directory, _)| directory);

    Ok(entries
        .into_iter()
        .map(|(title, source)| {
            let (href, fragment) = match source.split_once('#') {
                Some((href, fragment)) => (href, Some(percent_decode(fragment))),
                None => (source.as_str(), None),
            };

            // Hrefs are relative to the navigation document, which is not always the OPF's
            // directory; when that spelling misses the spine, the OPF's directory is tried next.
            let mut resolved = resolve_href(nav_base, href);
            if !meta.spine.iter().any(|entry| entry.href == resolved) {
                let fallback = resolve_href(opf_base, href);
                if meta.spine.iter().any(|entry| entry.href == fallback) {
                    resolved = fallback;
                }
            }

            NavPoint {
                title,
                href: resolved,
                fragment: fragment.filter(|value| !value.is_empty()),
            }
        })
        .collect())
}

/// `toc.ncx`: every `navPoint` in document order, however deeply it is nested.
fn parse_ncx(xml: &str) -> Vec<(String, String)> {
    let mut reader = Reader::from_str(xml);
    let mut entries = Vec::new();
    let mut label = String::new();
    let mut title = String::new();
    let mut in_label = 0_usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                let name = local_name(element.name().as_ref()).to_ascii_lowercase();
                match name.as_str() {
                    "navlabel" => {
                        in_label += 1;
                        label.clear();
                    }
                    "content" => {
                        if let Some(source) = attribute(&element, "src") {
                            entries.push((title.clone(), source));
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(element)) => {
                if local_name(element.name().as_ref()).eq_ignore_ascii_case("content")
                    && let Some(source) = attribute(&element, "src")
                {
                    entries.push((title.clone(), source));
                }
            }
            Ok(Event::Text(text)) => {
                if in_label > 0 {
                    label.push_str(&text.xml10_content());
                }
            }
            Ok(Event::End(element)) => {
                if local_name(element.name().as_ref()).eq_ignore_ascii_case("navlabel") {
                    in_label = in_label.saturating_sub(1);
                    title = collapse(&label);
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    entries
}

/// EPUB 3 `nav.xhtml`: the anchors of the navigation document, in document order.
fn parse_nav_document(xml: &str) -> Vec<(String, String)> {
    let mut reader = Reader::from_str(xml);
    let mut entries = Vec::new();
    let mut label = String::new();
    let mut href = String::new();
    let mut depth = 0_usize;

    loop {
        match reader.read_event() {
            Ok(Event::Start(element)) => {
                if local_name(element.name().as_ref()).eq_ignore_ascii_case("a") {
                    depth += 1;
                    label.clear();
                    href = attribute(&element, "href").unwrap_or_default();
                }
            }
            Ok(Event::Text(text)) => {
                if depth > 0 {
                    label.push_str(&text.xml10_content());
                }
            }
            Ok(Event::End(element)) => {
                if local_name(element.name().as_ref()).eq_ignore_ascii_case("a") && depth > 0 {
                    depth -= 1;
                    if depth == 0 && !href.is_empty() {
                        entries.push((collapse(&label), std::mem::take(&mut href)));
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }

    entries
}

fn attribute(element: &quick_xml::events::BytesStart<'_>, name: &str) -> Option<String> {
    for attribute in element.attributes().flatten() {
        if local_name(attribute.key.as_ref()).eq_ignore_ascii_case(name) {
            return attribute
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|value| value.into_owned());
        }
    }

    None
}

fn percent_decode(value: &str) -> String {
    percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .into_owned()
}

fn collapse(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}
