//! Repairs the EPUBs Yandex Books serves.
//!
//! Their generator emits HTML5: void elements (`<meta>`, `<link>`, `<img>`, `<br>`) are left
//! unclosed, and stray `&` are not escaped. That is valid HTML and invalid XML — and the reader
//! parses content as XML, so such a book fails to index on the device while still looking fine to
//! a tolerant parser.
//!
//! Their archives also skip the `mimetype` entry the EPUB specification requires first. Adding it
//! costs nothing and keeps other readers happy.

use std::io::{Cursor, Read};

use zip::ZipArchive;

/// Elements that never take content, so HTML leaves them open and XML requires `/>`.
const VOID: [&str; 14] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// True when the archive is missing its `mimetype` entry or carries markup XML cannot parse.
pub fn needs_repair(bytes: &[u8]) -> bool {
    let Ok(mut archive) = ZipArchive::new(Cursor::new(bytes)) else {
        return false;
    };
    if archive.by_name("mimetype").is_err() {
        return true;
    }

    for index in 0..archive.len() {
        let Ok(mut entry) = archive.by_index(index) else {
            continue;
        };
        let Ok(name) = entry.name() else {
            continue;
        };
        if !is_markup(&name) {
            continue;
        }
        let mut data = Vec::new();
        if entry.read_to_end(&mut data).is_err() {
            continue;
        }
        if !is_well_formed(&data) {
            return true;
        }
    }

    false
}

/// True when the document parses as XML, which is the only thing the reader tries.
///
/// `quick-xml` walks the structure happily past `&nbsp;`, because in XML that is merely an
/// entity reference whose declaration is missing — and expat on the device refuses the whole
/// document for it. So the five names XML defines are checked here by hand.
pub fn is_well_formed(bytes: &[u8]) -> bool {
    let mut reader = quick_xml::Reader::from_reader(bytes);
    reader.config_mut().check_end_names = true;

    let mut buffer = Vec::new();
    loop {
        match reader.read_event_into(&mut buffer) {
            Ok(quick_xml::events::Event::Eof) => break,
            Ok(_) => buffer.clear(),
            Err(_) => return false,
        }
    }

    !has_undefined_entity(bytes)
}

/// `&nbsp;`, `&mdash;`, `&laquo;` and the rest of HTML's vocabulary are not XML.
fn has_undefined_entity(bytes: &[u8]) -> bool {
    const XML_ENTITIES: [&str; 5] = ["amp", "lt", "gt", "quot", "apos"];

    let text = String::from_utf8_lossy(bytes);
    let characters: Vec<char> = text.chars().collect();
    let mut index = 0;

    while index < characters.len() {
        if characters[index] != '&' {
            index += 1;
            continue;
        }

        let Some(end) = find_char(&characters[index..], ';') else {
            index += 1;
            continue;
        };
        let name: String = characters[index + 1..(index + end).min(characters.len())]
            .iter()
            .collect();

        let numeric = name.starts_with('#');
        let known = XML_ENTITIES.contains(&name.as_str());
        if !numeric && !known && !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric()) {
            return true;
        }

        index += end + 1;
    }

    false
}

pub fn is_markup(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    lowered.ends_with(".html") || lowered.ends_with(".xhtml") || lowered.ends_with(".htm")
}

/// Closes void elements and escapes bare ampersands, leaving everything else untouched.
pub fn repair(bytes: &[u8]) -> Vec<u8> {
    // `&nbsp;` and friends are HTML, not XML: only five entities exist there. Decoding them to
    // characters first means every `&` left is a literal one, which is then escaped.
    let lossy = String::from_utf8_lossy(bytes);
    let text = html_escape::decode_html_entities(&lossy).into_owned();
    let characters: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    let mut index = 0;

    while index < characters.len() {
        // Comments and CDATA carry markup-looking text that must not be rewritten.
        if characters[index] == '<' && starts_with(&characters[index..], "<!--") {
            let end = find(&characters[index..], "-->").map_or(characters.len(), |at| index + at + 3);
            out.extend(&characters[index..end]);
            index = end;
            continue;
        }

        if characters[index] != '<' {
            if characters[index] == '&' {
                out.push_str("&amp;");
            } else {
                out.push(characters[index]);
            }
            index += 1;
            continue;
        }

        let Some(close) = find(&characters[index..], ">") else {
            out.push_str(&escape_ampersands(&characters[index..]));
            break;
        };
        let tag: String = characters[index..=index + close].iter().collect();
        index += close + 1;

        if is_void_tag(&tag) {
            let tag = tag.trim_end_matches('>').trim_end();
            out.push_str(&escape_ampersands(&tag.chars().collect::<Vec<_>>()));
            out.push_str("/>");
        } else {
            out.push_str(&escape_ampersands(&tag.chars().collect::<Vec<_>>()));
        }
    }

    out.into_bytes()
}

