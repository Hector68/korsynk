//! The virtual WebDAV share Moon+ Reader Pro syncs through.
//!
//! Nothing is ever written to disk: a `.po` cache file is generated from the same state the
//! KOReader endpoints use, and a `PUT` to it is parsed straight into a progress record.
//!
//! Moon+ mirrors the book's folder under the configured URL, so the actual request is
//! `GET <base>/<any>/<path>/.Moon+/Cache/<book filename>.po` — the cache directory can sit at
//! any depth, and the file keeps the book's extension.

use laravel::http::{HeaderMap, IntoResponse, Request, Response, StatusCode, header};

use crate::services::library::{Library, parse_po_line};

const DIRECTORY: &str = ".Moon+";
const CACHE: &str = "Cache";
const ALLOW: &str = "OPTIONS, GET, HEAD, PUT, DELETE, PROPFIND, MKCOL, MOVE, COPY, LOCK, UNLOCK";

pub fn dispatch(request: &Request, username: &str, library: &Library) -> Response {
    let decoded = percent_encoding::percent_decode_str(request.path())
        .decode_utf8_lossy()
        .into_owned();
    let path = decoded.strip_prefix("/webdav").unwrap_or(&decoded);
    let segments: Vec<&str> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();

    match request.method().as_str() {
        "OPTIONS" => options(),
        "MKCOL" => StatusCode::CREATED.into_response(),
        "PROPFIND" => propfind(request, &segments, username, library),
        "GET" | "HEAD" => download(&segments, username, library),
        "PUT" => upload(request, &segments, username, library),
        "LOCK" => lock(),
        "UNLOCK" | "DELETE" => StatusCode::NO_CONTENT.into_response(),
        "MOVE" | "COPY" => StatusCode::CREATED.into_response(),
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

fn options() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::HeaderName::from_static("dav"),
        header::HeaderValue::from_static("1, 2"),
    );
    headers.insert(header::ALLOW, header::HeaderValue::from_static(ALLOW));
    headers.insert(
        header::HeaderName::from_static("ms-author-via"),
        header::HeaderValue::from_static("DAV"),
    );

    (StatusCode::OK, headers, "").into_response()
}

fn lock() -> Response {
    let body = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <D:prop xmlns:D=\"DAV:\"><D:lockdiscovery><D:activelock>\
                <D:locktype><D:write/></D:locktype>\
                <D:lockscope><D:exclusive/></D:lockscope>\
                <D:depth>infinity</D:depth>\
                <D:timeout>Second-3600</D:timeout>\
                <D:locktoken><D:href>urn:uuid:kor-synk-lock</D:href></D:locktoken>\
                </D:activelock></D:lockdiscovery></D:prop>";

    xml(StatusCode::OK, body)
}

fn download(segments: &[&str], username: &str, library: &Library) -> Response {
    let Some(name) = position_name(segments) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let book = match library.book_for_po(name) {
        Ok(Some(book)) => book,
        Ok(None) => {
            return match library.orphan_po_line(username, name) {
                Ok(Some(line)) => text(StatusCode::OK, "text/plain; charset=utf-8", &line),
                Ok(None) => StatusCode::NOT_FOUND.into_response(),
                Err(error) => failure(error),
            };
        }
        Err(error) => return failure(error),
    };

    match library.po_line(username, &book) {
        Ok(Some(line)) => text(StatusCode::OK, "text/plain; charset=utf-8", &line),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => failure(error),
    }
}

fn upload(request: &Request, segments: &[&str], username: &str, library: &Library) -> Response {
    let Some(name) = position_name(segments) else {
        return StatusCode::CREATED.into_response();
    };

    let body = request
        .content()
        .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
        .unwrap_or_default();

    let Some(position) = parse_po_line(&body) else {
        tracing::warn!(%name, body = %body.trim(), "Moon+ sent a position line that doesn't parse");

        return StatusCode::CREATED.into_response();
    };
    tracing::info!(%name, "Moon+ uploaded a position: {}", body.trim());
    tracing::info!(
        spine = position.spine,
        offset = position.char_offset,
        percentage = position.percentage,
        timestamp_ms = position.timestamp_ms,
        "Moon+ position parsed"
    );

    let book = match library.book_for_po(name) {
        Ok(Some(book)) => book,
        Ok(None) => {
            tracing::info!(
                %name,
                "Moon+ position stored for a book that isn't indexed yet"
            );

            return match library.record_orphan_position(
                username,
                name,
                position.spine,
                position.char_offset,
                position.percentage,
                position.timestamp_ms,
            ) {
                Ok(()) => StatusCode::CREATED.into_response(),
                Err(error) => failure(error),
            };
        }
        Err(error) => return failure(error),
    };

    match library.record_position(
        username,
        &book,
        position.spine,
        position.char_offset,
        position.percentage,
        position.timestamp_ms,
    ) {
        Ok(progress) => {
            tracing::info!(
                book = %book.filename,
                spine = progress.spine,
                offset = progress.char_offset,
                percentage = progress.percentage,
                "Moon+ position received"
            );
            StatusCode::CREATED.into_response()
        }
        Err(error) => failure(error),
    }
}

