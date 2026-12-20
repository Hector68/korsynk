//! Visible-text model of a spine item and the KOReader XPath mapping.
//!
//! Ported from the firmware's `lib/KOReaderSync/ChapterXPathResolver.cpp`, which is what the
//! reader itself uses to turn a page position into an XPath. Offsets count *every* body
//! codepoint outside non-visible elements, whitespace included, because that is what the reader
//! counts. Whitespace-only runs are never used as anchors.

use std::collections::HashMap;

use quick_xml::Reader;
use quick_xml::events::Event;

/// Elements whose text the reader never shows, and never counts.
const NON_VISIBLE: [&str; 5] = ["head", "style", "script", "title", "rp"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub tag: String,
    /// 1-based index among same-named siblings.
    pub index: u32,
}

#[derive(Debug, Clone)]
pub struct Run {
    /// Element ancestry below `<body>`.
    pub path: Vec<Step>,
    /// 1-based index of this text node among its parent element's text children.
    pub text_index: u32,
    /// Codepoint offset of the run's first character in the chapter.
    pub start: u32,
    pub len: u32,
    pub whitespace_only: bool,
    /// EPUB CFI element steps of the parent, including `<html>` and `<body>` (`/2/4/2/6`).
    pub cfi_path: Vec<u32>,
}

#[derive(Debug, Default)]
pub struct Chapter {
    pub runs: Vec<Run>,
    /// Codepoints up to the end of the last non-whitespace run.
    pub total: u32,
    /// Codepoint offset of every element that carries an `id`, keyed by that id.
    ///
    /// A table of contents points at `chapter.xhtml#id`, and both the reader and Moon+ start
    /// their chapter at that element, so this is what turns a TOC entry into a position.
    pub anchors: HashMap<String, u32>,
}

#[derive(Default)]
struct Frame {
    counts: Vec<(String, u32)>,
    text_index: u32,
}

impl Frame {
    fn next_index(&mut self, tag: &str) -> u32 {
        if let Some(entry) = self.counts.iter_mut().find(|(name, _)| name == tag) {
            entry.1 += 1;
            return entry.1;
        }
        self.counts.push((tag.to_owned(), 1));
        1
    }
}

struct Parser {
    chapter: Chapter,
    path: Vec<Step>,
    frames: Vec<Frame>,
    depth: usize,
    body_depth: Option<usize>,
    non_visible: usize,
    pending_text: bool,
    visible: u32,
    pending_path: Vec<Step>,
    pending_index: u32,
    pending_start: u32,
    pending: String,
    /// Positional element counts for EPUB CFI, starting at a virtual document root.
    cfi_path: Vec<u32>,
    cfi_counts: Vec<u32>,
}

impl Parser {
    fn new() -> Self {
        Self {
            chapter: Chapter::default(),
            path: Vec::new(),
            frames: Vec::new(),
            depth: 0,
            body_depth: None,
            non_visible: 0,
            pending_text: true,
            visible: 0,
            pending_path: Vec::new(),
            pending_index: 0,
            pending_start: 0,
            pending: String::new(),
            cfi_path: Vec::new(),
            cfi_counts: vec![0],
        }
    }

    fn push_cfi_element(&mut self) {
        if let Some(count) = self.cfi_counts.last_mut() {
            *count += 1;
            self.cfi_path.push(*count * 2);
        }
        self.cfi_counts.push(0);
    }

    fn open(&mut self, tag: &str, id: Option<&str>) {
        if self.body_depth.is_none() {
            self.push_cfi_element();
            if tag == "body" {
                self.body_depth = Some(self.depth);
                self.frames.push(Frame::default());
            }
            self.depth += 1;
            return;
        }

        self.flush();
        self.push_cfi_element();
        if let Some(id) = id {
            self.chapter
                .anchors
                .entry(id.to_owned())
                .or_insert(self.visible);
        }
        self.pending_text = true;

        let index = self
            .frames
            .last_mut()
            .map_or(1, |frame| frame.next_index(tag));
        self.path.push(Step {
            tag: tag.to_owned(),
            index,
        });
        self.frames.push(Frame::default());

        if self.non_visible > 0 || NON_VISIBLE.contains(&tag) {
            self.non_visible += 1;
        }
        self.depth += 1;
    }

