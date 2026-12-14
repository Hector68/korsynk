//! OPDS 1.2 feeds for the mirrored Yandex Books library.
//!
//! The CrossPoint reader browses a catalog as a navigation feed that links to acquisition feeds,
//! and takes the download from a link with `rel="http://opds-spec.org/acquisition"`. Everything is
//! generated from the Yandex catalog on demand, so the catalog never drifts from the library.

pub const NAVIGATION: &str = "application/atom+xml;profile=opds-catalog;kind=navigation";
pub const ACQUISITION: &str = "application/atom+xml;profile=opds-catalog;kind=acquisition";

/// One book in an acquisition feed.
pub struct Entry {
    pub id: String,
    pub title: String,
    pub authors: String,
    pub updated: String,
    pub language: String,
    pub summary: String,
    pub cover: Option<String>,
    pub thumbnail: Option<String>,
    /// A downloadable file, or the way into a serial's chapter list. Exactly one is set.
    pub acquisition: Option<String>,
    pub subsection: Option<String>,
}

/// One row of a navigation feed.
pub struct NavEntry {
    pub title: String,
    pub href: String,
    pub summary: String,
}

pub fn navigation_feed(
    self_url: &str,
    start_url: &str,
    title: &str,
    updated: &str,
    entries: &[NavEntry],
) -> String {
    let mut xml = String::with_capacity(512 + entries.len() * 320);

    header(&mut xml, self_url, title, updated, self_url, NAVIGATION);
    link(&mut xml, 1, "start", start_url, NAVIGATION);

    for entry in entries {
        xml.push_str("  <entry>\n");
        element(&mut xml, 2, "updated", updated);
        element(&mut xml, 2, "id", &entry.href);
        element(&mut xml, 2, "title", &entry.title);
        content(&mut xml, 2, &entry.summary);
        link(&mut xml, 2, "subsection", &entry.href, ACQUISITION);
        xml.push_str("  </entry>\n");
    }

    xml.push_str("</feed>\n");
    xml
}

pub fn acquisition_feed(
    self_url: &str,
    start_url: &str,
    title: &str,
    updated: &str,
    next_url: Option<&str>,
    entries: &[Entry],
) -> String {
    let mut xml = String::with_capacity(1024 + entries.len() * 720);

    header(&mut xml, self_url, title, updated, self_url, ACQUISITION);
    link(&mut xml, 1, "start", start_url, NAVIGATION);

    if let Some(next) = next_url {
        link(&mut xml, 1, "next", next, ACQUISITION);
    }

    for entry in entries {
        xml.push_str("  <entry>\n");
        element(&mut xml, 2, "updated", &entry.updated);
        element(&mut xml, 2, "id", &entry.id);
        element(&mut xml, 2, "title", &entry.title);
        xml.push_str("    <author><name>");
        xml.push_str(&escape(&entry.authors));
        xml.push_str("</name></author>\n");
        element(&mut xml, 2, "dc:language", &entry.language);

        if !entry.summary.is_empty() {
            content(&mut xml, 2, &entry.summary);
        }

        if let Some(acquisition) = entry.acquisition.as_deref() {
            link(
                &mut xml,
                2,
                "http://opds-spec.org/acquisition",
                acquisition,
                "application/epub+zip",
            );
        }

        if let Some(subsection) = entry.subsection.as_deref() {
            link(&mut xml, 2, "subsection", subsection, NAVIGATION);
        }

        for (rel, href) in [
            ("http://opds-spec.org/image", entry.cover.as_deref()),
            (
                "http://opds-spec.org/image/thumbnail",
                entry.thumbnail.as_deref(),
            ),
        ] {
            if let Some(href) = href {
                link(&mut xml, 2, rel, href, "image/jpeg");
            }
        }

        xml.push_str("  </entry>\n");
    }

    xml.push_str("</feed>\n");
    xml
}

fn header(out: &mut String, id: &str, title: &str, updated: &str, self_url: &str, kind: &str) {
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(concat!(
        "<feed xmlns=\"http://www.w3.org/2005/Atom\" ",
        "xmlns:dc=\"http://purl.org/dc/terms\" ",
        "xmlns:opds=\"http://opds-spec.org/2010/catalog\">\n"
    ));
    element(out, 1, "id", id);
    element(out, 1, "title", title);
    element(out, 1, "updated", updated);
    out.push_str("  <author><name>KorSynk</name></author>\n");
    link(out, 1, "self", self_url, kind);
}

fn element(out: &mut String, level: usize, name: &str, value: &str) {
    let indent = "  ".repeat(level);
    out.push_str(&indent);
    out.push('<');
    out.push_str(name);
    out.push('>');
    out.push_str(&escape(value));
    out.push_str("</");
    out.push_str(name);
    out.push_str(">\n");
}

fn content(out: &mut String, level: usize, value: &str) {
    let indent = "  ".repeat(level);
    out.push_str(&indent);
    out.push_str("<content type=\"text\">");
    out.push_str(&escape(value));
    out.push_str("</content>\n");
}

fn link(out: &mut String, level: usize, rel: &str, href: &str, kind: &str) {
    let indent = "  ".repeat(level);
    out.push_str(&indent);
    out.push_str("<link rel=\"");
    out.push_str(&escape(rel));
    out.push_str("\" href=\"");
    out.push_str(&escape(href));
    out.push_str("\" type=\"");
    out.push_str(&escape(kind));
    out.push_str("\"/>\n");
}

/// Titles and author names carry any character, so every value goes through this.
pub fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());

    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters are not allowed in XML 1.0 at all.
            c if (c as u32) < 0x20 && c != '\n' && c != '\t' => out.push(' '),
            c => out.push(c),
        }
    }

    out
}

/// RFC 3339 in UTC, from a Unix timestamp. Dates before 1970 are not expected here.
pub fn rfc3339(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (hour, minute, second) = (rest / 3600, (rest % 3600) / 60, rest % 60);
    let (year, month, day) = civil_from_days(days);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Howard Hinnant's `civil_from_days`, with 1970-01-01 as day zero.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { y + 1 } else { y };

    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_render_as_rfc3339() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(rfc3339(1_796_474_897), "2026-12-05T12:48:17Z");
    }

    #[test]
    fn markup_and_quotes_are_escaped() {
        assert_eq!(
            escape("a & b <c> \"d\""),
            "a &amp; b &lt;c&gt; &quot;d&quot;"
        );
    }

    #[test]
    fn an_acquisition_entry_carries_a_download_link() {
        let feed = acquisition_feed(
            "https://example.test/opds/books",
            "https://example.test/opds",
            "Книги",
            "2026-12-05T00:00:00Z",
            None,
            &[Entry {
                id: "urn:yandex:book:CcIvNwsk".to_owned(),
                title: "Луна 84".to_owned(),
                authors: "Ислам Ханипаев".to_owned(),
                updated: "2026-12-05T00:00:00Z".to_owned(),
                language: "ru".to_owned(),
                summary: String::new(),
                cover: Some("https://example.test/opds/cover/abc".to_owned()),
                thumbnail: None,
                acquisition: Some("https://example.test/opds/download/abc".to_owned()),
                subsection: None,
            }],
        );

        assert!(feed.contains("rel=\"http://opds-spec.org/acquisition\""));
        assert!(feed.contains("href=\"https://example.test/opds/download/abc\""));
        assert!(feed.contains("<title>Луна 84</title>"));
        assert!(feed.contains("</feed>"));
    }
}