fn propfind(request: &Request, segments: &[&str], username: &str, library: &Library) -> Response {
    let depth = request.header("depth").unwrap_or("1");
    let children = depth != "0";
    let mut entries = Vec::new();

    match cache_marker(segments) {
        Some(marker) => match &segments[marker + 2..] {
            [] => {
                entries.push(Entry::directory(&directory_href(segments), CACHE));
                if children {
                    match cached_positions(username, library, segments) {
                        Ok(positions) => entries.extend(positions),
                        Err(error) => return failure(error),
                    }
                }
            }
            [name] => match file_entry(segments, name, username, library) {
                Ok(Some(entry)) => entries.push(entry),
                Ok(None) => return StatusCode::NOT_FOUND.into_response(),
                Err(error) => return failure(error),
            },
            _ => return StatusCode::NOT_FOUND.into_response(),
        },
        None => {
            let name = segments.last().copied().unwrap_or("webdav");
            entries.push(Entry::directory(&directory_href(segments), name));
            if children {
                let mut child = segments.to_vec();
                child.push(DIRECTORY);
                entries.push(Entry::directory(&directory_href(&child), DIRECTORY));
            }
        }
    }

    let mut body = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">\n",
    );
    for entry in entries {
        body.push_str(&entry.render());
    }
    body.push_str("</D:multistatus>\n");

    xml(StatusCode::MULTI_STATUS, &body)
}

fn cached_positions(
    username: &str,
    library: &Library,
    directory: &[&str],
) -> laravel::Result<Vec<Entry>> {
    let mut entries = Vec::new();

    for book in library.books()? {
        if library.po_line(username, &book)?.is_none() {
            continue;
        }
        let name = format!("{}.po", book.filename);
        let mut path = directory.to_vec();
        path.push(&name);

        entries.push(Entry::file(
            &href(&path),
            &name,
            format!("{}.po", book.filename).len(),
            book.mtime_ms,
        ));
    }

    Ok(entries)
}

fn file_entry(
    directory: &[&str],
    name: &str,
    username: &str,
    library: &Library,
) -> laravel::Result<Option<Entry>> {
    let Some(book) = library.book_for_po(name)? else {
        return Ok(None);
    };
    let Some(line) = library.po_line(username, &book)? else {
        return Ok(None);
    };

    let mut path = directory.to_vec();
    path.push(name);

    Ok(Some(Entry::file(
        &href(&path),
        name,
        line.len(),
        book.mtime_ms,
    )))
}

/// The index of `.Moon+` when the path contains `.Moon+/Cache`.
fn cache_marker(segments: &[&str]) -> Option<usize> {
    segments
        .windows(2)
        .position(|pair| pair == [DIRECTORY, CACHE])
}

/// The `.po` name a request addresses, if it addresses one.
fn position_name<'a>(segments: &[&'a str]) -> Option<&'a str> {
    let name = segments.last()?;
    let is_position = name.to_ascii_lowercase().ends_with(".po")
        && cache_marker(segments).is_some_and(|marker| segments.len() > marker + 2);

    is_position.then_some(*name)
}

fn href(segments: &[&str]) -> String {
    let mut path = String::from("/webdav/");
    for (index, segment) in segments.iter().enumerate() {
        if index > 0 {
            path.push('/');
        }
        path.push_str(&encode(segment));
    }

    path
}

fn directory_href(segments: &[&str]) -> String {
    let mut path = href(segments);
    path.push('/');

    path
}

struct Entry {
    href: String,
    name: String,
    is_directory: bool,
    size: usize,
    modified_ms: i64,
}

