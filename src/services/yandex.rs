//! A read-only client for the Yandex Books library.
//!
//! The site itself talks to Bookmate's API through its own proxy (`/p/api/v5/…`), authorised by
//! the ordinary Yandex session cookie. That is the only surface that answers with a user's
//! library, so it is what this client speaks.
//!
//! Positions arrive as an EPUB CFI — an address inside one particular byte stream. The catalog
//! entry names that stream (`document_uuid`), and the same endpoint serves it, so a file
//! downloaded here can have its CFI mapped exactly. Until that mapping exists, the percentage is
//! used, which lands in the right stretch of text but not the right paragraph.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::config;
use crate::services::library::Library;
use crate::services::store::{Error, Result};
use crate::services::yandex_session::{Session, SessionStore};

#[derive(Debug, Clone, Deserialize)]
pub struct CatalogBook {
    pub uuid: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub authors_objects: Vec<Author>,
    #[serde(default)]
    pub cover: Option<Cover>,
    #[serde(default)]
    pub annotation: String,
    #[serde(default)]
    pub language: String,
    #[serde(default)]
    pub source_type: String,
    /// Reading order inside a serial.
    #[serde(default)]
    pub position: Option<i64>,
    #[serde(default)]
    pub episodes_count: Option<i64>,
    #[serde(default)]
    pub library_card: Option<LibraryCard>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Author {
    #[serde(default)]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Cover {
    #[serde(default)]
    pub large: Option<String>,
    #[serde(default)]
    pub small: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LibraryCard {
    #[serde(default)]
    pub document_uuid: Option<String>,
    /// Yandex reports whole percentages, so this is 0..100.
    #[serde(default)]
    pub progress: Option<f64>,
    #[serde(default)]
    pub cfi: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub accessed_at: Option<i64>,
    /// For a serial, this carries the document of the chapter being read: `d=<uuid>&i=…`.
    #[serde(default)]
    pub fragment: Option<String>,
}

impl CatalogBook {
    pub fn author_line(&self) -> String {
        self.authors_objects
            .iter()
            .map(|author| author.name.trim())
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub fn document(&self) -> Option<&str> {
        self.library_card
            .as_ref()
            .and_then(|card| card.document_uuid.as_deref())
            .filter(|document| !document.is_empty())
    }

    /// A serial is published chapter by chapter, so there is no single file to download.
    pub fn is_serial(&self) -> bool {
        self.source_type.eq_ignore_ascii_case("serial") || self.episodes_count.unwrap_or(0) > 1
    }

    /// The document to use when nobody named one: a serial keeps the current chapter's id in its
    /// `fragment` (`d=<uuid>&i=<chapter>:<percent>`), which is enough to place its position.
    pub fn current_document(&self) -> Option<&str> {
        if let Some(document) = self.document() {
            return Some(document);
        }

        let fragment = self.library_card.as_ref()?.fragment.as_deref()?;

        fragment
            .split('&')
            .find_map(|part| part.strip_prefix("d="))
            .map(str::trim)
            .filter(|document| !document.is_empty())
    }

    pub fn cover_url(&self) -> Option<&str> {
        self.cover.as_ref().and_then(|cover| {
            cover
                .large
                .as_deref()
                .or(cover.small.as_deref())
                .filter(|url| !url.is_empty())
        })
    }

    pub fn percentage(&self) -> f64 {
        self.library_card
            .as_ref()
            .and_then(|card| card.progress)
            .map_or(0.0, |progress| (progress / 100.0).clamp(0.0, 1.0))
    }
}

/// Chapter lists, keyed by user and book.
type EpisodesCache = HashMap<(String, String), (Vec<CatalogBook>, Instant)>;

/// Two forced pulls this close are one request as far as Yandex is concerned.
const FORCED_SYNC_MIN_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Default, Clone, Copy)]
pub struct SyncReport {
    pub books: usize,
    pub applied: usize,
}

#[derive(Default, Clone)]
struct Cache {
    books: Vec<CatalogBook>,
    fetched: Option<Instant>,
}

pub struct Yandex {
    http: reqwest::Client,
    api: String,
    sessions: SessionStore,
    /// The session from the environment, so an existing single-account install keeps working
    /// until its owner saves a cookie through the endpoint.
    fallback: Option<Session>,
    fallback_owner: String,
    interval: Duration,
    public_url: String,
    /// One catalog per user: people point KorSynk at their own libraries.
    caches: Mutex<HashMap<String, Cache>>,
    /// When the catalog was last pulled on a reader's request, per user, so a burst of lookups
    /// (the reader asks once per document hash) does not hit Yandex twice.
    last_forced: Mutex<HashMap<String, Instant>>,
    /// Chapter lists of serials, keyed by user and book, fetched only when one is browsed.
    episodes: Mutex<EpisodesCache>,
}

impl Yandex {
    /// Always builds, so the catalog routes exist and can answer "not configured" honestly.
    pub fn from_config(config: &config::Yandex) -> Self {
        let http = reqwest::Client::builder()
            .user_agent(concat!("korsynk/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(30))
            .build()
            .unwrap_or_default();

        let sessions = SessionStore::open(std::path::Path::new(&config.sessions_file))
            .unwrap_or_else(|error| {
                tracing::error!(%error, "Could not read the Yandex sessions; starting empty");
                SessionStore::open(std::path::Path::new("/dev/null"))
                    .expect("an empty session store is always readable")
            });

        let fallback = config
            .is_enabled()
            .then(|| Session::new(config.user.trim(), config.cookie.trim(), String::new()));

        Self {
            http,
            api: config.base.trim_end_matches('/').to_owned(),
            sessions,
            fallback,
            fallback_owner: config.owner.trim().to_owned(),
            interval: Duration::from_secs(config.interval_seconds()),
            public_url: config.public_url.trim_end_matches('/').to_owned(),
            caches: Mutex::new(HashMap::new()),
            last_forced: Mutex::new(HashMap::new()),
            episodes: Mutex::new(HashMap::new()),
        }
    }

    /// The session belonging to a sync user: theirs if saved, else the one from the environment.
    pub fn session(&self, user: &str) -> Option<Session> {
        self.sessions.get(user).or_else(|| {
            self.fallback
                .clone()
                .filter(|_| user == self.fallback_owner)
        })
    }

    /// Whether anything can be served at all.
    pub fn enabled(&self) -> bool {
        self.fallback.is_some() || !self.sessions.users().is_empty()
    }

    pub fn enabled_for(&self, user: &str) -> bool {
        self.session(user).is_some()
    }

    /// The address clients see, for absolute links in the feed.
    pub fn public_url(&self) -> &str {
        &self.public_url
    }

    pub fn sessions(&self) -> &SessionStore {
        &self.sessions
    }

    /// Checks a pasted cookie against the account before it is stored for good.
    pub async fn validate(&self, public_id: &str, cookie: &str) -> Result<Session> {
        let url = format!("{}/users/{}/books?lang=ru", self.api, public_id.trim());
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::COOKIE, cookie.trim())
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|error| Error::new(format!("Yandex Books is unreachable: {error}")))?;

        let status = response.status();
        if !status.is_success() {
            return Err(Error::new(format!(
                "Yandex Books answered {status}: the cookie or the public id is wrong"
            )));
        }

        let payload: BooksPayload = response
            .json()
            .await
            .map_err(|error| Error::new(format!("Yandex Books sent an unexpected answer: {error}")))?;

        if payload.books.is_empty() {
            return Err(Error::new(
                "The cookie works, but that account has no books to show",
            ));
        }

        tracing::info!(public_id, books = payload.books.len(), "Yandex session validated");

        Ok(Session::new(public_id, cookie, String::new()))
    }

