//! The KOReader progress-sync API, as the CrossPoint reader implements it.

use laravel::prelude::*;

use crate::http::handlers::sync::{progress, users};

pub fn routes(route: &mut Router) {
    route.get("/", health);
    route.get("/health", health);

    // `POST /users/create` answers `402` when the username is taken, which is what the reader
    // expects for `USER_EXISTS`.
    route.post("/users/create", users::store);
    route.get("/users/auth", users::show);
    route.get("/users/key", users::key);

    // The reader sends `?position_kinds=locator,percentage`; the handler ignores the query.
    route.get("/syncs/progress/{document}", progress::show);
    route.put("/syncs/progress", progress::update);
    route.post("/syncs/progress/reset", progress::reset);
}

async fn health() -> &'static str {
    "korsynk"
}