impl Entry {
    fn directory(href: &str, name: &str) -> Self {
        Self {
            href: href.to_owned(),
            name: name.to_owned(),
            is_directory: true,
            size: 0,
            modified_ms: 0,
        }
    }

    fn file(href: &str, name: &str, size: usize, modified_ms: i64) -> Self {
        Self {
            href: href.to_owned(),
            name: name.to_owned(),
            is_directory: false,
            size,
            modified_ms,
        }
    }

    fn render(&self) -> String {
        let mut properties = String::new();

        if self.is_directory {
            properties.push_str("<D:resourcetype><D:collection/></D:resourcetype>");
        } else {
            properties.push_str("<D:resourcetype/>");
            properties.push_str(&format!(
                "<D:getcontentlength>{}</D:getcontentlength>",
                self.size
            ));
            properties.push_str("<D:getcontenttype>text/plain</D:getcontenttype>");
            properties.push_str(&format!("<D:getetag>\"{}\"</D:getetag>", self.modified_ms));
        }
        properties.push_str(&format!(
            "<D:getlastmodified>{}</D:getlastmodified>",
            http_date(self.modified_ms)
        ));

        format!(
            "<D:response>\n<D:href>{}</D:href>\n<D:propstat>\n<D:prop>\n\
             <D:displayname>{}</D:displayname>\n{properties}\n</D:prop>\n\
             <D:status>HTTP/1.1 200 OK</D:status>\n</D:propstat>\n</D:response>\n",
            escape(&self.href),
            escape(&self.name)
        )
    }
}

fn xml(status: StatusCode, body: &str) -> Response {
    text(status, "application/xml; charset=utf-8", body)
}

fn text(status: StatusCode, content_type: &'static str, body: &str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static(content_type),
    );

    (status, headers, body.to_owned()).into_response()
}

fn failure(error: laravel::Error) -> Response {
    tracing::error!(%error, "WebDAV request failed");

    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn encode(value: &str) -> String {
    const RESERVED: &percent_encoding::AsciiSet = &percent_encoding::CONTROLS
        .add(b' ')
        .add(b'"')
        .add(b'<')
        .add(b'>')
        .add(b'#')
        .add(b'%')
        .add(b'?')
        .add(b'[')
        .add(b']')
        .add(b'\\')
        .add(b'^')
        .add(b'`')
        .add(b'{')
        .add(b'|')
        .add(b'}');

    percent_encoding::utf8_percent_encode(value, RESERVED).to_string()
}

fn http_date(millis: i64) -> String {
    const WEEKDAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];

    let seconds = millis / 1_000;
    let days = seconds.div_euclid(86_400);
    let remainder = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let weekday = WEEKDAYS[days.rem_euclid(7) as usize];

    format!(
        "{weekday}, {day:02} {} {year} {:02}:{:02}:{:02} GMT",
        MONTHS[(month - 1) as usize],
        remainder / 3_600,
        (remainder % 3_600) / 60,
        remainder % 60
    )
}

/// Howard Hinnant's `civil_from_days`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if month <= 2 { year + 1 } else { year };

    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_an_http_date() {
        assert_eq!(http_date(0), "Thu, 01 Jan 1970 00:00:00 GMT");
        assert_eq!(
            http_date(1_700_000_000_000),
            "Tue, 14 Nov 2023 22:13:20 GMT"
        );
    }

    #[test]
    fn finds_the_cache_directory_at_any_depth() {
        let segments = ["Apps", "Books", ".Moon+", "Cache", "Книга.epub.po"];

        assert_eq!(cache_marker(&segments), Some(2));
        assert_eq!(position_name(&segments), Some("Книга.epub.po"));
        assert_eq!(position_name(&segments[..4]), None);
        assert_eq!(position_name(&["Books", ".Moon+", "Cache", "x.an"]), None);
    }

    #[test]
    fn builds_hrefs_without_a_trailing_slash_for_files() {
        let directory = ["Apps", "Books", ".Moon+", "Cache"];

        assert_eq!(
            directory_href(&directory),
            "/webdav/Apps/Books/.Moon+/Cache/"
        );
        assert_eq!(
            href(&["Apps", "Books", ".Moon+", "Cache", "Книга.epub.po"]),
            "/webdav/Apps/Books/.Moon+/Cache/%D0%9A%D0%BD%D0%B8%D0%B3%D0%B0.epub.po"
        );
    }
}
