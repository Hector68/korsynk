//! KOReader progress-sync authentication.
//!
//! Readers send `x-auth-user` and `x-auth-key`, where the key is the MD5 of the password (the
//! plain password never travels). Some clients only send HTTP Basic, so that is accepted too.
//!
//! `POST /users/create` answers `402 Payment Required` for a taken username because that is the
//! status the reference server uses and the reader maps it to `USER_EXISTS`.

use laravel::http::{IntoResponse, Json, Request, Response, StatusCode};
use serde_json::json;

use crate::services::library::Library;
use crate::support::document_id;

pub mod progress;
pub mod users;

pub fn authenticate(request: &Request, library: &Library) -> Result<String, Response> {
    if let (Some(username), Some(key)) =
        (request.header("x-auth-user"), request.header("x-auth-key"))
    {
        return match library.user_key(username) {
            Ok(Some(stored)) if stored.eq_ignore_ascii_case(key.trim()) => Ok(username.to_owned()),
            _ => Err(unauthorized()),
        };
    }

    // Basic carries the password in the clear, so it is checked here: a reader that stores the
    // MD5 key as its password and one that stores the password itself are both accepted.
    if let Some((username, password)) = basic_credentials(request)
        && let Ok(Some(stored)) = library.user_key(&username)
        && (key_for(&password).eq_ignore_ascii_case(&stored)
            || password.eq_ignore_ascii_case(&stored))
    {
        return Ok(username);
    }

    Err(unauthorized())
}

fn basic_credentials(request: &Request) -> Option<(String, String)> {
    let header = request.header("authorization")?;
    let encoded = header
        .strip_prefix("Basic ")
        .or_else(|| header.strip_prefix("basic "))?;
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (username, password) = decoded.split_once(':')?;

    Some((username.to_owned(), password.to_owned()))
}

/// The key a reader must present for `password`, so `/users/auth` can be checked by hand.
pub fn key_for(password: &str) -> String {
    document_id::filename_md5(password)
}

pub fn unauthorized() -> Response {
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "message": "Unauthorized" })),
    )
        .into_response();
    response.headers_mut().insert(
        laravel::http::header::WWW_AUTHENTICATE,
        laravel::http::HeaderValue::from_static("Basic realm=\"KorSynk\""),
    );

    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derives_the_key_a_reader_must_store() {
        assert_eq!(key_for("secret"), "5ebe2294ecd0e0f08eab7690d2a6ee69");
    }

    #[test]
    fn challenges_with_basic_auth() {
        assert_eq!(unauthorized().status(), StatusCode::UNAUTHORIZED);
    }
}
