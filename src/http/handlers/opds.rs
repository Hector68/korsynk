//! The OPDS catalog the reader browses: the library feed, series, covers and the download itself.
//!
//! The feed is generated from the Yandex Books library on demand, and a download is fetched once,
//! stored in the books directory and indexed — so the file the reader reads is the same byte
//! stream the Yandex CFI addresses.
//!
//! A serial has no single file: it is published chapter by chapter, so it appears as a
//! subsection that leads to its chapters, and each chapter downloads on its own.

use laravel::http::{HeaderMap, HeaderValue, IntoResponse, Request, Response, StatusCode, header};
use laravel::prelude::*;

use crate::http::handlers::sync::authenticate;
use crate::services::library::Library;
use crate::services::opds::{self, Entry, NavEntry};
use crate::services::optimizer;
use crate::services::optimizer::Options;
use crate::services::xhtml;
use crate::services::yandex::{CatalogBook, Yandex};

/// How many entries one feed carries.
const PAGE_SIZE: usize = 50;

pub async fn root(library: Inject<Library>, yandex: Inject<Yandex>, request: Request) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    let base = base_url(&yandex, &request);
    let updated = opds::rfc3339(now_seconds());
    let books = match yandex.catalog(&username, false).await {
        Ok(books) => books,
        Err(error) => return unavailable(error.to_string()),
    };

    let available = books
        .iter()
        .filter(|book| book.document().is_some() || book.is_serial())
        .count();
    tracing::info!(user = %username, available, "OPDS navigation feed");

    let feed = opds::navigation_feed(
        &format!("{base}/opds"),
        &format!("{base}/opds"),
        "KorSynk",
        &updated,
        &[NavEntry {
            title: "Мои книги".to_owned(),
            href: format!("{base}/opds/books"),
            summary: format!("Библиотека Яндекс.Книг: {available}"),
        }],
    );

    atom(feed, opds::NAVIGATION)
}

pub async fn books(library: Inject<Library>, yandex: Inject<Yandex>, request: Request) -> Response {
    page(library, yandex, request, 0).await
}

pub async fn books_page(
    library: Inject<Library>,
    yandex: Inject<Yandex>,
    Params(offset): Params<String>,
    request: Request,
) -> Response {
    page(library, yandex, request, offset.parse().unwrap_or(0)).await
}

async fn page(
    library: Inject<Library>,
    yandex: Inject<Yandex>,
    request: Request,
    offset: usize,
) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    let base = base_url(&yandex, &request);
    let updated = opds::rfc3339(now_seconds());
    let catalog = match yandex.catalog(&username, false).await {
        Ok(catalog) => catalog,
        Err(error) => return unavailable(error.to_string()),
    };

    let usable: Vec<&CatalogBook> = catalog
        .iter()
        .filter(|book| book.document().is_some() || book.is_serial())
        .collect();

    let entries: Vec<Entry> = usable
        .iter()
        .skip(offset)
        .take(PAGE_SIZE)
        .map(|book| {
            let cover = Some(format!("{base}/opds/cover/{}", book.uuid));

            Entry {
                id: format!("urn:yandex:book:{}", book.uuid),
                title: display_title(book),
                authors: book.author_line(),
                updated: opds::rfc3339(
                    book.library_card
                        .as_ref()
                        .and_then(|card| card.accessed_at)
                        .unwrap_or(0),
                ),
                language: if book.language.is_empty() {
                    "ru".to_owned()
                } else {
                    book.language.clone()
                },
                summary: summary_for(book),
                cover: cover.clone(),
                thumbnail: cover,
                acquisition: book
                    .document()
                    .map(|document| format!("{base}/opds/download/{document}")),
                subsection: book
                    .is_serial()
                    .then(|| format!("{base}/opds/series/{}", book.uuid)),
            }
        })
        .collect();

    let next = offset + PAGE_SIZE < usable.len();
    let self_url = if offset == 0 {
        format!("{base}/opds/books")
    } else {
        format!("{base}/opds/books/{offset}")
    };

    let feed = opds::acquisition_feed(
        &self_url,
        &format!("{base}/opds"),
        "Мои книги",
        &updated,
        next.then(|| format!("{base}/opds/books/{}", offset + PAGE_SIZE))
            .as_deref(),
        &entries,
    );

    atom(feed, opds::ACQUISITION)
}

