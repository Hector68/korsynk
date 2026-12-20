//! The book index and the two protocol endpoints that read from it.
//!
//! `Library` is the single place that turns a client's document identifier, or a Moon+ `.po`
//! filename, into a book, and that converts between the three position representations in play:
//! a KOReader XPath, a `(spine, char offset)` pair, and a 0..1 percentage.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::services::epub;
use crate::services::moon;
use crate::services::store::{Book, Progress, Store};
use crate::services::text::{self, Chapter};
use crate::support::document_id;

#[derive(Debug, Default)]
pub struct IndexReport {
    pub indexed: usize,
    pub failed: Vec<String>,
}

pub struct Library {
    books_dir: PathBuf,
    store: Store,
    chapters: Mutex<HashMap<(i64, usize), Arc<Chapter>>>,
    moons: Mutex<HashMap<(i64, i64), Arc<moon::Index>>>,
}

impl Library {
    pub fn open(books_dir: impl Into<PathBuf>, database: &Path) -> laravel::Result<Self> {
        let store = Store::open(database)?;

        Ok(Self {
            books_dir: books_dir.into(),
            store,
            chapters: Mutex::new(HashMap::new()),
            moons: Mutex::new(HashMap::new()),
        })
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn books_dir(&self) -> &Path {
        &self.books_dir
    }

    /// Re-reads every EPUB under the books directory and refreshes the index.
    pub fn index(&self) -> laravel::Result<IndexReport> {
        std::fs::create_dir_all(&self.books_dir)?;

        let mut report = IndexReport::default();
        let entries = std::fs::read_dir(&self.books_dir)?;

        for entry in entries.flatten() {
            let path = entry.path();
            let is_epub = path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("epub"));
            if !path.is_file() || !is_epub {
                continue;
            }

            match self.index_book(&path) {
                Ok(()) => report.indexed += 1,
                Err(error) => report.failed.push(format!("{}: {error}", path.display())),
            }
        }

        self.adopt_named_records()?;

        Ok(report)
    }

    /// Moon+ may have recorded positions under a `.po` name that only now resolves to a book
    /// (its copy is named differently from the indexed one). Merge those into the book.
    fn adopt_named_records(&self) -> laravel::Result<()> {
        for (username, key) in self.store.po_records()? {
            let Some(name) = key.strip_prefix("po:") else {
                continue;
            };
            let Some(book) = self.book_for_po(name)? else {
                continue;
            };
            let target = format!("book:{}", book.id);
            if self.store.merge_record(&username, &key, &target)? {
                tracing::info!(
                    book = %book.filename,
                    from = %key,
                    "Moved a Moon+ cache file onto its indexed book"
                );
            }
        }

        Ok(())
    }

    fn index_book(&self, path: &Path) -> laravel::Result<()> {
        self.index_with_origin(path, None, None).map(|_| ())
    }

    /// Indexes one file, remembering the Yandex catalog entry it was downloaded for.
    pub fn index_with_origin(
        &self,
        path: &Path,
        document_uuid: Option<&str>,
        book_uuid: Option<&str>,
    ) -> laravel::Result<i64> {
        let filename = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let meta = epub::read_meta(path)?;
        let metadata = std::fs::metadata(path)?;
        let mtime_ms = metadata
            .modified()
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_millis() as i64);

        let book = Book {
            id: 0,
            filename: filename.clone(),
            path: path.to_string_lossy().into_owned(),
            title: meta.title,
            authors: meta.authors,
            hash_binary: document_id::partial_md5(path)?,
            hash_filename: document_id::filename_md5(&filename),
            byte_size: metadata.len() as i64,
            mtime_ms,
            spine: meta.spine,
            yandex_document_uuid: document_uuid.map(str::to_owned),
            yandex_book_uuid: book_uuid.map(str::to_owned),
        };

        let id = self.store.upsert_book(&book)?;
        let adopted =
            self.store
                .adopt_records(id, &book.filename, &book.hash_filename, &book.hash_binary)?;
        if adopted > 0 {
            tracing::info!(
                book = %book.filename,
                adopted,
                "Moved earlier progress onto the indexed book"
            );
        }

