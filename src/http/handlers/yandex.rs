//! `GET`, `POST` and `DELETE /yandex/session`: the Yandex Books cookie of the calling user.
//!
//! The cookie is a bearer credential, so it is never echoed back — only its owner and age are.
//! Saving validates it against the account first, so a typo is caught here and not hours later
//! when the reader asks for a position.

use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::prelude::*;
use serde_json::json;

use crate::http::handlers::sync::authenticate;
use crate::services::library::Library;
use crate::services::yandex::Yandex;

#[laravel::input]
#[derive(Default)]
pub struct NewSession {
    pub cookie: Option<String>,
    pub public_id: Option<String>,
    pub login: Option<String>,
}

pub async fn show(library: Inject<Library>, yandex: Inject<Yandex>, request: Request) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    let session = yandex.session(&username);
    let source = if yandex.sessions().get(&username).is_some() {
        "file"
    } else if session.is_some() {
        "environment"
    } else {
        "none"
    };

    Json(json!({
        "configured": session.is_some(),
        "source": source,
        "public_id": session.as_ref().map(|session| session.public_id.clone()),
        "login": session
            .as_ref()
            .map(|session| session.login.clone())
            .filter(|login| !login.is_empty()),
        "saved_at": session.as_ref().map(|session| session.saved_at),
    }))
    .into_response()
}

pub async fn store(library: Inject<Library>, yandex: Inject<Yandex>, request: Request) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    let input = match request.json::<NewSession>() {
        Ok(input) => input,
        Err(_) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "message": "Send {\"cookie\": \"…\", \"public_id\": \"…\"}." })),
            )
                .into_response();
        }
    };

    let cookie = input.cookie.unwrap_or_default().trim().to_owned();
    let public_id = input.public_id.unwrap_or_default().trim().to_owned();

    if cookie.is_empty() || public_id.is_empty() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "message": "Both \"cookie\" and \"public_id\" are required." })),
        )
            .into_response();
    }

    match yandex.validate(&public_id, &cookie).await {
        Ok(mut session) => {
            session.login = input.login.unwrap_or_default().trim().to_owned();

            if let Err(error) = yandex.sessions().save(&username, session.clone()) {
                return failure(error.to_string());
            }

            tracing::info!(user = %username, public_id = %session.public_id, "Yandex session saved");

            (
                StatusCode::CREATED,
                Json(json!({
                    "configured": true,
                    "public_id": session.public_id,
                    "login": session.login,
                    "saved_at": session.saved_at,
                })),
            )
                .into_response()
        }
        Err(error) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "message": error.to_string() })),
        )
            .into_response(),
    }
}

pub async fn destroy(
    library: Inject<Library>,
    yandex: Inject<Yandex>,
    request: Request,
) -> Response {
    let username = match authenticate(&request, &library) {
        Ok(username) => username,
        Err(response) => return response,
    };

    match yandex.sessions().remove(&username) {
        Ok(removed) => {
            tracing::info!(user = %username, removed, "Yandex session removed");

            Json(json!({ "removed": removed })).into_response()
        }
        Err(error) => failure(error.to_string()),
    }
}

fn failure(message: String) -> Response {
    tracing::warn!(%message, "Yandex session request failed");

    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "message": message })),
    )
        .into_response()
}
