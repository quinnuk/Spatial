pub mod analysis;
pub mod artists;
pub mod config;
pub mod db;
pub mod http;
pub mod lyrics;
pub mod scanner;

use anyhow::Result;
use config::Config;
use sqlx::SqlitePool;
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::{Mutex, Semaphore, broadcast};

#[derive(Clone, Debug)]
pub enum LibraryScanStatus {
    Idle,
    Running,
    Complete { changed: usize },
    Failed { message: String },
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub pool: SqlitePool,
    pub media_root: Arc<PathBuf>,
    pub artwork_root: Arc<PathBuf>,
    pub events: broadcast::Sender<u64>,
    pub scan_lock: Arc<Mutex<()>>,
    pub artist_requests: Arc<Semaphore>,
    /// Bounds concurrent FFmpeg analysis work independently from artwork requests.
    pub analysis_requests: Arc<Semaphore>,
    pub remote_artwork_enabled: Arc<AtomicBool>,
    pub library_scan_status: Arc<Mutex<LibraryScanStatus>>,
}

impl AppState {
    pub async fn new(config: Config) -> Result<Self> {
        config.validate()?;
        let media_root = tokio::fs::canonicalize(&config.media_dir).await?;
        let pool = db::open(&config.data_dir).await?;
        let remote_artwork_enabled =
            db::remote_artwork_enabled(&pool, config.remote_artwork).await?;
        let artwork_root = config.data_dir.join("artwork");
        tokio::fs::create_dir_all(&artwork_root).await?;
        let artwork_root = tokio::fs::canonicalize(artwork_root).await?;
        let (events, _) = broadcast::channel(64);
        Ok(Self {
            config: Arc::new(config),
            pool,
            media_root: Arc::new(media_root),
            artwork_root: Arc::new(artwork_root),
            events,
            scan_lock: Arc::new(Mutex::new(())),
            artist_requests: Arc::new(Semaphore::new(3)),
            analysis_requests: Arc::new(Semaphore::new(1)),
            remote_artwork_enabled: Arc::new(AtomicBool::new(remote_artwork_enabled)),
            library_scan_status: Arc::new(Mutex::new(LibraryScanStatus::Idle)),
        })
    }

    pub fn remote_artwork_is_enabled(&self) -> bool {
        self.remote_artwork_enabled.load(Ordering::Acquire)
    }

    pub fn set_remote_artwork_enabled(&self, enabled: bool) {
        self.remote_artwork_enabled.store(enabled, Ordering::Release);
    }
}