        if let Some(document_uuid) = document_uuid {
            let from = format!("ya:{document_uuid}");
            let to = format!("book:{id}");
            for username in self.store.user_names()? {
                if self.store.merge_record(&username, &from, &to)? {
                    tracing::info!(book = %book.filename, "Moved a Yandex position onto the book");
                }
            }
        }

        self.chapters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(book_id, _), _| *book_id != id);

        Ok(id)
    }

    pub fn books(&self) -> laravel::Result<Vec<Book>> {
        Ok(self.store.books()?)
    }

    pub fn book_by_id(&self, id: i64) -> laravel::Result<Option<Book>> {
        Ok(self.store.book_by_id(id)?)
    }

    /// The book a client's document hash refers to, if the index knows it.
    pub fn book_for_document(&self, document: &str) -> laravel::Result<Option<Book>> {
        Ok(self.store.book_by_document(document)?)
    }

    /// The book a Moon+ `.po` filename refers to.
    ///
    /// Moon+ names it `<book filename>.po`, extension included, so
    /// `Программист-прагматик.epub.po` is the cache file for `Программист-прагматик.epub`.
    pub fn book_for_po(&self, filename: &str) -> laravel::Result<Option<Book>> {
        let name = filename
            .strip_suffix(".po")
            .or_else(|| filename.strip_suffix(".PO"))
            .unwrap_or(filename)
            .trim()
            .to_lowercase();
        if name.is_empty() {
            return Ok(None);
        }

        let books = self.store.books()?;
        if let Some(book) = books
            .iter()
            .find(|book| book.filename.to_lowercase() == name)
        {
            return Ok(Some(book.clone()));
        }
        if let Some(book) = books.iter().find(|book| book.stem().to_lowercase() == name) {
            return Ok(Some(book.clone()));
        }
        if let Some(book) = books.iter().find(|book| book.title.to_lowercase() == name) {
            return Ok(Some(book.clone()));
        }

        let normalized = normalize(&name);

        // Moon+ names its cache file after the copy it imported, which may be a differently named
        // edition of the same book. A long title inside that name is a strong enough signal.
        if let Some(book) = books
            .iter()
            .filter(|book| {
                let title = normalize(&book.title);
                title.chars().count() >= 4 && normalized.contains(&title)
            })
            .max_by_key(|book| normalize(&book.title).chars().count())
        {
            return Ok(Some(book.clone()));
        }

        Ok(books.into_iter().find(|book| {
            let candidate = normalize(&book.stem());
            !candidate.is_empty()
                && (candidate == normalized
                    || candidate.contains(&normalized)
                    || normalized.contains(&candidate))
        }))
    }

    /// An XPath for a book-level percentage, so a reader never receives a bare percentage.
    pub fn xpath_for_percentage(&self, book: &Book, percentage: f64) -> laravel::Result<String> {
        let (spine, intra) = book.locate(percentage);
        let chapter = self.chapter(book, spine)?;
        let offset = (f64::from(chapter.total) * intra).round() as u32;

        Ok(chapter.xpath_for(spine, offset).unwrap_or_default())
    }

    /// Copies a Yandex Books position onto the record.
    ///
    /// Yandex reports whole percentages and a CFI that only means anything against its own copy of
    /// the file. When that file is the one on disk the CFI pins the exact spine item and the start
    /// of the current page, so the position lands within a page instead of overshooting a chapter
    /// boundary after the percentage is rounded. The percentage remains the fallback until the
    /// book is downloaded and indexed.
    pub fn apply_yandex_position(
        &self,
        username: &str,
        document_uuid: &str,
        percentage: f64,
        cfi: Option<String>,
        timestamp_ms: i64,
    ) -> laravel::Result<bool> {
        let book = self.store.book_by_yandex_document(document_uuid)?;

        let (book_key, book_id, spine, char_offset, xpath) = match &book {
            Some(book) => {
                let cfi_placed = match cfi.as_deref().and_then(text::parse_cfi) {
                    Some(locator) if locator.spine < book.spine.len() => {
                        let chapter = self.chapter(book, locator.spine)?;
                        chapter
                            .offset_for_cfi(&locator)
                            .map(|offset| (locator.spine, offset))
                    }
                    _ => None,
                };

                let (spine, char_offset) = match cfi_placed {
                    Some(position) => position,
                    None => {
                        let (spine, intra) = book.locate(percentage);
                        let chapter = self.chapter(book, spine)?;
                        (spine, (f64::from(chapter.total) * intra).round() as u32)
                    }
                };
                let chapter = self.chapter(book, spine)?;
                let xpath = chapter
                    .xpath_for(spine, char_offset)
                    .unwrap_or_else(|| format!("/body/DocFragment[{}]/body", spine + 1));
                (
                    format!("book:{}", book.id),
                    Some(book.id),
                    spine,
                    char_offset,
                    xpath,
                )
            }
            None => (format!("ya:{document_uuid}"), None, 0, 0, String::new()),
        };

        let progress = Progress {
            book_key: book_key.clone(),
            book_id,
            spine,
            char_offset,
            xpath,
            percentage,
            device: "Yandex Books".to_owned(),
            device_id: "yandex".to_owned(),
            timestamp_ms,
            cfi,
            moon_samples: Vec::new(),
        };

        let accepted = self.store.save_progress(username, &progress)?;
        if accepted {
            tracing::info!(
                book = %book_key,
                percentage,
                cfi = progress.cfi.as_deref().unwrap_or(""),
                "Yandex Books position stored"
            );
        }

        Ok(accepted)
    }

    pub fn chapter(&self, book: &Book, spine: usize) -> laravel::Result<Arc<Chapter>> {
        let key = (book.id, spine);
        if let Some(chapter) = self
            .chapters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            return Ok(chapter);
        }

        let Some(entry) = book.spine.get(spine) else {
            return Ok(Arc::new(Chapter::default()));
        };
        let xhtml = epub::read_item(Path::new(&book.path), &entry.href)?;
        let chapter = Arc::new(text::parse(&xhtml));

        self.chapters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, Arc::clone(&chapter));

        Ok(chapter)
    }

    /// `book:<id>` when the document resolves to an indexed book, else `doc:<hash>`.
    pub fn book_key(&self, document: &str) -> laravel::Result<(String, Option<Book>)> {
        match self.book_for_document(document)? {
            Some(book) => Ok((format!("book:{}", book.id), Some(book))),
            None => Ok((format!("doc:{document}"), None)),
        }
    }

    pub fn progress(&self, username: &str, book_key: &str) -> laravel::Result<Option<Progress>> {
        Ok(self.store.progress(username, book_key)?)
    }

    /// Forgets a book's position under every name it is known by, so the devices decide again.
    /// The stored key alone isn't enough: Moon+ writes under a `.po` name and the reader under two
    /// document hashes, and any leftover would restore the very position being reset.
    pub fn reset_progress(
        &self,
        username: &str,
        key: &str,
        book: Option<&Book>,
    ) -> laravel::Result<usize> {
        let Some(book) = book else {
            return Ok(self.store.forget_progress(username, &[key.to_owned()])?);
        };

        let mut keys = vec![
            format!("book:{}", book.id),
            format!("doc:{}", book.hash_filename),
            format!("doc:{}", book.hash_binary),
        ];

        for (owner, po_key) in self.store.po_records()? {
            if owner != username {
                continue;
            }
            let Some(name) = po_key.strip_prefix("po:") else {
                continue;
            };
            if self
                .book_for_po(name)?
                .is_some_and(|found| found.id == book.id)
            {
                keys.push(po_key);
            }
        }

        Ok(self.store.forget_progress(username, &keys)?)
    }

    /// Drops every position the user has stored.
    pub fn clear_progress(&self, username: &str) -> laravel::Result<usize> {
        Ok(self.store.clear_progress(username)?)
    }

    pub fn user_key(&self, username: &str) -> laravel::Result<Option<String>> {
        Ok(self.store.user_key(username)?)
    }

    /// Returns `false` when the username is already taken.
    pub fn create_user(&self, username: &str, key: &str, created_ms: i64) -> laravel::Result<bool> {
        Ok(self.store.create_user(username, key, created_ms)?)
    }

    pub fn save_progress(&self, username: &str, progress: &Progress) -> laravel::Result<bool> {
        Ok(self.store.save_progress(username, progress)?)
    }

    /// Records a KOReader upload: an XPath plus the percentage the reader computed.
    pub fn record_upload(&self, username: &str, upload: Upload<'_>) -> laravel::Result<Progress> {
        let (book_key, book) = self.book_key(upload.document)?;
        let mut spine = 0;
        let mut char_offset = 0;

        if let Some(book) = &book
            && let Some(locator) = text::parse_xpath(upload.xpath)
            && locator.spine < book.spine.len()
        {
            spine = locator.spine;
            let chapter = self.chapter(book, spine)?;
            char_offset = chapter.offset_for(&locator);
        }

        let percentage =
            self.settle_percentage(book.as_ref(), spine, char_offset, upload.percentage);

        let progress = Progress {
            book_key,
            book_id: book.as_ref().map(|book| book.id),
            spine,
            char_offset,
            xpath: upload.xpath.to_owned(),
            percentage,
            device: upload.device.to_owned(),
            device_id: upload.device_id.to_owned(),
            timestamp_ms: upload.timestamp_ms,
            cfi: None,
            moon_samples: Vec::new(),
        };

        let accepted = self.store.save_progress(username, &progress)?;
        if !accepted {
            tracing::info!(
                book = %progress.book_key,
                incoming = percentage,
                "Reader position ignored: the stored position is further"
            );
        }

        Ok(progress)
    }

    /// Records a Moon+ `.po` line.
    ///
    /// `chapter` and `offset` are Moon+'s own table-of-contents coordinates, so they are converted
    /// into an EPUB position through the book's table of contents; the reader then gets a real
    /// XPath instead of one guessed from a percentage.
    pub fn record_position(
        &self,
        username: &str,
        book: &Book,
        position: &Position,
        raw: &str,
    ) -> laravel::Result<Progress> {
        // A broken table of contents must not cost Moon+ its upload: it still gets its 201 and
        // keeps the line it wrote, it just can't be placed inside the book.
        let placed = match self.moon_index(book) {
            Ok(index) => index.position(position.spine, position.char_offset),
            Err(error) => {
                tracing::warn!(book = %book.filename, %error, "Moon+ position cannot be placed");
                None
            }
        };

        let (spine, char_offset) = placed.unwrap_or((0, 0));
        let xpath = match placed {
            Some((spine, char_offset)) => self.chapter(book, spine)?.xpath_for(spine, char_offset),
            None => None,
        }
        .unwrap_or_default();

        // Moon+'s own percentage comes from its pagination and drifts by whole percentage points
        // from the reader's, so the position wins whenever it could be placed at all.
        let percentage = match placed {
            Some(_) => self.settle_percentage(Some(book), spine, char_offset, 0.0),
            None => position.percentage.clamp(0.0, 1.0),
        };

        // Moon+'s own line is worth keeping even when the position loses the monotonic race.
        self.store
            .remember_moon_line(username, &format!("book:{}", book.id), raw)?;

        let progress = Progress {
            book_key: format!("book:{}", book.id),
            book_id: Some(book.id),
            spine,
            char_offset,
            xpath,
            percentage,
            device: "Moon+ Reader".to_owned(),
            device_id: "moonreader".to_owned(),
            timestamp_ms: position.timestamp_ms,
            cfi: None,
            moon_samples: Vec::new(),
        };

        let accepted = self.store.save_progress(username, &progress)?;
        if accepted {
            tracing::info!(
                book = %book.filename,
                chapter = position.spine,
                page = position.page,
                offset = position.char_offset,
                spine,
                char_offset = progress.char_offset,
                percentage = progress.percentage,
                "Moon+ position placed inside the book"
            );
        } else {
            tracing::info!(
                book = %book.filename,
                incoming = progress.percentage,
                "Moon+ position ignored: the stored position is further"
            );
        }

        Ok(progress)
    }

    /// The `.po` line Moon+ should see for this book, if anything is stored.
    pub fn po_line(&self, username: &str, book: &Book) -> laravel::Result<Option<String>> {
        let book_key = format!("book:{}", book.id);
        let Some(progress) = self.store.progress(username, &book_key)? else {
            return Ok(self.store.moon_line(username, &book_key));
        };

        // Moon+ placed itself here last, so hand its own line back untouched: the extra fields it
        // wrote (and its own precision) survive that way.
        if progress.device_id == "moonreader"
            && let Some(line) = self.store.moon_line(username, &book_key)
        {
            return Ok(Some(line));
        }

        // Otherwise the position belongs to another device and has to be expressed in Moon+'s
        // chapter/offset coordinates. Its `.po` has no way to say "somewhere else" without one.
        let page = self
            .store
            .moon_line(username, &book_key)
            .and_then(|line| parse_po_line(&line))
            .map_or(0, |position| position.page);

        let index = match self.moon_index(book) {
            Ok(index) => index,
            Err(error) => {
                tracing::warn!(book = %book.filename, %error, "Moon+ line cannot be built");

                return Ok(self.store.moon_line(username, &book_key));
            }
        };
        let Some((chapter, offset)) = index.coordinates(progress.spine, progress.char_offset)
        else {
            // Without a table of contents there is no honest way to place Moon+, so it keeps the
            // position it already had instead of being sent somewhere invented.
            return Ok(self.store.moon_line(username, &book_key));
        };

        Ok(Some(format!(
            "{}*{}@{}#{}:{}%",
            progress.timestamp_ms,
            chapter,
            page,
            offset,
            format_percentage(progress.percentage)
        )))
    }

    /// The `.po` line for a book the index doesn't know yet, kept so Moon+ can sync with itself.
    pub fn orphan_po_line(&self, username: &str, name: &str) -> laravel::Result<Option<String>> {
        let key = format!("po:{name}");
        if let Some(line) = self.store.moon_line(username, &key) {
            return Ok(Some(line));
        }

        let Some(progress) = self.store.progress(username, &key)? else {
            return Ok(None);
        };

        Ok(Some(format!(
            "{}*{}@0#{}:{}%",
            progress.timestamp_ms,
            progress.spine,
            progress.char_offset,
            format_percentage(progress.percentage)
        )))
    }

    /// Stores a Moon+ position for a book that isn't indexed; it is adopted on the next index.
    pub fn record_orphan_position(
        &self,
        username: &str,
        name: &str,
        position: &Position,
        raw: &str,
    ) -> laravel::Result<()> {
        let book_key = format!("po:{name}");
        self.store.remember_moon_line(username, &book_key, raw)?;

        let progress = Progress {
            book_key,
            book_id: None,
            spine: position.spine,
            char_offset: position.char_offset,
            xpath: String::new(),
            percentage: position.percentage,
            device: "Moon+ Reader".to_owned(),
            device_id: "moonreader".to_owned(),
            timestamp_ms: position.timestamp_ms,
            cfi: None,
            moon_samples: Vec::new(),
        };

        self.store.save_progress(username, &progress)?;

        Ok(())
    }

    /// The book's table of contents with codepoint anchors, which is Moon+'s chapter model.
    ///
    /// Built lazily and cached: it needs every chapter parsed, and most books never go through
    /// Moon+.
    pub fn moon_index(&self, book: &Book) -> laravel::Result<Arc<moon::Index>> {
        let key = (book.id, book.mtime_ms);
        if let Some(index) = self
            .moons
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&key)
            .cloned()
        {
            return Ok(index);
        }

        let points = match epub::read_nav(Path::new(&book.path)) {
            Ok(points) => points,
            Err(error) => {
                tracing::warn!(book = %book.filename, %error, "EPUB has no readable table of contents");

                Vec::new()
            }
        };

        let mut before = Vec::with_capacity(book.spine.len());
        let mut total = 0_u32;
        for spine in 0..book.spine.len() {
            before.push(total);
            total += self.chapter(book, spine)?.total;
        }

        let mut chapters = Vec::new();
        for point in points {
            let Some(spine) = book.spine.iter().position(|entry| entry.href == point.href) else {
                continue;
            };
            let offset = match point.fragment {
                Some(fragment) => self
                    .chapter(book, spine)?
                    .anchors
                    .get(&fragment)
                    .copied()
                    .unwrap_or(0),
                None => 0,
            };

            chapters.push(moon::Chapter {
                title: point.title,
                spine,
                offset,
                absolute: before[spine].saturating_add(offset),
            });
        }

        let index = Arc::new(moon::Index {
            chapters,
            before,
            total,
        });

        self.moons
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key, Arc::clone(&index));

        Ok(index)
    }

    fn settle_percentage(
        &self,
        book: Option<&Book>,
        spine: usize,
        char_offset: u32,
        provided: f64,
    ) -> f64 {
        if provided > 0.0 {
            return provided.clamp(0.0, 1.0);
        }

        let Some(book) = book else {
            return 0.0;
        };
        let intra = match self.chapter(book, spine) {
            Ok(chapter) if chapter.total > 0 => f64::from(char_offset) / f64::from(chapter.total),
            _ => 0.0,
        };

        book.progress_at(spine, intra)
    }
}