    /// The library of one user, refreshed when its cache is older than the interval.
    pub async fn catalog(&self, user: &str, force: bool) -> Result<Vec<CatalogBook>> {
        let Some(session) = self.session(user) else {
            return Err(Error::new("No Yandex Books session for this user"));
        };

        if !force {
            let cached = self
                .caches
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .get(user)
                .cloned();

            if let Some(cache) = cached
                && !cache.books.is_empty()
                && cache.fetched.is_some_and(|at| at.elapsed() < self.interval)
            {
                return Ok(cache.books);
            }
        }

        self.refresh(user, &session).await
    }

    async fn refresh(&self, user: &str, session: &Session) -> Result<Vec<CatalogBook>> {
        let url = format!("{}/users/{}/books?lang=ru", self.api, session.public_id.trim());
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::COOKIE, session.cookie_header())
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|error| Error::new(format!("Yandex Books is unreachable: {error}")))?;

        let status = response.status();
        if !status.is_success() {
            return Err(Error::new(format!(
                "Yandex Books answered {status}; the session cookie has probably expired"
            )));
        }

        let payload: BooksPayload = response
            .json()
            .await
            .map_err(|error| Error::new(format!("Yandex Books sent an unexpected catalog: {error}")))?;

        let mut sorted = payload.books;
        sorted.sort_by(|left, right| left.title.cmp(&right.title));

