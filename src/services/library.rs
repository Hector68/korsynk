//! The book index and the two protocol endpoints that read from it.
//!
//! `Library` is the single place that turns a client's document identifier, or a Moon+ `.po`
//! filename, into a book, and that converts between the three position representations in play:
//! a KOReader XPath, a `(spine, char offset)` pair, and a 0..1 percentage.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::services::epub;
use crate::services::store::{Book, MoonSample, Progress, Store};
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
}

impl Library {
    pub fn open(books_dir: impl Into<PathBuf>, database: &Path) -> laravel::Result<Self> {
        let store = Store::open(database)?;

        Ok(Self {
            books_dir: books_dir.into(),
            store,
            chapters: Mutex::new(HashMap::new()),
        })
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

        self.chapters
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(book_id, _), _| *book_id != id);

        Ok(())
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
            moon_samples: existing_samples(username, book.as_ref(), self)?,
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

    /// Records a Moon+ `.po` line: a spine, a character offset, and a percentage.
    pub fn record_position(
        &self,
        username: &str,
        book: &Book,
        spine: usize,
        char_offset: u32,
        percentage: f64,
        timestamp_ms: i64,
    ) -> laravel::Result<Progress> {
        let spine = spine.min(book.spine.len().saturating_sub(1));
        let chapter = self.chapter(book, spine)?;
        let char_offset = char_offset.min(chapter.total.max(char_offset));

        // No XPath is built here on purpose: `spine` and `char_offset` are Moon+'s own chapter and
        // offset, and turning them into an EPUB XPath points the reader into a different chapter
        // near the start of the book. The reader gets an XPath derived from the percentage instead,
        // which at least lands inside the same stretch of text.
        let xpath = String::new();
        let percentage = self.settle_percentage(Some(book), spine, char_offset, percentage);

        let mut moon_samples = existing_samples(username, Some(book), self)?;
        remember_sample(&mut moon_samples, percentage, spine, char_offset);

        // The sample is worth keeping even when the position itself loses the timestamp race, so
        // the next `GET` can still place Moon+ where it actually was.
        self.store.upsert_moon_sample(
            username,
            &format!("book:{}", book.id),
            &MoonSample {
                percentage,
                spine,
                char_offset,
            },
        )?;

        let progress = Progress {
            book_key: format!("book:{}", book.id),
            book_id: Some(book.id),
            spine,
            char_offset,
            xpath,
            percentage,
            device: "Moon+ Reader".to_owned(),
            device_id: "moonreader".to_owned(),
            timestamp_ms,
            moon_samples: Vec::new(),
        };

        let accepted = self.store.save_progress(username, &progress)?;
        if !accepted {
            tracing::info!(
                book = %book.filename,
                incoming = percentage,
                "Moon+ position ignored: the stored position is further"
            );
        }

        Ok(progress)
    }

    /// The `.po` line Moon+ should see for this book, if anything is stored.
    pub fn po_line(&self, username: &str, book: &Book) -> laravel::Result<Option<String>> {
        let book_key = format!("book:{}", book.id);
        let Some(progress) = self.store.progress(username, &book_key)? else {
            return Ok(None);
        };

        // Moon+ positions itself by its own chapter/offset pair and ignores the percentage, so a
        // position recorded by the reader has to be expressed in those coordinates. Replaying the
        // offset of a merely nearby sample would leave Moon+ exactly where it already stood — the
        // percentage in the line would change while the position would not.
        let samples = self.store.moon_samples(username, &book_key);
        let (spine, char_offset) = moon_coordinates(&samples, progress.percentage)
            .unwrap_or((progress.spine, progress.char_offset));

        Ok(Some(format!(
            "{}*{}@0#{}:{}%",
            progress.timestamp_ms,
            spine,
            char_offset,
            format_percentage(progress.percentage)
        )))
    }