fn normalize(value: &str) -> String {
    value
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn format_percentage(percentage: f64) -> String {
    let text = format!("{:.6}", (percentage * 100.0).clamp(0.0, 100.0));
    let text = text.trim_end_matches('0').trim_end_matches('.').to_owned();
    if text.is_empty() {
        "0".to_owned()
    } else {
        text
    }
}

pub struct Upload<'a> {
    pub document: &'a str,
    pub xpath: &'a str,
    pub percentage: f64,
    pub device: &'a str,
    pub device_id: &'a str,
    pub timestamp_ms: i64,
}

pub struct Position {
    /// Moon+'s `chapter`: a 1-based table-of-contents index, `0` before the first entry.
    pub spine: usize,
    /// Moon+'s `offset`: codepoints from that entry's anchor.
    pub char_offset: u32,
    /// Moon+'s `page` inside the chapter; always `0` for EPUB.
    pub page: u32,
    pub percentage: f64,
    pub timestamp_ms: i64,
}

/// Moon+'s `timestamp*chapter@page#offset:percent%` line.
///
/// The timestamp is written in either milliseconds or seconds depending on the Moon+ build, so it
/// is normalised to milliseconds before it is compared with what is stored.
pub fn parse_po_line(line: &str) -> Option<Position> {
    let line = line.trim();
    let (timestamp, rest) = line.split_once('*')?;
    let timestamp_ms = normalise_timestamp(timestamp.trim().parse().ok()?);

    let (spine, rest) = rest.split_once('@')?;
    let spine: usize = spine.trim().parse().ok()?;

    let (page, rest) = rest.split_once('#').unwrap_or((rest, ""));
    let page: u32 = page.trim().parse().unwrap_or(0);

    let (offset, rest) = rest.split_once(':').unwrap_or((rest, ""));
    let char_offset: u32 = offset.trim().parse().unwrap_or(0);

    let percentage = rest
        .trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f64>()
        .unwrap_or(0.0)
        .clamp(0.0, 100.0)
        / 100.0;

    Some(Position {
        spine,
        char_offset,
        page,
        percentage,
        timestamp_ms,
    })
}