        self.caches
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                user.to_owned(),
                Cache {
                    books: sorted.clone(),
                    fetched: Some(Instant::now()),
                },
            );

        Ok(sorted)
    }

    /// The chapters of a serial, in reading order.
    pub async fn episodes(&self, user: &str, book_uuid: &str) -> Result<Vec<CatalogBook>> {
        let cache_key = (user.to_owned(), book_uuid.to_owned());

        if let Some((cached, at)) = self
            .episodes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(&cache_key)
            .cloned()
            && at.elapsed() < self.interval
        {
            return Ok(cached);
        }

        let session = self
            .session(user)
            .ok_or_else(|| Error::new("No Yandex Books session for this user"))?;
        let url = format!("{}/books/{}/episodes?lang=ru", self.api, book_uuid);
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::COOKIE, session.cookie_header())
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|error| Error::new(format!("Yandex Books is unreachable: {error}")))?;

        let status = response.status();
        if !status.is_success() {
            return Err(Error::new(format!(
                "Yandex Books answered {status} for the chapter list"
            )));
        }

        let payload: EpisodesPayload = response
            .json()
            .await
            .map_err(|error| Error::new(format!("Yandex Books sent an unexpected chapter list: {error}")))?;

        let mut episodes = payload.episodes;
        episodes.sort_by_key(|episode| episode.position.unwrap_or(i64::MAX));

        self.episodes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(cache_key, (episodes.clone(), Instant::now()));

        Ok(episodes)
    }

    /// The entry that owns a document, whichever shelf it came from.
    pub async fn find_by_document(
        &self,
        user: &str,
        document: &str,
    ) -> Option<(CatalogBook, Option<String>)> {
        let catalog = self.catalog(user, false).await.ok()?;

        if let Some(book) = catalog
            .iter()
            .find(|book| book.document() == Some(document))
            .cloned()
        {
            return Some((book, None));
        }

        for series in catalog.iter().filter(|book| book.is_serial()) {
            let episodes = self.episodes(user, &series.uuid).await.ok()?;
            if let Some(episode) = episodes
                .iter()
                .find(|episode| episode.current_document() == Some(document))
                .cloned()
            {
                return Some((episode, Some(series.title.clone())));
            }
        }

        None
    }

    /// The EPUB bytes of a catalog entry, plus the type the server reported.
    pub async fn content(&self, user: &str, document: &str) -> Result<(Vec<u8>, String)> {
        let session = self
            .session(user)
            .ok_or_else(|| Error::new("No Yandex Books session for this user"))?;
        let url = format!("{}/documents/{}/content?lang=ru", self.api, document);
        let response = self
            .http
            .get(&url)
            .header(reqwest::header::COOKIE, session.cookie_header())
            .send()
            .await
            .map_err(|error| Error::new(format!("Yandex Books is unreachable: {error}")))?;

        let status = response.status();
        if status.as_u16() == 403 || status.as_u16() == 404 {
            return Err(Error::new(format!(
                "Yandex Books will not serve this book ({status}); it may be gone or subscription-only"
            )));
        }
        if !status.is_success() {
            return Err(Error::new(format!("Yandex Books answered {status} for the file")));
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("application/epub+zip")
            .to_owned();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| Error::new(format!("Could not read the book: {error}")))?
            .to_vec();

        Ok((bytes, content_type))
    }

    /// Cover art, which the API links on a public asset host.
    pub async fn cover(&self, url: &str) -> Result<(Vec<u8>, String)> {
        let response = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|error| Error::new(format!("Cover is unreachable: {error}")))?;

        if !response.status().is_success() {
            return Err(Error::new(format!("Cover answered {}", response.status())));
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("image/jpeg")
            .to_owned();
        let bytes = response
            .bytes()
            .await
            .map_err(|error| Error::new(format!("Could not read the cover: {error}")))?
            .to_vec();

        Ok((bytes, content_type))
    }

    /// Copies every position the user's library holds onto their sync record.
    pub async fn sync_positions(&self, user: &str, library: &Library) -> Result<SyncReport> {
        self.sync_positions_with(user, library, false).await
    }

    /// The same, but always asking Yandex first: a reader that is about to receive a position
    /// should see the one the account has right now, not whatever the cache holds.
    ///
    /// Returns an empty report when a pull happened moments ago, so the reader's second lookup
    /// (it asks once per document hash) does not cost another round trip.
    pub async fn sync_positions_forced(&self, user: &str, library: &Library) -> Result<SyncReport> {
        if !self.enabled_for(user) {
            return Ok(SyncReport::default());
        }

        {
            let mut last = self
                .last_forced
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if last
                .get(user)
                .is_some_and(|at| at.elapsed() < FORCED_SYNC_MIN_INTERVAL)
            {
                return Ok(SyncReport::default());
            }
            last.insert(user.to_owned(), Instant::now());
        }

        self.sync_positions_with(user, library, true).await
    }

    async fn sync_positions_with(
        &self,
        user: &str,
        library: &Library,
        force: bool,
    ) -> Result<SyncReport> {
        let books = self.catalog(user, force).await?;
        let mut report = SyncReport {
            books: books.len(),
            applied: 0,
        };

        for book in &books {
            let Some(card) = &book.library_card else {
                continue;
            };
            let Some(document) = book.current_document() else {
                continue;
            };
            if card.progress.is_none() {
                continue;
            }

            let timestamp_ms = card.accessed_at.unwrap_or(0).saturating_mul(1_000);
            let applied = library
                .apply_yandex_position(
                    user,
                    document,
                    book.percentage(),
                    card.cfi.clone(),
                    timestamp_ms,
                )
                .map_err(|error| Error::new(error.to_string()))?;
            if applied {
                report.applied += 1;
            }
        }

        Ok(report)
    }
}

#[derive(Deserialize)]
struct EpisodesPayload {
    #[serde(default)]
    episodes: Vec<CatalogBook>,
}

#[derive(Deserialize)]
struct BooksPayload {
    #[serde(default)]
    books: Vec<CatalogBook>,
}
