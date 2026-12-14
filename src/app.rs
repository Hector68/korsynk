use std::path::Path;

use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::config::{Optimize as OptimizeConfig, Sync, Yandex as YandexConfig};
use crate::http::middleware::webdav_bridge::webdav_bridge;
use crate::routes;
use crate::services::library::Library;
use crate::services::optimizer::Optimizer;
use crate::services::yandex::Yandex;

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

            app.singleton(async |app| {
                let config = app.config().section::<YandexConfig>();
                let yandex = Yandex::from_config(config);
                tracing::info!(enabled = yandex.enabled(), "Yandex Books catalog");

                Ok(yandex)
            });

            app.singleton(async |app| {
                let config = app.config().section::<OptimizeConfig>();
                let optimiser = Optimizer::new(config.options());
                tracing::info!(
                    enabled = config.options().enabled,
                    width = config.options().max_width,
                    quality = config.options().quality,
                    "EPUB optimiser"
                );

                Ok(optimiser)
            });
        })
        .with_routing(|routing, _| {
            routing.routes(routes::sync::routes);
            routing.routes(routes::opds::routes);
            routing.routes(routes::yandex::routes);
        })
        .with_middleware(|middleware, _| {
            middleware.prepend(webdav_bridge);
        })
}
