//! KorSynk — one reading-progress server for two clients.
//!
//! A CrossPoint reader speaks the KOReader progress-sync API on `/syncs/*` and `/users/*`, while
//! Moon+ Reader Pro speaks WebDAV on `/webdav/*`. Both read and write the same record per book, so
//! a position set on one device is picked up by the other.
//!
//! The book index turns either client's document identifier into a book: a KOReader document hash
//! (`md5` of the filename, or KOReader's partial `md5` of the bytes) or a Moon+ `.po` filename.
//!
//! It can run at the root of a host or under a path behind a reverse proxy: the proxy terminates
//! TLS and strips the prefix before proxying to the server, which itself speaks plain HTTP. When a
//! prefix is used, `APP_URL` has to match the public URL, because the framework rejects other hosts.

mod app;
pub mod config;
pub mod console;
pub mod http;
pub mod routes;
pub mod services;
pub mod support;

pub use app::configure;