    /// The `.po` line for a book the index doesn't know yet, kept so Moon+ can sync with itself.
    pub fn orphan_po_line(&self, username: &str, name: &str) -> laravel::Result<Option<String>> {
        let Some(progress) = self.store.progress(username, &format!("po:{name}"))? else {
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
        spine: usize,
        char_offset: u32,
        percentage: f64,
        timestamp_ms: i64,
    ) -> laravel::Result<()> {
        let progress = Progress {
            book_key: format!("po:{name}"),
            book_id: None,
            spine,
            char_offset,
            xpath: String::new(),
            percentage,
            device: "Moon+ Reader".to_owned(),
            device_id: "moonreader".to_owned(),
            timestamp_ms,
            moon_samples: vec![MoonSample {
                percentage,
                spine,
                char_offset,
            }],
        };

        self.store.save_progress(username, &progress)?;

        Ok(())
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
    pub spine: usize,
    pub char_offset: u32,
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

    let (_, rest) = rest.split_once('#').unwrap_or(("", rest));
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

/// The samples already stored for this book, so a device upload doesn't drop them.
fn existing_samples(
    username: &str,
    book: Option<&Book>,
    library: &Library,
) -> laravel::Result<Vec<MoonSample>> {
    let Some(book) = book else {
        return Ok(Vec::new());
    };

    Ok(library
        .store
        .moon_samples(username, &format!("book:{}", book.id)))
}

/// Places a percentage inside Moon+'s own coordinates: an exact sample when one is close, a point
/// between the two samples that bracket it, or an offset scaled from the nearest sample when only
/// one side of the book has been seen. Its chapter model isn't the EPUB's, so this is the only way
/// to express a position the reader recorded.
fn moon_coordinates(samples: &[MoonSample], percentage: f64) -> Option<(usize, u32)> {
    let nearest = samples.iter().min_by(|left, right| {
        (left.percentage - percentage)
            .abs()
            .total_cmp(&(right.percentage - percentage).abs())
    })?;

    if (nearest.percentage - percentage).abs() <= SAMPLE_TOLERANCE {
        return Some((nearest.spine, nearest.char_offset));
    }

    let spine = nearest.spine;
    let below = samples
        .iter()
        .filter(|sample| sample.spine == spine && sample.percentage <= percentage)
        .max_by(|left, right| left.percentage.total_cmp(&right.percentage));
    let above = samples
        .iter()
        .filter(|sample| sample.spine == spine && sample.percentage > percentage)
        .min_by(|left, right| left.percentage.total_cmp(&right.percentage));

    if let (Some(low), Some(high)) = (below, above) {
        let span = high.percentage - low.percentage;
        if span > f64::EPSILON {
            let ratio = (percentage - low.percentage) / span;
            let offset = f64::from(low.char_offset)
                + ratio * (f64::from(high.char_offset) - f64::from(low.char_offset));

            return Some((spine, land_early(offset, low.char_offset)));
        }
    }

    let anchor = below.or(above)?;
    if anchor.percentage <= f64::EPSILON {
        return Some((anchor.spine, anchor.char_offset));
    }

    let offset = f64::from(anchor.char_offset) * percentage / anchor.percentage;
    let floor = below.map_or(0, |sample| sample.char_offset);

    Some((anchor.spine, land_early(offset, floor)))
}

/// Rounds an estimated offset down by a small margin: Moon+'s coordinates come from its own
/// paragraph model, so the mapping can be a page or two out in either direction, and re-reading a
/// page is a smaller nuisance than skipping one.
fn land_early(offset: f64, floor: u32) -> u32 {
    let offset = offset.max(0.0).round() as u32;

    offset.saturating_sub(MOON_EARLY_CHARS).max(floor)
}

/// Keeps one sample per Moon+ position, ordered by percentage so lookup stays simple.
fn remember_sample(samples: &mut Vec<MoonSample>, percentage: f64, spine: usize, char_offset: u32) {
    samples.retain(|sample| !(sample.spine == spine && sample.char_offset == char_offset));
    samples.push(MoonSample {
        percentage,
        spine,
        char_offset,
    });
    samples.sort_by(|left, right| left.percentage.total_cmp(&right.percentage));

    if samples.len() > MAX_MOON_SAMPLES {
        samples.remove(0);
    }
}

const MAX_MOON_SAMPLES: usize = 64;

/// How far a remembered Moon+ sample may be from the current position before the sample is
/// considered too stale to reuse. This has to stay near "the same page": a wider window would
/// answer a reader position with the offset of a Moon+ position a few pages away, and Moon+ would
/// keep showing where it already was.
const SAMPLE_TOLERANCE: f64 = 0.001;

/// How far before the mapped position Moon+ is placed, counted in its own character offsets —
/// roughly two of its pages, so a reader position is met from before rather than overshot.
const MOON_EARLY_CHARS: u32 = 2_000;

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(percentage: f64, char_offset: u32) -> MoonSample {
        MoonSample {
            percentage,
            spine: 1,
            char_offset,
        }
    }

    #[test]
    fn reuses_a_sample_that_is_close_enough() {
        let samples = [sample(0.038, 12_270)];

        assert_eq!(moon_coordinates(&samples, 0.0385), Some((1, 12_270)));
    }

    #[test]
    fn places_a_reader_position_between_two_moon_samples() {
        let samples = [sample(0.038, 12_270), sample(0.165, 54_404)];

        // A reader position halfway between the samples lands halfway between their offsets,
        // pulled back a little so Moon+ meets it from before.
        assert_eq!(moon_coordinates(&samples, 0.1015), Some((1, 31_337)));
    }

    #[test]
    fn never_lands_before_the_previous_sample() {
        let samples = [sample(0.038, 1_000), sample(0.165, 54_404)];

        // The margin may not push the position into the stretch the sample already covers.
        assert_eq!(moon_coordinates(&samples, 0.039), Some((1, 1_000)));
    }

    #[test]
    fn scales_beyond_the_last_known_sample() {
        let samples = [sample(0.038, 12_270)];

        assert_eq!(moon_coordinates(&samples, 0.059), Some((1, 17_051)));
    }

    #[test]
    fn stays_put_without_samples() {
        assert_eq!(moon_coordinates(&[], 0.059), None);
    }
}