    fn close(&mut self, tag: &str) {
        self.depth = self.depth.saturating_sub(1);
        if let Some(body) = self.body_depth {
            if self.depth == body && tag == "body" {
                self.flush();
                self.body_depth = None;
                self.path.clear();
                self.frames.clear();
                self.non_visible = 0;
            } else {
                if self.non_visible > 0 {
                    self.non_visible -= 1;
                }
                self.flush();
                self.pending_text = true;
                self.frames.pop();
                self.path.pop();
            }
        }

        self.cfi_path.pop();
        self.cfi_counts.pop();
    }

    fn add_text(&mut self, text: &str) {
        if self.body_depth.is_none() || self.non_visible > 0 || text.is_empty() {
            return;
        }

        if self.pending_text {
            if let Some(frame) = self.frames.last_mut() {
                frame.text_index += 1;
                self.pending_index = frame.text_index;
            }
            self.pending_path = self.path.clone();
            self.pending_start = self.visible;
            self.pending_text = false;
        }

        self.pending.push_str(text);
    }

    fn boundary(&mut self) {
        if self.body_depth.is_none() || self.non_visible > 0 {
            return;
        }
        self.flush();
        self.pending_text = true;
    }

    fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }

        let text = std::mem::take(&mut self.pending);
        let len = text.chars().count() as u32;
        if len == 0 {
            self.pending_path.clear();
            return;
        }

        let whitespace_only = text
            .chars()
            .all(|character| matches!(character, ' ' | '\r' | '\n' | '\t'));

        let start = self.pending_start;
        self.chapter.runs.push(Run {
            path: std::mem::take(&mut self.pending_path),
            text_index: self.pending_index,
            start,
            len,
            whitespace_only,
            cfi_path: self.cfi_path.clone(),
        });

        self.visible += len;
        if !whitespace_only {
            let trailing = text
                .chars()
                .rev()
                .take_while(|character| matches!(character, ' ' | '\r' | '\n' | '\t'))
                .count() as u32;
            self.chapter.total = self.visible - trailing;
        }
    }
}

pub fn parse(xhtml: &str) -> Chapter {
    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().trim_text(false);
    reader.config_mut().check_end_names = false;

    let mut parser = Parser::new();

    while let Ok(event) = reader.read_event() {
        match event {
            Event::Start(element) => {
                let tag = local_name(element.name().as_ref()).to_ascii_lowercase();
                let id = element_id(&element);
                parser.open(&tag, id.as_deref());
            }
            Event::Empty(element) => {
                let tag = local_name(element.name().as_ref()).to_ascii_lowercase();
                let id = element_id(&element);
                parser.open(&tag, id.as_deref());
                parser.close(&tag);
            }
            Event::End(element) => {
                let tag = local_name(element.name().as_ref()).to_ascii_lowercase();
                parser.close(&tag);
            }
            Event::Text(text) => {
                let decoded = text.xml10_content().into_owned();
                parser.add_text(&decoded);
            }
            Event::CData(data) => {
                parser.boundary();
                let decoded = data.into_inner().into_owned();
                parser.add_text(&decoded);
            }
            Event::GeneralRef(reference) => {
                if let Some(character) = resolve_entity(&reference) {
                    let mut buffer = [0u8; 4];
                    parser.add_text(character.encode_utf8(&mut buffer));
                }
            }
            Event::Comment(_) | Event::PI(_) => parser.boundary(),
            Event::Eof => break,
            _ => {}
        }
    }

    parser.flush();
    parser.chapter
}

pub struct Locator {
    pub spine: usize,
    pub path: Vec<Step>,
    pub text_index: u32,
    pub char_offset: u32,
}

/// One end of an EPUB CFI, already resolved to a spine item and a text run path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfiLocator {
    pub spine: usize,
    /// Even CFI steps from `<html>` down to the owning element.
    pub path: Vec<u32>,
    /// 1-based text-node index inside the owning element; zero means its first text.
    pub text_index: u32,
    pub char_offset: u32,
}

