use laravel::config::Section;

#[derive(Clone, Debug, Section)]
pub struct Sync {
    /// Directory scanned for EPUB files.
    #[env("BOOKS_DIR", default = "books")]
    pub books_dir: String,

    /// The single file holding every user, book and progress record.
    #[env("SYNC_STATE", default = "storage/sync_state.json")]
    pub state_file: String,

    /// An optional static WebDAV account, for clients that can't send the registered reader's
    /// password. Leave `WEBDAV_USER` empty to authenticate Moon+ as a registered sync user.
    #[env("WEBDAV_USER", default = "")]
    pub webdav_user: String,

    #[env("WEBDAV_PASSWORD", default = "")]
    pub webdav_password: String,

    /// Rescan the books directory when the application boots.
    #[env("INDEX_ON_BOOT", default = "true")]
    pub index_on_boot: String,
}

impl Sync {
    pub fn should_index_on_boot(&self) -> bool {
        !matches!(self.index_on_boot.as_str(), "false" | "0" | "no")
    }
}
