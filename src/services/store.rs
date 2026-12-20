//! The whole sync state in one JSON file.
//!
//! Every mutation is written through to disk atomically (temp file + rename), so a crash never
//! leaves a half-written state file. Progress is keyed by book identity rather than by document
//! hash, so a reader syncing by filename and one syncing by content hash update the same entry.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use serde::{Deserialize, Serialize};

use crate::services::epub::SpineEntry;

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

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self(error.to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Book {
    pub id: i64,
    pub filename: String,
    pub path: String,
    pub title: String,
    pub authors: String,
    pub hash_binary: String,
    pub hash_filename: String,
    pub byte_size: i64,
    pub mtime_ms: i64,
    pub spine: Vec<SpineEntry>,
    /// The Yandex Books document a downloaded file came from, so its CFI can be mapped onto this
    /// exact byte stream.
    #[serde(default)]
    pub yandex_document_uuid: Option<String>,
    /// The Yandex Books catalog uuid of the same book.
    #[serde(default)]
    pub yandex_book_uuid: Option<String>,
}

impl Book {
    pub fn book_size(&self) -> u64 {
        self.spine.last().map_or(0, |entry| entry.cumulative)
    }

    pub fn stem(&self) -> String {
        self.filename
            .rsplit_once('.')
            .map_or(self.filename.clone(), |(stem, _)| stem.to_owned())
    }

    /// The fraction of the book before `spine`.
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
        let before = spine
            .checked_sub(1)
            .map_or(0, |previous| self.spine[previous].cumulative);
        ((before as f64 + intra.clamp(0.0, 1.0) * entry.size as f64) / size as f64).clamp(0.0, 1.0)
    }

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
                let intra = if entry.size == 0 {
                    0.0
                } else {
                    ((target - before as f64) / entry.size as f64).clamp(0.0, 1.0)
                };
                return (index, intra);
            }
        }

        (self.spine.len() - 1, 1.0)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Progress {
    pub book_key: String,
    pub book_id: Option<i64>,
    pub spine: usize,
    pub char_offset: u32,
    pub xpath: String,
    pub percentage: f64,
    pub device: String,
    pub device_id: String,
    pub timestamp_ms: i64,
    /// The Yandex Books CFI this position came from, kept for an exact mapping later.
    #[serde(default)]
    pub cfi: Option<String>,
    /// Positions Moon+ reported for this book, in its own chapter/offset coordinates.
    ///
    /// Its `spine` is a chapter index of its own paragraph model, not the EPUB spine index, so the
    /// only reliable way to place it is to reuse a position it wrote itself.
    #[serde(default)]
    pub moon_samples: Vec<MoonSample>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoonSample {
    pub percentage: f64,
    pub spine: usize,
    pub char_offset: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct User {
    pub key: String,
    pub created_ms: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub books: Vec<Book>,
    #[serde(default)]
    pub users: BTreeMap<String, User>,
    /// `username -> book_key -> progress`
    #[serde(default)]
    pub progress: BTreeMap<String, BTreeMap<String, Progress>>,
    /// `username -> book_key -> Moon+ samples`.
    ///
    /// Kept apart from the positions: a position can be reset or move on, but the mapping into
    /// Moon+'s own chapter/offset coordinates is what lets it be placed inside a book at all, so
    /// it has to outlive any single record.
    #[serde(default)]
    pub samples: BTreeMap<String, BTreeMap<String, Vec<MoonSample>>>,
    /// `username -> book_key -> the exact `.po` line Moon+ last wrote`.
    ///
    /// Moon+'s own line is the only position that can be reproduced faithfully, so it is stored
    /// verbatim and served back unchanged while Moon+ is still the device that owns the position.
    /// It survives a reset for the same reason the samples do.
    #[serde(default)]
    pub moon_lines: BTreeMap<String, BTreeMap<String, String>>,
}

/// Two percentages closer than this are the same position.
const POSITION_EPSILON: f64 = 1e-6;

/// How many Moon+ positions are remembered per book.
const SAMPLE_LIMIT: usize = 64;

/// A further position always wins, so a client with a broken clock (Moon+ reports a stamp a year
/// old) still moves the book forward; stepping back needs a newer stamp.
fn merge(existing: &mut Progress, incoming: Progress) {
    let mut samples = std::mem::take(&mut existing.moon_samples);
    for sample in incoming.moon_samples.iter().cloned() {
        remember(&mut samples, sample);
    }

    let forward = incoming.percentage > existing.percentage + POSITION_EPSILON;
    let same = (incoming.percentage - existing.percentage).abs() <= POSITION_EPSILON;
    if forward || (same && incoming.timestamp_ms > existing.timestamp_ms) {
        *existing = incoming;
    }
    existing.moon_samples = samples;
}

fn remember(samples: &mut Vec<MoonSample>, sample: MoonSample) {
    samples.retain(|existing| {
        !(existing.spine == sample.spine && existing.char_offset == sample.char_offset)
    });
    samples.push(sample);
    samples.sort_by(|left, right| left.percentage.total_cmp(&right.percentage));
    if samples.len() > 64 {
        samples.remove(0);
    }
}

pub struct Store {
    path: PathBuf,
    state: RwLock<State>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        let state = match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => serde_json::from_slice(&bytes)
                .map_err(|error| Error::new(format!("{}: {error}", path.display())))?,
            _ => State::default(),
        };

        Ok(Self {
            path: path.to_owned(),
            state: RwLock::new(state),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn books(&self) -> Result<Vec<Book>> {
        let state = self.read();
        let mut books = state.books.clone();
        books.sort_by(|left, right| left.filename.cmp(&right.filename));

        Ok(books)
    }

    pub fn book_by_id(&self, id: i64) -> Result<Option<Book>> {
        Ok(self.read().books.iter().find(|book| book.id == id).cloned())
    }

    pub fn book_by_document(&self, document: &str) -> Result<Option<Book>> {
        if document.is_empty() {
            return Ok(None);
        }

        Ok(self
            .read()
            .books
            .iter()
            .find(|book| {
                (!book.hash_binary.is_empty() && book.hash_binary == document)
                    || (!book.hash_filename.is_empty() && book.hash_filename == document)
            })
            .cloned())
    }

    /// Inserts or replaces the book at its path, and returns its assigned id.
    pub fn upsert_book(&self, book: &Book) -> Result<i64> {
        let mut state = self.write();

        let id = match state
            .books
            .iter_mut()
            .find(|existing| existing.path == book.path)
        {
            Some(existing) => {
                let id = existing.id;
                existing.filename = book.filename.clone();
                existing.title = book.title.clone();
                existing.authors = book.authors.clone();
                existing.hash_binary = book.hash_binary.clone();
                existing.hash_filename = book.hash_filename.clone();
                existing.byte_size = book.byte_size;
                existing.mtime_ms = book.mtime_ms;
                existing.spine = book.spine.clone();
                // A rebuild must not lose the catalog link, which only the download sets.
                if book.yandex_document_uuid.is_some() {
                    existing.yandex_document_uuid = book.yandex_document_uuid.clone();
                }
                if book.yandex_book_uuid.is_some() {
                    existing.yandex_book_uuid = book.yandex_book_uuid.clone();
                }
                id
            }
            None => {
                let id = state.books.iter().map(|book| book.id).max().unwrap_or(0) + 1;
                state.books.push(Book { id, ..book.clone() });
                id
            }
        };

        self.persist(&state)?;

        Ok(id)
    }

    /// Every registered user name, for work that has to touch all of them.
    pub fn user_names(&self) -> Result<Vec<String>> {
        Ok(self.read().users.keys().cloned().collect())
    }

    /// The book downloaded from Yandex under this document.
    pub fn book_by_yandex_document(&self, document_uuid: &str) -> Result<Option<Book>> {
        if document_uuid.is_empty() {
            return Ok(None);
        }

        Ok(self
            .read()
            .books
            .iter()
            .find(|book| book.yandex_document_uuid.as_deref() == Some(document_uuid))
            .cloned())
    }

    pub fn remove_missing_books(&self, keep: &[String]) -> Result<()> {
        let mut state = self.write();
        state
            .books
            .retain(|book| keep.iter().any(|path| path == &book.path));
        self.persist(&state)
    }

    pub fn user_key(&self, username: &str) -> Result<Option<String>> {
        Ok(self.read().users.get(username).map(|user| user.key.clone()))
    }

    /// Returns `false` when the username is taken.
    pub fn create_user(&self, username: &str, key: &str, created_ms: i64) -> Result<bool> {
        let mut state = self.write();
        if state.users.contains_key(username) {
            return Ok(false);
        }

        state.users.insert(
            username.to_owned(),
            User {
                key: key.to_owned(),
                created_ms,
            },
        );
        self.persist(&state)?;

        Ok(true)
    }

    pub fn progress(&self, username: &str, book_key: &str) -> Result<Option<Progress>> {
        Ok(self
            .read()
            .progress
            .get(username)
            .and_then(|books| books.get(book_key))
            .cloned())
    }

    /// Reading moves forward: the furthest position wins regardless of the client's clock.
    /// Moon+ reports a stamp a year old, so a timestamp comparison alone lets the reader (whose
    /// clock is right) overwrite a much further position with a much earlier one. A deliberate
    /// step back means clearing the record.
    pub fn save_progress(&self, username: &str, progress: &Progress) -> Result<bool> {
        let mut state = self.write();
        let existing = state
            .progress
            .get(username)
            .and_then(|books| books.get(&progress.book_key));

        if let Some(existing) = existing {
            let forward = progress.percentage > existing.percentage + POSITION_EPSILON;
            let same = (progress.percentage - existing.percentage).abs() <= POSITION_EPSILON;
            // A CFI mapping can become more precise after a deploy without the percentage or the
            // Yandex `accessed_at` second changing. A newer mapping from the same device wins
            // that tie once, while the unchanged record is left alone on every later poll.
            let remapped = same
                && progress.timestamp_ms == existing.timestamp_ms
                && progress.device_id == existing.device_id
                && (progress.spine != existing.spine
                    || progress.char_offset != existing.char_offset
                    || progress.xpath != existing.xpath);
            if !forward && !(same && (progress.timestamp_ms > existing.timestamp_ms || remapped)) {
                return Ok(false);
            }
        }

        state
            .progress
            .entry(username.to_owned())
            .or_default()
            .insert(progress.book_key.clone(), progress.clone());
        self.persist(&state)?;

        Ok(true)
    }

    /// Remembers the exact `.po` line Moon+ wrote, even when the position itself loses.
    pub fn remember_moon_line(&self, username: &str, book_key: &str, line: &str) -> Result<()> {
        if line.trim().is_empty() {
            return Ok(());
        }

        let mut state = self.write();
        state
            .moon_lines
            .entry(username.to_owned())
            .or_default()
            .insert(book_key.to_owned(), line.trim().to_owned());

        self.persist(&state)
    }

    /// The last `.po` line Moon+ itself wrote for this book.
    pub fn moon_line(&self, username: &str, book_key: &str) -> Option<String> {
        self.read()
            .moon_lines
            .get(username)
            .and_then(|books| books.get(book_key))
            .cloned()
    }

    /// Records a Moon+ position sample even when the position itself loses the timestamp race.
    pub fn upsert_moon_sample(
        &self,
        username: &str,
        book_key: &str,
        sample: &MoonSample,
    ) -> Result<()> {
        let mut state = self.write();
        let samples = state
            .samples
            .entry(username.to_owned())
            .or_default()
            .entry(book_key.to_owned())
            .or_default();

        remember(samples, sample.clone());
        samples.sort_by(|left, right| left.percentage.total_cmp(&right.percentage));
        if samples.len() > SAMPLE_LIMIT {
            samples.remove(0);
        }

        self.persist(&state)
    }

    /// The Moon+ samples known for a book, plus any still sitting in an older position record.
    pub fn moon_samples(&self, username: &str, book_key: &str) -> Vec<MoonSample> {
        let state = self.read();
        let mut samples = state
            .samples
            .get(username)
            .and_then(|books| books.get(book_key))
            .cloned()
            .unwrap_or_default();

        if let Some(legacy) = state
            .progress
            .get(username)
            .and_then(|books| books.get(book_key))
        {
            for sample in &legacy.moon_samples {
                remember(&mut samples, sample.clone());
            }
            samples.sort_by(|left, right| left.percentage.total_cmp(&right.percentage));
        }

        samples
    }

    /// Moves progress recorded before the book was indexed onto the book's own key.
    ///
    /// A reader can sync a document the server doesn't know yet (its EPUB isn't in the books
    /// directory). Those records live under `doc:<hash>`, and Moon+ ones under `po:<filename>.po`.
    /// Once the book is indexed they belong to `book:<id>`, otherwise the same book keeps two
    /// diverging positions.
    pub fn adopt_records(
        &self,
        book_id: i64,
        filename: &str,
        hash_filename: &str,
        hash_binary: &str,
    ) -> Result<usize> {
        let mut state = self.write();
        let target = format!("book:{book_id}");
        let po_key = format!("po:{filename}.po");
        let mut adopted = 0;

        for records in state.progress.values_mut() {
            let candidates: Vec<String> = records
                .keys()
                .filter(|key| {
                    key.as_str() == po_key
                        || key
                            .strip_prefix("doc:")
                            .is_some_and(|hash| hash == hash_filename || hash == hash_binary)
                })
                .cloned()
                .collect();

            for key in candidates {
                let Some(incoming) = records.remove(&key) else {
                    continue;
                };
                adopted += 1;

                match records.get_mut(&target) {
                    Some(existing) => merge(existing, incoming),
                    None => {
                        records.insert(target.clone(), incoming);
                    }
                }
            }
        }

        if adopted > 0 {
            self.persist(&state)?;
        }

        Ok(adopted)
    }

    /// Every `po:` record, so ones whose name now resolves to an indexed book can be adopted.
    pub fn po_records(&self) -> Result<Vec<(String, String)>> {
        let state = self.read();
        let mut records = Vec::new();

        for (username, entries) in &state.progress {
            for key in entries.keys() {
                if key.starts_with("po:") {
                    records.push((username.clone(), key.clone()));
                }
            }
        }

        Ok(records)
    }

    /// Moves one record onto another key, merging positions instead of overwriting blindly.
    pub fn merge_record(&self, username: &str, from: &str, to: &str) -> Result<bool> {
        let mut state = self.write();
        let Some(entries) = state.progress.get_mut(username) else {
            return Ok(false);
        };
        let Some(incoming) = entries.remove(from) else {
            return Ok(false);
        };

        match entries.get_mut(to) {
            Some(existing) => merge(existing, incoming),
            None => {
                entries.insert(to.to_owned(), incoming);
            }
        }
        self.persist(&state)?;

        Ok(true)
    }

    /// Drops the given records; a reset has to take every alias with it, or the position comes
    /// straight back on the next request from a `.po` name or a content hash.
    pub fn forget_progress(&self, username: &str, keys: &[String]) -> Result<usize> {
        let mut state = self.write();
        let Some(entries) = state.progress.get_mut(username) else {
            return Ok(0);
        };

        let removed = keys
            .iter()
            .filter(|key| entries.remove(*key).is_some())
            .count();
        if removed > 0 {
            self.persist(&state)?;
        }

        Ok(removed)
    }

    /// Forgets every position the user has, which is what a fresh start means.
    pub fn clear_progress(&self, username: &str) -> Result<usize> {
        let mut state = self.write();
        let Some(entries) = state.progress.get_mut(username) else {
            return Ok(0);
        };

        let removed = entries.len();
        entries.clear();
        if removed > 0 {
            self.persist(&state)?;
        }

        Ok(removed)
    }

    fn persist(&self, state: &State) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(state)?;
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, bytes)?;
        std::fs::rename(&temporary, &self.path)?;

        Ok(())
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, State> {
        self.state
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.state
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
