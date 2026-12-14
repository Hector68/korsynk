//! Managing the Yandex Books session of the calling user.

use laravel::prelude::*;

use crate::http::handlers::yandex;

pub fn routes(route: &mut Router) {
    route.get("/yandex/session", yandex::show);
    route.post("/yandex/session", yandex::store);
    route.delete("/yandex/session", yandex::destroy);
}
