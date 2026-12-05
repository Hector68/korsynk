use laravel::prelude::*;

/// WebDAV methods are dispatched by the `webdav_bridge` global middleware, so this file only
/// declares the prefix for the route table.
pub fn routes(_route: &mut Router) {}