/// Parses the beginning of a Yandex/EPUB CFI range.
///
/// `/6/50!` names the 25th spine item (`/6/2` is the first), and the first comma-separated
/// branch after `!` is the start of the current page. The end of a range is a page boundary,
/// not the reading position we want to hand a reader.
pub fn parse_cfi(cfi: &str) -> Option<CfiLocator> {
    let cfi = cfi.trim();
    let cfi = cfi
        .strip_prefix("epubcfi(")
        .and_then(|value| value.strip_suffix(')'))
        .unwrap_or(cfi);
    let cleaned = strip_assertions(cfi);
    let (parent, content) = cleaned.split_once('!')?;

    let spine_step = parent
        .rsplit('/')
        .find_map(|segment| segment.trim().parse::<u32>().ok())?;
    if spine_step == 0 || spine_step % 2 != 0 {
        return None;
    }
    let spine = (spine_step / 2).checked_sub(1)? as usize;

    let position = content
        .split(',')
        .map(str::trim)
        .find(|segment| !segment.is_empty())?;

    let mut path = Vec::new();
    let mut text_index = 0;
    let mut char_offset = 0;
    for segment in position.split('/') {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let (step_text, offset_text) = segment.split_once(':').unwrap_or((segment, ""));
        let step: u32 = step_text.trim().parse().ok()?;
        if step % 2 == 1 {
            text_index = step.div_ceil(2);
            char_offset = offset_text.trim().parse().unwrap_or(0);
        } else {
            path.push(step);
        }
    }

    if path.is_empty() {
        return None;
    }

    Some(CfiLocator {
        spine,
        path,
        text_index,
        char_offset,
    })
}

fn strip_assertions(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut depth = 0_usize;
    for character in value.chars() {
        match character {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => result.push(character),
            _ => {}
        }
    }
    result
}

impl Chapter {
    /// The XPath the reader would produce for a codepoint offset in this chapter.
    pub fn xpath_for(&self, spine: usize, offset: u32) -> Option<String> {
        let run = self
            .runs
            .iter()
            .find(|run| !run.whitespace_only && offset < run.start + run.len)
            .or_else(|| self.runs.iter().rev().find(|run| !run.whitespace_only))?;

        let delta = offset.saturating_sub(run.start).min(run.len);

        Some(format!(
            "/body/DocFragment[{}]/body{}/text()[{}].{}",
            spine + 1,
            path_string(&run.path),
            run.text_index,
            delta
        ))
    }

    /// The codepoint offset an XPath points at, or the chapter start when it can't be resolved.
    pub fn offset_for(&self, locator: &Locator) -> u32 {
        if let Some(run) = find_run(&self.runs, &locator.path, locator.text_index) {
            return run.start + locator.char_offset.min(run.len);
        }

        0
    }

    /// The codepoint offset an EPUB CFI points at, when this is the file the CFI was made for.
    pub fn offset_for_cfi(&self, locator: &CfiLocator) -> Option<u32> {
        let run = self.runs.iter().find(|run| {
            !run.whitespace_only
                && run.cfi_path == locator.path
                && (locator.text_index == 0 || run.text_index == locator.text_index)
        });
        if let Some(run) = run {
            return Some(run.start + locator.char_offset.min(run.len));
        }

        if locator.text_index == 0 {
            let run = self
                .runs
                .iter()
                .find(|run| !run.whitespace_only && run.cfi_path.starts_with(&locator.path))?;

            return Some(run.start);
        }

        None
    }
}

fn find_run<'a>(runs: &'a [Run], path: &[Step], text_index: u32) -> Option<&'a Run> {
    runs.iter()
        .find(|run| run.text_index == text_index && run.path == path)
        .or_else(|| {
            runs.iter()
                .find(|run| !run.whitespace_only && run.path == path)
        })
        .or_else(|| {
            runs.iter()
                .find(|run| !run.whitespace_only && ends_with(&run.path, path))
        })
}

/// A shorter XPath than the reader sent still names a real element, so accept it when it
/// names the path's tail.
fn ends_with(path: &[Step], suffix: &[Step]) -> bool {
    !suffix.is_empty() && path.len() >= suffix.len() && path[path.len() - suffix.len()..] == *suffix
}

pub fn path_string(path: &[Step]) -> String {
    let mut text = String::new();
    for step in path {
        text.push('/');
        text.push_str(&step.tag);
        text.push('[');
        text.push_str(&step.index.to_string());
        text.push(']');
    }
    text
}

