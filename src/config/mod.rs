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

/// The Yandex Books library this server mirrors into an OPDS catalog.
///
/// Positions travel one way for now: Yandex is read, never written. Writing needs a CSRF token
/// that the web session issues per page, which a headless client cannot mint.
#[derive(Clone, Debug, Section)]
pub struct Yandex {
    /// A `Cookie` header copied from a signed-in `books.yandex.ru` session.
    #[env("YANDEX_COOKIE", default = "")]
    pub cookie: String,

    /// The public user id in the library URL, e.g. `1234567890`.
    #[env("YANDEX_USER", default = "")]
    pub user: String,

    /// The API the site itself talks to through its proxy.
    #[env("YANDEX_BASE", default = "https://books.yandex.ru/p/api/v5")]
    pub base: String,

    /// Who owns the mirrored positions: a registered sync user.
    #[env("YANDEX_OWNER", default = "korsynk")]
    pub owner: String,

    /// Per-user sessions, written by `POST /yandex/session`.
    #[env("YANDEX_SESSIONS", default = "storage/yandex_sessions.json")]
    pub sessions_file: String,

    /// Seconds to wait between catalog pulls while clients are syncing.
    #[env("YANDEX_SYNC_INTERVAL", default = "60")]
    pub interval: String,

    #[env("YANDEX_SYNC", default = "true")]
    pub enabled: String,

    /// The address clients see, used to build absolute OPDS links behind a reverse proxy.
    #[env("APP_URL", default = "")]
    pub public_url: String,
}

impl Yandex {
    pub fn is_enabled(&self) -> bool {
        !matches!(self.enabled.as_str(), "false" | "0" | "no")
            && !self.cookie.trim().is_empty()
            && !self.user.trim().is_empty()
    }

    pub fn interval_seconds(&self) -> u64 {
        self.interval.parse().unwrap_or(60)
    }
}

/// What the reader's own web UI does to an EPUB before it lands on the SD card: images are
/// shrunk to the screen and desaturated, because the panel is 8-bit grey and a 3000-pixel photo
/// only slows the page turn.
#[derive(Clone, Debug, Section)]
pub struct Optimize {
    #[env("OPTIMIZE_IMAGES", default = "true")]
    pub enabled: String,

    #[env("OPTIMIZE_MAX_WIDTH", default = "480")]
    pub max_width: String,

    #[env("OPTIMIZE_MAX_HEIGHT", default = "800")]
    pub max_height: String,

    #[env("OPTIMIZE_JPEG_QUALITY", default = "85")]
    pub quality: String,

    #[env("OPTIMIZE_GRAYSCALE", default = "true")]
    pub grayscale: String,
}

impl Optimize {
    pub fn options(&self) -> crate::services::optimizer::Options {
        crate::services::optimizer::Options {
            max_width: self.max_width.parse().unwrap_or(480).max(1),
            max_height: self.max_height.parse().unwrap_or(800).max(1),
            quality: self.quality.parse().unwrap_or(85).clamp(1, 100),
            grayscale: !matches!(self.grayscale.as_str(), "false" | "0" | "no"),
            enabled: !matches!(self.enabled.as_str(), "false" | "0" | "no"),
        }
    }
}
