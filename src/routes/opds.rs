//! The OPDS catalog the reader browses to get its books.

use laravel::prelude::*;

use crate::http::handlers::opds;

pub fn routes(route: &mut Router) {
    route.get("/opds", opds::root);
    route.get("/opds/books", opds::books);
    route.get("/opds/books/{offset}", opds::books_page);
    route.get("/opds/series/{uuid}", opds::series);
    route.get("/opds/cover/{document}", opds::cover);
    route.get("/opds/download/{document}", opds::download);
}
