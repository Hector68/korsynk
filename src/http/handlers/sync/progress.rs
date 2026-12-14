//! `GET /syncs/progress/{document}` and `PUT /syncs/progress`.

use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::prelude::*;
use serde_json::json;

use crate::http::handlers::sync::{authenticate, users::now_ms};
use crate::services::library::Library;
use crate::services::yandex::Yandex;

#[laravel::input]
#[derive(Default)]
pub struct ResetRequest {
    #[serde(default)]
    pub document: Option<String>,
    #[serde(default)]
    pub all: bool,
}

#[laravel::input]
pub struct ProgressUpload {
    pub document: String,
    #[serde(default)]
    pub progress: String,
    #[serde(default)]
    pub percentage: f64,
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub device_id: String,
}

pub async fn show(
    library: Inject<Library>,
    yandex: Inject<Yandex>,
    Params(document): Params<String>,
    request: Request,
) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    // A reader asking for a position should get the one the account has now. This is the only
    // moment the server learns that something was read in Yandex Books since the last pull.
    if yandex.enabled_for(&username)
        && let Err(error) = yandex.sync_positions_forced(&username, &library).await
    {
        tracing::warn!(%error, "Yandex Books could not be refreshed before answering");
    }

    let (book_key, book) = match library.book_key(&document) {
        Ok(resolved) => resolved,
        Err(error) => return server_error(error),
    };

    match library.progress(&username, &book_key) {
        Ok(Some(progress)) => {
            // A position recorded by Moon+ has no XPath of its own. Without one the reader can
            // only scale by percentage, so derive an XPath from the indexed book when possible.
            let xpath = if progress.xpath.is_empty() {
                match book.as_ref() {
                    Some(book) => library
                        .xpath_for_percentage(book, progress.percentage)
                        .unwrap_or_default(),
                    None => String::new(),
                }
            } else {
                progress.xpath.clone()
            };

            Json(json!({
                "document": document,
                "progress": xpath,
                "percentage": progress.percentage,
                "device": progress.device,
                "device_id": progress.device_id,
                "timestamp": progress.timestamp_ms / 1_000,
            }))
            .into_response()
        }
        // An unknown document is "no progress", not "progress at 0%". The reference server
        // answers `{}` with 200, but then a client that looks a book up under two hashes (filename
        // and content) reads a phantom 0% for the one it hasn't stored and compares against it.
        // The reader maps 404 to `NOT_FOUND` and falls back to the other hash cleanly.
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({}))).into_response(),
        Err(error) => server_error(error),
    }
}

/// `POST /syncs/progress/reset` — forgets a stored position so the devices start again from
/// wherever they are. The state lives in the server's memory, so a fresh start can't be done by
/// deleting `storage/sync_state.json`: the next write puts the old position straight back.
pub async fn reset(library: Inject<Library>, request: Request) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    let input = request.json::<ResetRequest>().unwrap_or_default();

    if input.all {
        return match library.clear_progress(&username) {
            Ok(removed) => Json(json!({ "removed": removed })).into_response(),
            Err(error) => server_error(error),
        };
    }

    let document = input.document.unwrap_or_default();
    let document = document.trim();
    if document.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "Send a document, or \"all\": true." })),
        )
            .into_response();
    }

    let (book_key, book) = match library.book_key(document) {
        Ok(resolved) => resolved,
        Err(error) => return server_error(error),
    };

    match library.reset_progress(&username, &book_key, book.as_ref()) {
        Ok(removed) => Json(json!({ "document": document, "removed": removed })).into_response(),
        Err(error) => server_error(error),
    }
}

pub async fn update(library: Inject<Library>, request: Request) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    let Ok(input) = request.json::<ProgressUpload>() else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "A document and a progress XPath are required." })),
        )
            .into_response();
    };

    if input.document.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "A document is required." })),
        )
            .into_response();
    }

    tracing::info!(
        document = input.document.trim(),
        xpath = input.progress,
        percentage = input.percentage,
        device = input.device,
        "Reader uploaded a position"
    );

    let timestamp_ms = now_ms();
    let outcome = library.record_upload(
        &username,
        crate::services::library::Upload {
            document: input.document.trim(),
            xpath: &input.progress,
            percentage: input.percentage,
            device: &input.device,
            device_id: &input.device_id,
            timestamp_ms,
        },
    );

    match outcome {
        Ok(progress) => {
            tracing::info!(
                book = %progress.book_key,
                spine = progress.spine,
                offset = progress.char_offset,
                percentage = progress.percentage,
                "Reader position recorded"
            );

            Json(json!({
                "document": input.document,
                "timestamp": timestamp_ms / 1_000,
            }))
            .into_response()
        }
        Err(error) => server_error(error),
    }
}

fn server_error(error: laravel::Error) -> Response {
    tracing::error!(%error, "KOReader sync failed");

    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "message": "Sync failed" })),
    )
        .into_response()
}
