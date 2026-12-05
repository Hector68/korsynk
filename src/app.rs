use std::path::Path;

use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::config::Sync;
use crate::http::middleware::webdav_bridge::webdav_bridge;
use crate::routes;
use crate::services::library::Library;

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_services(|app| {
            app.singleton(async |app| {
                let config = app.config().section::<Sync>();
                let library = Library::open(&config.books_dir, Path::new(&config.state_file))?;

                if config.should_index_on_boot() {
                    let report = library.index()?;
                    tracing::info!(
                        indexed = report.indexed,
                        failed = report.failed.len(),
                        "Book index ready"
                    );
                }

                Ok(library)
            });
        })
        .with_routing(|routing, _| {
            routing.routes(routes::sync::routes);
        })
        .with_middleware(|middleware, _| {
            middleware.prepend(webdav_bridge);
        })
}