/// The chapters of one serial, each downloadable on its own.
pub async fn series(
    library: Inject<Library>,
    yandex: Inject<Yandex>,
    Params(uuid): Params<String>,
    request: Request,
) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    let base = base_url(&yandex, &request);
    let updated = opds::rfc3339(now_seconds());
    let catalog = match yandex.catalog(&username, false).await {
        Ok(catalog) => catalog,
        Err(error) => return unavailable(error.to_string()),
    };
    let Some(book) = catalog.iter().find(|book| book.uuid == uuid) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let episodes = match yandex.episodes(&username, &uuid).await {
        Ok(episodes) => episodes,
        Err(error) => return unavailable(error.to_string()),
    };

    let entries: Vec<Entry> = episodes
        .iter()
        .filter_map(|episode| {
            let document = episode.current_document()?;
            let position = episode.position.unwrap_or(0);
            let cover = Some(format!("{base}/opds/cover/{}", episode.uuid));

            Some(Entry {
                id: format!("urn:yandex:book:{uuid}:{document}"),
                title: format!("{position}. {}", display_title(episode)),
                authors: book.author_line(),
                updated: opds::rfc3339(
                    episode
                        .library_card
                        .as_ref()
                        .and_then(|card| card.accessed_at)
                        .unwrap_or(0),
                ),
                language: book.language.clone(),
                summary: summary_for(episode),
                cover: cover.clone(),
                thumbnail: cover,
                acquisition: Some(format!("{base}/opds/download/{document}")),
                subsection: None,
            })
        })
        .collect();

    let feed = opds::acquisition_feed(
        &format!("{base}/opds/series/{uuid}"),
        &format!("{base}/opds/books"),
        &display_title(book),
        &updated,
        None,
        &entries,
    );

    atom(feed, opds::ACQUISITION)
}

pub async fn cover(
    library: Inject<Library>,
    yandex: Inject<Yandex>,
    Params(key): Params<String>,
    request: Request,
) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    let Some(book) = resolve(&yandex, &username, &key).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(url) = book.cover_url().map(str::to_owned) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    match yandex.cover(&url).await {
        Ok((bytes, content_type)) => {
            let mut headers = HeaderMap::new();
            if let Ok(value) = HeaderValue::from_str(&content_type) {
                headers.insert(header::CONTENT_TYPE, value);
            }
            headers.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400"),
            );

            (StatusCode::OK, headers, bytes).into_response()
        }
        Err(error) => unavailable(error.to_string()),
    }
}

pub async fn download(
    library: Inject<Library>,
    yandex: Inject<Yandex>,
    optimize: Inject<optimizer::Optimizer>,
    Params(key): Params<String>,
    request: Request,
) -> Response {
    let options = optimize.options();

    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    // The key may be a plain book's document or a serial chapter's; both resolve to one file.
    let Some((book, series)) = yandex.find_by_document(&username, &key).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let document = book.current_document().unwrap_or(key.as_str()).to_owned();

    let existing = library
        .store()
        .book_by_yandex_document(&document)
        .ok()
        .flatten()
        .and_then(|stored| {
            std::fs::read(&stored.path)
                .ok()
                .map(|bytes| (stored, bytes))
        });

    let (filename, bytes) = match existing {
        Some((stored, bytes)) => {
            let bytes = repair_in_place(&library, &stored, bytes, options);
            (stored.filename, bytes)
        }
        None => {
            match fetch_into_library(
                &library,
                &yandex,
                &username,
                &book,
                series.as_deref(),
                &document,
                options,
            )
            .await
            {
                Ok(saved) => saved,
                Err(message) => return unavailable(message),
            }
        }
    };

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/epub+zip"),
    );
    if let Ok(value) = HeaderValue::from_str(&format!(
        "attachment; filename*=UTF-8''{}",
        percent_encoding::utf8_percent_encode(&filename, percent_encoding::NON_ALPHANUMERIC)
    )) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }

    tracing::info!(book = %filename, bytes = bytes.len(), "OPDS download");

    (StatusCode::OK, headers, bytes).into_response()
}

/// Finds an entry by its own uuid or by the document it serves.
async fn resolve(yandex: &Yandex, user: &str, key: &str) -> Option<CatalogBook> {
    let catalog = yandex.catalog(user, false).await.ok()?;

    if let Some(book) = catalog
        .iter()
        .find(|book| book.uuid == key || book.document() == Some(key))
        .cloned()
    {
        return Some(book);
    }

    for serial in catalog.iter().filter(|book| book.is_serial()) {
        let Ok(episodes) = yandex.episodes(user, &serial.uuid).await else {
            continue;
        };
        if let Some(episode) = episodes
            .iter()
            .find(|episode| episode.uuid == key || episode.current_document() == Some(key))
            .cloned()
        {
            return Some(episode);
        }
    }

    None
}