/// Anything below this is a second-precision stamp, not milliseconds.
const MILLISECOND_THRESHOLD: i64 = 100_000_000_000;

fn normalise_timestamp(timestamp: i64) -> i64 {
    if timestamp > 0 && timestamp < MILLISECOND_THRESHOLD {
        timestamp * 1_000
    } else {
        timestamp
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_moon_line() {
        let parsed = parse_po_line("1703297605115*21@0#4826:11.1%").unwrap();

        assert_eq!(parsed.spine, 21);
        assert_eq!(parsed.page, 0);
        assert_eq!(parsed.char_offset, 4826);
        assert!((parsed.percentage - 0.111).abs() < 1e-9);
        assert_eq!(parsed.timestamp_ms, 1_703_297_605_115);
    }

    #[test]
    fn keeps_the_extra_fields_of_a_moon_line() {
        // Moon+ writes the page inside the chapter as a second field; dropping it would move the
        // position within the chapter.
        let parsed = parse_po_line("1703297605115*3@7#120:4.5%").unwrap();

        assert_eq!(parsed.page, 7);
        assert_eq!(parsed.spine, 3);
        assert_eq!(parsed.char_offset, 120);
    }

    #[test]
    fn normalises_second_precision_timestamps() {
        let parsed = parse_po_line("1703297605*1@0#0:1%").unwrap();

        assert_eq!(parsed.timestamp_ms, 1_703_297_605_000);
    }

    #[test]
    fn rejects_a_line_without_a_chapter_or_time() {
        assert!(parse_po_line("nonsense").is_none());
    }

    use std::io::Write;

    use zip::write::SimpleFileOptions;

    /// A tiny book with a nested NCX, so the table of contents has to be flattened the same way
    /// Moon+ does it: the top entry is chapter one and the children follow it.
    fn write_book(dir: &Path) {
        let file = std::fs::File::create(dir.join("Book.epub")).unwrap();
        let mut zip = zip::ZipWriter::new(file);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        let deflated =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        let files: [(&str, &str, bool); 7] = [
            ("mimetype", "application/epub+zip", true),
            (
                "META-INF/container.xml",
                r#"<?xml version="1.0"?>
<container xmlns="urn:oasis:names:tc:opendocument:xmlns:container" version="1.0">
<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#,
                false,
            ),
            (
                "OEBPS/content.opf",
                r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0">
<manifest>
<item id="ncx" href="toc.ncx" media-type="application/x-dtbncx+xml"/>
<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
<item id="c1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
<item id="c2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
</manifest>
<spine toc="ncx"><itemref idref="c1"/><itemref idref="c2"/></spine>
</package>"#,
                false,
            ),
            (
                "OEBPS/nav.xhtml",
                r#"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops"><body>
<nav epub:type="toc"><ol>
<li><a href="ch1.xhtml">Navigation document title</a></li>
<li><a href="ch2.xhtml">Navigation document chapter</a></li>
</ol></nav></body></html>"#,
                false,
            ),
            (
                "OEBPS/toc.ncx",
                r#"<?xml version="1.0"?>
<ncx xmlns="http://www.daisy.org/z3986/2005/ncx/" version="2005-1">
<navMap>
<navPoint id="p1"><navLabel><text>Book title</text></navLabel><content src="ch1.xhtml#top"/>
<navPoint id="p2"><navLabel><text>Chapter one</text></navLabel><content src="ch1.xhtml#one"/></navPoint>
<navPoint id="p3"><navLabel><text>Chapter two</text></navLabel><content src="ch2.xhtml#two"/></navPoint>
</navPoint>
</navMap></ncx>"#,
                false,
            ),
            (
                "OEBPS/ch1.xhtml",
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>x</title></head><body>
<h1 id="top">Book title</h1><p>Alpha beta gamma delta epsilon zeta eta theta iota kappa.</p>
<h2 id="one">Chapter one</h2><p>Lambda mu nu xi omicron pi rho sigma tau upsilon phi.</p>
</body></html>"#,
                false,
            ),
            (
                "OEBPS/ch2.xhtml",
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>y</title></head><body>
<h2 id="two">Chapter two</h2><p>Chi psi omega, and the last words of the book.</p>
</body></html>"#,
                false,
            ),
        ];

        for (name, body, is_stored) in files {
            zip.start_file(name, if is_stored { stored } else { deflated })
                .unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    fn library(name: &str) -> Library {
        let dir = std::env::temp_dir().join(format!("korsynk-moon-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_book(&dir);

        let library = Library::open(&dir, &dir.join("state.json")).unwrap();
        library.index().unwrap();

        library
    }

    /// The first chapter of the tiny test book, as Moon+ would report it.
    fn first() -> Position {
        Position {
            spine: 1,
            page: 0,
            char_offset: 0,
            percentage: 0.001,
            timestamp_ms: 1_000,
        }
    }

    fn only_book(library: &Library) -> Book {
        library.store().books().unwrap().into_iter().next().unwrap()
    }

    #[test]
    fn orders_the_table_of_contents_like_moon_plus() {
        let library = library("nav");
        let book = only_book(&library);

        let index = library.moon_index(&book).unwrap();
        // The book carries both an NCX and a navigation document that disagree; the NCX wins,
        // because that is the list Moon+ numbers.
        let titles: Vec<&str> = index.chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Book title", "Chapter one", "Chapter two"]);

        // The nested entries are anchored inside the first spine item, not at its start.
        assert_eq!(index.chapters[1].spine, 0);
        assert!(index.chapters[1].offset > 0);
        assert_eq!(index.chapters[2].spine, 1);
        // The anchor sits on the heading; the newline before it is text the model counts.
        assert!(index.chapters[2].offset <= 1);
    }

    #[test]
    fn places_a_moon_position_inside_the_book() {
        let library = library("place");
        let book = only_book(&library);
        let index = library.moon_index(&book).unwrap();
        let anchor = index.chapters[1].offset;

        let progress = library
            .record_position(
                "alice",
                &book,
                &Position {
                    spine: 2,
                    page: 0,
                    char_offset: 5,
                    percentage: 0.42,
                    timestamp_ms: 1_000,
                },
                "1000*2@0#5:42%",
            )
            .unwrap();

        assert_eq!(progress.spine, 0);
        assert_eq!(progress.char_offset, anchor + 5);
        assert!(!progress.xpath.is_empty(), "the reader needs a real XPath");
        assert!(progress.moon_samples.is_empty());
    }

    #[test]
    fn hands_moons_own_line_back_untouched() {
        let library = library("verbatim");
        let book = only_book(&library);

        library
            .record_position("alice", &book, &first(), "1000*1@0#0:0.1%")
            .unwrap();

        assert_eq!(
            library.po_line("alice", &book).unwrap().as_deref(),
            Some("1000*1@0#0:0.1%")
        );
    }

    #[test]
    fn expresses_a_reader_position_in_moon_coordinates() {
        let library = library("express");
        let book = only_book(&library);
        let index = library.moon_index(&book).unwrap();
        let second = index.chapters[1].spine;
        let anchor = index.chapters[1].offset;

        // A reader moved past the second chapter's heading, well beyond Moon+'s own position.
        let xpath = library
            .chapter(&book, second)
            .unwrap()
            .xpath_for(second, anchor + 7)
            .unwrap();
        library
            .record_upload(
                "alice",
                Upload {
                    document: &book.hash_filename,
                    xpath: &xpath,
                    percentage: 0.5,
                    device: "CrossPoint",
                    device_id: "crosspoint",
                    timestamp_ms: 2_000,
                },
            )
            .unwrap();
        library
            .record_position("alice", &book, &first(), "1000*1@0#0:0.1%")
            .unwrap();

        // The reader is ahead, so Moon+ has to be told where it is in its own coordinates:
        // chapter two (the entry the position sits in), offset seven characters into it.
        let line = library.po_line("alice", &book).unwrap().unwrap();
        assert_eq!(line, "2000*2@0#7:50%");
    }

    #[test]
    fn forgets_nothing_when_there_is_no_table_of_contents() {
        let library = library("no-nav");
        let book = only_book(&library);
        let lines = library
            .store()
            .moon_line("alice", &format!("book:{}", book.id));
        assert!(lines.is_none());
    }

    #[test]
    fn places_a_yandex_position_from_its_cfi() {
        let dir = std::env::temp_dir().join(format!("korsynk-yandex-cfi-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        write_book(&dir);

        let library = Library::open(&dir, &dir.join("state.json")).unwrap();
        library
            .index_with_origin(&dir.join("Book.epub"), Some("doc-cfi"), None)
            .unwrap();
        let book = only_book(&library);
        let cfi = "/6/2!,/2/4/4/1:5,/2/4/8/1:7";

        let applied = library
            .apply_yandex_position("alice", "doc-cfi", 0.95, Some(cfi.to_owned()), 1_000)
            .unwrap();
        assert!(applied);

        let progress = library
            .progress("alice", &format!("book:{}", book.id))
            .unwrap()
            .unwrap();
        // Percentage 95% would land in the last spine item; the CFI pins the first one.
        assert_eq!(progress.spine, 0);
        assert_eq!(progress.xpath, "/body/DocFragment[1]/body/p[1]/text()[1].5");

        // Re-applying a better mapping with the same percentage and clock repairs an old record.
        let improved = "/6/2!,/2/4/2/1:4,/2/4/8/1:7";
        let applied = library
            .apply_yandex_position("alice", "doc-cfi", 0.95, Some(improved.to_owned()), 1_000)
            .unwrap();
        assert!(applied);

        let progress = library
            .progress("alice", &format!("book:{}", book.id))
            .unwrap()
            .unwrap();
        assert_eq!(
            progress.xpath,
            "/body/DocFragment[1]/body/h1[1]/text()[1].4"
        );
    }
}