/// Parse the XPath forms the reader emits: `.../body/div[1]/p[2]/text()[1].17`.
pub fn parse_xpath(xpath: &str) -> Option<Locator> {
    let marker = "/body/DocFragment[";
    let start = xpath.find(marker)?;
    let number_start = start + marker.len();
    let number_end = xpath[number_start..].find(']')? + number_start;
    let fragment: usize = xpath[number_start..number_end].parse().ok()?;
    if fragment == 0 {
        return None;
    }

    let rest = &xpath[number_end + 1..];
    let rest = rest.strip_prefix("/body").unwrap_or(rest);
    let rest = rest.strip_prefix('/').unwrap_or(rest);

    let (steps_text, terminal) = match rest.find("/text()") {
        Some(position) => (&rest[..position], Some(&rest[position..])),
        None => match rest.rfind('.') {
            Some(position) => (&rest[..position], Some(&rest[position..])),
            None => (rest, None),
        },
    };

    let mut path = Vec::new();
    for segment in steps_text.split('/').filter(|segment| !segment.is_empty()) {
        let (tag, index) = match segment.split_once('[') {
            Some((tag, index)) => (tag, index.trim_end_matches(']').parse().unwrap_or(1)),
            None => (segment, 1),
        };
        path.push(Step {
            tag: tag.to_ascii_lowercase(),
            index,
        });
    }

    let mut text_index = 1;
    let mut char_offset = 0;
    if let Some(terminal) = terminal {
        if let Some(bracket) = terminal.find("text()[") {
            let after = &terminal[bracket + 7..];
            if let Some(close) = after.find(']') {
                text_index = after[..close].parse().unwrap_or(1).max(1);
            }
        }
        if let Some(dot) = terminal.rfind('.') {
            char_offset = terminal[dot + 1..].parse().unwrap_or(0);
        }
    }

    Some(Locator {
        spine: fragment - 1,
        path,
        text_index,
        char_offset,
    })
}

fn local_name(name: &str) -> &str {
    name.rsplit_once(':').map_or(name, |(_, local)| local)
}

/// The `id` of an element, which is what a table of contents points at.
fn element_id(element: &quick_xml::events::BytesStart<'_>) -> Option<String> {
    for attribute in element.attributes().flatten() {
        if local_name(attribute.key.as_ref()) == "id" {
            let value = attribute
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()?
                .into_owned();
            if !value.is_empty() {
                return Some(value);
            }
        }
    }

    None
}

fn resolve_entity(reference: &quick_xml::events::BytesRef<'_>) -> Option<char> {
    if let Ok(Some(character)) = reference.resolve_char_ref() {
        return Some(character);
    }

    match reference.as_ref() {
        "nbsp" => Some('\u{a0}'),
        "mdash" => Some('\u{2014}'),
        "ndash" => Some('\u{2013}'),
        "hellip" => Some('\u{2026}'),
        "laquo" => Some('\u{ab}'),
        "raquo" => Some('\u{bb}'),
        "ldquo" => Some('\u{201c}'),
        "rdquo" => Some('\u{201d}'),
        "lsquo" => Some('\u{2018}'),
        "rsquo" => Some('\u{2019}'),
        "copy" => Some('\u{a9}'),
        "reg" => Some('\u{ae}'),
        "trade" => Some('\u{2122}'),
        "shy" => Some('\u{ad}'),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Chapter {
        parse(
            "<html><head><title>x</title></head><body><div>\
             <h4>21<br/>Road</h4>\
             <p>first paragraph</p>\
             <p>second paragraph</p>\
             </div></body></html>",
        )
    }

    #[test]
    fn resolves_a_cfi_page_range_by_its_start() {
        let chapter = sample();
        let locator = parse_cfi("/6/50!,/2/4/2/2/1:0,/2/4/2/6/1:7").expect("CFI should parse");

        // The first branch after `!` is the start of the page (the heading), not its end.
        assert_eq!(locator.spine, 24);
        assert_eq!(locator.path, [2, 4, 2, 2]);
        assert_eq!(locator.text_index, 1);
        assert_eq!(locator.char_offset, 0);

        let offset = chapter
            .offset_for_cfi(&locator)
            .expect("CFI should resolve");
        assert_eq!(
            chapter.xpath_for(locator.spine, offset).unwrap(),
            "/body/DocFragment[25]/body/div[1]/h4[1]/text()[1].0"
        );

        let end = parse_cfi("/6/50!,/2/4/2/6/1:7").expect("plain CFI should parse");
        let offset = chapter.offset_for_cfi(&end).expect("CFI should resolve");
        assert_eq!(
            chapter.xpath_for(end.spine, offset).unwrap(),
            "/body/DocFragment[25]/body/div[1]/p[2]/text()[1].7"
        );
    }

    #[test]
    fn resolves_the_first_cfi_heading_text() {
        let chapter = sample();
        let locator = parse_cfi("epubcfi(/6/50!,/2/4/2/2/1:0)").expect("CFI should parse");
        let offset = chapter
            .offset_for_cfi(&locator)
            .expect("CFI should resolve");

        assert_eq!(locator.spine, 24);
        assert_eq!(
            chapter.xpath_for(locator.spine, offset).unwrap(),
            "/body/DocFragment[25]/body/div[1]/h4[1]/text()[1].0"
        );
    }
}