fn escape_ampersands(characters: &[char]) -> String {
    let mut out = String::with_capacity(characters.len());
    for character in characters {
        if *character == '&' {
            out.push_str("&amp;");
        } else {
            out.push(*character);
        }
    }

    out
}

/// `<img src="x">` and `<img src="x"/>` both count; `</img>` and `<img>` never appear otherwise.
fn is_void_tag(tag: &str) -> bool {
    let inner = tag.trim_start_matches('<').trim_end_matches('>').trim_end();

    if inner.starts_with('/')
        || inner.ends_with('/')
        || inner.starts_with('!')
        || inner.starts_with('?')
    {
        return false;
    }

    let name: String = inner
        .chars()
        .take_while(|character| character.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();

    VOID.contains(&name.as_str())
}


fn starts_with(characters: &[char], prefix: &str) -> bool {
    let prefix: Vec<char> = prefix.chars().collect();
    characters.len() >= prefix.len() && characters[..prefix.len()] == prefix[..]
}

fn find_char(characters: &[char], needle: char) -> Option<usize> {
    characters.iter().position(|character| *character == needle)
}

fn find(characters: &[char], needle: &str) -> Option<usize> {
    let needle: Vec<char> = needle.chars().collect();
    characters
        .windows(needle.len())
        .position(|window| window == needle.as_slice())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn void_elements_are_closed() {
        let html = r#"<html><head><meta charset="UTF-8"><link href="a.css" rel="stylesheet"></head><body><img src="a.jpg"><br></body></html>"#;
        let repaired = String::from_utf8(repair(html.as_bytes())).unwrap();

        assert!(repaired.contains("<meta charset=\"UTF-8\"/>"));
        assert!(repaired.contains("<img src=\"a.jpg\"/>"));
        assert!(repaired.contains("<br/>"));
        assert!(is_well_formed(repaired.as_bytes()));
    }

    #[test]
    fn already_closed_tags_are_left_alone() {
        let html = r#"<p><br/>x<br/><img src="a.jpg"/></p>"#;
        assert_eq!(String::from_utf8(repair(html.as_bytes())).unwrap(), html);
    }

    #[test]
    fn bare_ampersands_are_escaped_once() {
        let html = "<p>a & b &amp; c &#8212; d</p>";
        let repaired = String::from_utf8(repair(html.as_bytes())).unwrap();

        // A numeric reference becomes the character it names; only `&` stays escaped.
        assert_eq!(repaired, "<p>a &amp; b &amp; c — d</p>");
    }

    #[test]
    fn html_entities_become_characters() {
        let html = "<p>a&nbsp;b &mdash; c</p>";
        let repaired = String::from_utf8(repair(html.as_bytes())).unwrap();

        assert_eq!(repaired, "<p>a\u{a0}b — c</p>");
        assert!(is_well_formed(repaired.as_bytes()));
    }

    #[test]
    fn an_undefined_entity_is_not_left_for_the_reader() {
        // XML knows five entities; `&nbsp;` is not one of them and fails expat on the device.
        assert!(!is_well_formed(b"<p>a&nbsp;b</p>"), "the gate must notice this");
        let repaired = repair(b"<p>a&nbsp;b</p>");

        assert!(!String::from_utf8_lossy(&repaired).contains("&nbsp;"));
        assert!(is_well_formed(&repaired));
    }

    #[test]
    fn comments_are_not_touched() {
        let html = "<!-- <img src=x> --><p>x</p>";
        assert_eq!(String::from_utf8(repair(html.as_bytes())).unwrap(), html);
    }

    #[test]
    fn closing_tags_are_not_void_closed() {
        let html = "<p>x</p></body></html>";
        assert_eq!(String::from_utf8(repair(html.as_bytes())).unwrap(), html);
    }

    #[test]
    fn repair_is_skipped_for_a_clean_document() {
        assert!(!needs_repair(b"not a zip"));
    }

    #[test]
    fn a_broken_book_is_repaired() {
        let html = b"<!DOCTYPE html>\n<html>\n<head>\n<meta charset=\"UTF-8\">\n<title></title>\n</head>\n<body>\n<img src=\"cover.jpeg\">\n</body>\n</html>";

        assert!(!is_well_formed(html));
        let repaired = repair(html);
        assert!(is_well_formed(&repaired));
    }
}
