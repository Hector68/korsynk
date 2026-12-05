//! `POST /users/create` and `GET /users/auth`.

use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use laravel::prelude::*;
use serde_json::json;

use crate::http::handlers::sync::{authenticate, key_for};
use crate::services::library::Library;

#[laravel::input]
pub struct NewUser {
    pub username: String,
    pub password: String,
}

pub async fn store(library: Inject<Library>, request: Request) -> laravel::Result<Response> {
    let input: NewUser = request.json()?;
    let username = input.username.trim();
    let key = input.password.trim().to_ascii_lowercase();

    if username.is_empty() || key.is_empty() {
        return Ok((
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({ "message": "A username and an MD5 password key are required." })),
        )
            .into_response());
    }

    if library.user_key(username)?.is_some() {
        return Ok((
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({ "message": "This username is already registered." })),
        )
            .into_response());
    }

    library.create_user(username, &key, now_ms())?;

    Ok((StatusCode::CREATED, Json(json!({ "username": username }))).into_response())
}

pub async fn show(library: Inject<Library>, request: Request) -> Response {
    match authenticate(&request, &library) {
        Ok(username) => Json(json!({ "authorized": "OK", "username": username })).into_response(),
        Err(response) => response,
    }
}

/// The MD5 key a reader has to store as its password, for the setup instructions.
pub async fn key() -> Json<serde_json::Value> {
    Json(json!({ "key": key_for("moon") }))
}

pub fn now_ms() -> i64 {
    laravel::now().timestamp().as_millisecond()
}