async fn fetch_into_library(
    library: &Library,
    yandex: &Yandex,
    user: &str,
    book: &CatalogBook,
    series: Option<&str>,
    document: &str,
    options: &Options,
) -> Result<(String, Vec<u8>), String> {
    let (mut bytes, _) = yandex
        .content(user, document)
        .await
        .map_err(|error| error.to_string())?;

    match optimizer::prepare(&bytes, options) {
        Some(fixed) if fixed.len() != bytes.len() || xhtml::needs_repair(&bytes) => {
            tracing::info!(
                before = bytes.len(),
                after = fixed.len(),
                "Prepared the EPUB before serving it"
            );
            bytes = fixed;
        }
        _ => {}
    }

    let filename = file_name(book, series, document);
    let path = library.books_dir().join(&filename);
    std::fs::write(&path, &bytes).map_err(|error| format!("Could not store the book: {error}"))?;

    library
        .index_with_origin(&path, Some(document), Some(&book.uuid))
        .map_err(|error| error.to_string())?;

    // The catalog already holds this book's position; move it onto the file that just arrived.
    if let Err(error) = yandex.sync_positions(user, library).await {
        tracing::warn!(%error, "Could not copy the Yandex position onto the new file");
    }

    Ok((filename, bytes))
}

/// A book stored before the repair existed is fixed where it lies, once.
fn repair_in_place(
    library: &Library,
    stored: &crate::services::store::Book,
    bytes: Vec<u8>,
    options: &Options,
) -> Vec<u8> {
    if !optimizer::needs_work(&bytes) {
        return bytes;
    }
    let Some(fixed) = optimizer::prepare(&bytes, options) else {
        return bytes;
    };

    let path = std::path::Path::new(&stored.path);
    if let Err(error) = std::fs::write(path, &fixed) {
        tracing::warn!(%error, book = %stored.filename, "Could not rewrite the stored book");
        return bytes;
    }
    if let Err(error) = library.index_with_origin(
        path,
        stored.yandex_document_uuid.as_deref(),
        stored.yandex_book_uuid.as_deref(),
    ) {
        tracing::warn!(%error, book = %stored.filename, "Could not reindex the repaired book");
    }
    tracing::info!(book = %stored.filename, "Repaired a stored book");

    fixed
}

fn display_title(book: &CatalogBook) -> String {
    let title = book.title.trim();
    if title.is_empty() {
        book.uuid.clone()
    } else {
        title.to_owned()
    }
}

fn summary_for(book: &CatalogBook) -> String {
    let annotation = book.annotation.trim();
    if !annotation.is_empty() {
        return annotation.to_owned();
    }
    if book.is_serial() {
        return format!(
            "Сериал, {} глав",
            book.episodes_count.unwrap_or_default().max(0)
        );
    }

    String::new()
}

/// A filesystem-safe name that still reads well in the reader's library.
fn file_name(book: &CatalogBook, series: Option<&str>, document: &str) -> String {
    let title = display_title(book);
    let authors = book.author_line();

    let mut raw = match series {
        Some(series) => format!("{series} — {}. {title}", book.position.unwrap_or_default()),
        None => title,
    };

    if !authors.is_empty() {
        raw = format!("{raw} - {authors}");
    }

    let safe: String = raw
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || " -_().,«»'—".contains(character) {
                character
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe.trim().trim_end_matches('.').trim();
    let stem: String = if trimmed.is_empty() {
        document.to_owned()
    } else {
        trimmed.chars().take(96).collect()
    };

    format!("{stem}.epub")
}

fn base_url(yandex: &Yandex, request: &Request) -> String {
    if yandex.public_url().is_empty() {
        request.origin().trim_end_matches('/').to_owned()
    } else {
        yandex.public_url().to_owned()
    }
}

fn atom(body: String, kind: &'static str) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));

    (StatusCode::OK, headers, body).into_response()
}

fn unavailable(message: String) -> Response {
    tracing::warn!(%message, "OPDS request could not be served");

    (StatusCode::SERVICE_UNAVAILABLE, message).into_response()
}

fn now_seconds() -> i64 {
    laravel::now().timestamp().as_second()
}
