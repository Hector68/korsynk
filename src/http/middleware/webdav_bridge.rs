//! WebDAV bridge.
//!
//! `PROPFIND` and `MKCOL` are not routable through the framework's router: `MethodFilter` only
//! accepts the nine standard methods, so a `PROPFIND` route compiles to an empty `MethodRouter`
//! and answers `405`. Global middleware runs before routing, so it owns the whole `/webdav`
//! prefix and dispatches every WebDAV method itself.

use laravel::http::{
    HeaderMap, HeaderValue, Next, Request, Response, StatusCode, header, middleware,
};
use laravel::prelude::*;

use crate::config::Sync;
use crate::http::handlers::webdav;
use crate::services::library::Library;
use crate::support::document_id;

#[middleware]
pub async fn webdav_bridge(
    library: Inject<Library>,
    mut request: Request,
    next: Next,
) -> laravel::Result<Response> {
    if !is_webdav(&request) {
        return Ok(next.run(request).await);
    }

    request.load_input().await?;

    let Some(username) = authenticate(&request, &library) else {
        return Ok(challenge());
    };

    Ok(webdav::dispatch(&request, &username, &library))
}

/// When the app is mounted under a prefix (a reverse proxy strips it), Moon+ no longer sends
/// `/webdav`: it mirrors the book's folder instead, so the marker is what identifies its traffic.
fn is_webdav(request: &Request) -> bool {
    let path = request.path();
    let method = request.method().as_str();

    path.starts_with("/webdav")
        || path.contains("/.Moon+/")
        || path.ends_with("/.Moon+")
        || matches!(method, "PROPFIND" | "MKCOL")
}

/// Moon+ sends the plain password over Basic auth, so the account is the same one the reader
/// registered: `md5(password)` has to equal the stored key. The plaintext is never stored.
fn authenticate(request: &Request, library: &Library) -> Option<String> {
    let header = request.header("authorization")?;
    let encoded = header
        .strip_prefix("Basic ")
        .or_else(|| header.strip_prefix("basic "))?;
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).ok()?;
    let decoded = String::from_utf8(decoded).ok()?;
    let (username, password) = decoded.split_once(':')?;

    if let Ok(Some(key)) = library.user_key(username)
        && key.eq_ignore_ascii_case(&document_id::filename_md5(password))
    {
        return Some(username.to_owned());
    }

    static_fallback(username, password)
}

/// An optional second account for clients that can't present the registered reader's password.
fn static_fallback(username: &str, password: &str) -> Option<String> {
    let configuration = laravel::config();
    let config = configuration.section::<Sync>();

    if !config.webdav_user.is_empty()
        && username == config.webdav_user
        && password == config.webdav_password
    {
        return Some(config.webdav_user.clone());
    }

    None
}

fn challenge() -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_static("Basic realm=\"KorSynk\""),
    );

    (StatusCode::UNAUTHORIZED, headers, "").into_response()
}
