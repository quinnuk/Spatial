use anyhow::Result;
use spatial_core::{Album, Library, Track};
use sqlx::{
    Row, SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};
use std::{collections::BTreeMap, path::Path, str::FromStr};

pub async fn open(data_dir: &Path) -> Result<SqlitePool> {
    tokio::fs::create_dir_all(data_dir).await?;
    let options = SqliteConnectOptions::from_str("sqlite://")?
        .filename(data_dir.join("library.sqlite"))
        .create_if_missing(true)
        .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
        .busy_timeout(std::time::Duration::from_secs(10));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_with(options)
        .await?;
    sqlx::raw_sql(
        "CREATE TABLE IF NOT EXISTS tracks (
            id TEXT PRIMARY KEY, source_path TEXT NOT NULL UNIQUE,
            file_size INTEGER NOT NULL, modified_ms INTEGER NOT NULL,
            content_hash TEXT NOT NULL, metadata TEXT NOT NULL, artwork_stamp TEXT NOT NULL DEFAULT ''
        );
        CREATE INDEX IF NOT EXISTS tracks_hash ON tracks(content_hash);
        CREATE TABLE IF NOT EXISTS library_state (
            singleton INTEGER PRIMARY KEY CHECK(singleton = 1), revision INTEGER NOT NULL
        );
        INSERT OR IGNORE INTO library_state VALUES (1, 0);
        CREATE TABLE IF NOT EXISTS remote_artwork_attempts (
            album_id TEXT PRIMARY KEY, attempted_at INTEGER NOT NULL, found INTEGER NOT NULL, artwork_id TEXT
        );
        CREATE TABLE IF NOT EXISTS artist_artwork_attempts (
            artist_key TEXT PRIMARY KEY, attempted_at INTEGER NOT NULL, found INTEGER NOT NULL, artwork_id TEXT
        );
        CREATE TABLE IF NOT EXISTS app_settings (
            key TEXT PRIMARY KEY,
            value INTEGER NOT NULL CHECK(value IN (0, 1))
        );
        CREATE TABLE IF NOT EXISTS remote_artwork_assignments (
            track_id TEXT PRIMARY KEY,
            artwork_id TEXT NOT NULL
        );
        INSERT OR IGNORE INTO app_settings (key, value)
            VALUES ('remote_artwork_provenance_migrated', 0);
        INSERT OR IGNORE INTO remote_artwork_assignments (track_id, artwork_id)
            SELECT t.id, json_extract(t.metadata, '$.artwork_id')
            FROM tracks t
            JOIN remote_artwork_attempts r
                ON r.album_id = json_extract(t.metadata, '$.album_id')
            WHERE r.found = 1
              AND r.artwork_id IS NOT NULL
              AND json_extract(t.metadata, '$.artwork_id') = r.artwork_id
              AND (SELECT value FROM app_settings
                   WHERE key = 'remote_artwork_provenance_migrated') = 0;
        UPDATE app_settings
            SET value = 1
            WHERE key = 'remote_artwork_provenance_migrated';"
    ).execute(&pool).await?;
    // Existing catalogs need one metadata refresh when tag interpretation changes.
    let columns = sqlx::query("PRAGMA table_info(tracks)")
        .fetch_all(&pool)
        .await?;
    if !columns
        .iter()
        .any(|row| row.get::<&str, _>("name") == "metadata_version")
    {
        sqlx::query("ALTER TABLE tracks ADD COLUMN metadata_version INTEGER NOT NULL DEFAULT 0")
            .execute(&pool)
            .await?;
    }
    if !columns
        .iter()
        .any(|row| row.get::<&str, _>("name") == "lyrics_stamp")
    {
        sqlx::query("ALTER TABLE tracks ADD COLUMN lyrics_stamp TEXT NOT NULL DEFAULT ''")
            .execute(&pool)
            .await?;
    }
    Ok(pool)
}

/// Load the persisted remote-artwork preference, initialising it
/// from the configuration default only when no saved preference exists.
pub async fn remote_artwork_enabled(
    pool: &SqlitePool,
    default: bool,
) -> Result<bool> {
    sqlx::query(
        "INSERT OR IGNORE INTO app_settings (key, value) VALUES ('remote_artwork', ?)"
    )
    .bind(if default { 1_i64 } else { 0_i64 })
    .execute(pool)
    .await?;

    let value: i64 = sqlx::query_scalar(
        "SELECT value FROM app_settings WHERE key = 'remote_artwork'"
    )
    .fetch_one(pool)
    .await?;

    Ok(value != 0)
}

/// Persist the remote-artwork preference.
pub async fn set_remote_artwork_enabled(
    pool: &SqlitePool,
    enabled: bool,
) -> Result<bool> {
    let mut tx = pool.begin().await?;

    sqlx::query(
        "INSERT INTO app_settings (key, value) VALUES ('remote_artwork', ?) \
         ON CONFLICT(key) DO UPDATE SET value = excluded.value"
    )
    .bind(if enabled { 1_i64 } else { 0_i64 })
    .execute(&mut *tx)
    .await?;

    let mut library_changed = false;

    if !enabled {
        // Clear only artwork assignments explicitly recorded as remote.
        // The ID must still match, so a later local replacement is preserved.
        let rows = sqlx::query(
            "SELECT t.id, t.metadata, a.artwork_id
             FROM tracks t
             JOIN remote_artwork_assignments a ON a.track_id = t.id"
        )
        .fetch_all(&mut *tx)
        .await?;

        for row in rows {
            let track_id: String = row.get("id");
            let metadata: String = row.get("metadata");
            let remote_artwork_id: String = row.get("artwork_id");

            let mut track: Track = serde_json::from_str(&metadata)?;

            if track.artwork_id.as_deref() == Some(remote_artwork_id.as_str()) {
                track.artwork_id = None;

                sqlx::query("UPDATE tracks SET metadata = ? WHERE id = ?")
                    .bind(serde_json::to_string(&track)?)
                    .bind(track_id)
                    .execute(&mut *tx)
                    .await?;

                library_changed = true;
            }
        }

        sqlx::query("DELETE FROM remote_artwork_assignments")
            .execute(&mut *tx)
            .await?;

        if library_changed {
            sqlx::query(
                "UPDATE library_state
                 SET revision = revision + 1
                 WHERE singleton = 1"
            )
            .execute(&mut *tx)
            .await?;
        }
    }

    tx.commit().await?;
    Ok(library_changed)
}

pub async fn revision(pool: &SqlitePool) -> Result<u64> {
    Ok(
        sqlx::query_scalar::<_, i64>("SELECT revision FROM library_state WHERE singleton=1")
            .fetch_one(pool)
            .await? as u64,
    )
}

pub async fn library(pool: &SqlitePool) -> Result<Library> {
    // A read transaction keeps the catalog and revision in the same snapshot.
    let mut tx = pool.begin().await?;
    let revision: i64 = sqlx::query_scalar("SELECT revision FROM library_state WHERE singleton=1")
        .fetch_one(&mut *tx)
        .await?;
    let rows = sqlx::query("SELECT metadata FROM tracks")
        .fetch_all(&mut *tx)
        .await?;
    tx.commit().await?;
    let mut tracks: Vec<Track> = rows
        .iter()
        .map(|row| serde_json::from_str(row.get::<&str, _>("metadata")))
        .collect::<Result<_, _>>()?;
    tracks.sort_by(|a, b| {
        a.album_artist
            .to_lowercase()
            .cmp(&b.album_artist.to_lowercase())
            .then(a.album.to_lowercase().cmp(&b.album.to_lowercase()))
            .then(a.disc_number.cmp(&b.disc_number))
            .then(a.track_number.cmp(&b.track_number))
            .then(a.title.cmp(&b.title))
    });
    let mut albums: BTreeMap<String, Album> = BTreeMap::new();
    for track in &tracks {
        let album = albums
            .entry(track.album_id.clone())
            .or_insert_with(|| Album {
                id: track.album_id.clone(),
                title: track.album.clone(),
                artist: track.album_artist.clone(),
                date: track.date.clone(),
                track_count: 0,
                duration: 0.,
                atmos: true,
                artwork_id: None,
            });
        album.track_count += 1;
        album.duration += track.duration;
        album.atmos &= track.atmos;
        if album.artwork_id.is_none() {
            album.artwork_id = track.artwork_id.clone();
        }
    }
    let mut albums: Vec<_> = albums.into_values().collect();
    albums.sort_by(|a, b| {
        a.artist
            .to_lowercase()
            .cmp(&b.artist.to_lowercase())
            .then(a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    Ok(Library {
        revision: revision as u64,
        albums,
        tracks,
    })
}

pub async fn track(pool: &SqlitePool, id: &str) -> Result<Option<Track>> {
    let value: Option<String> = sqlx::query_scalar("SELECT metadata FROM tracks WHERE id=?")
        .bind(id)
        .fetch_optional(pool)
        .await?;
    value
        .map(|v| serde_json::from_str(&v).map_err(Into::into))
        .transpose()
}


#[cfg(test)]
mod settings_tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn remote_artwork_setting_uses_default_and_persists_override() {
        let directory = tempdir().unwrap();
        let pool = open(directory.path()).await.unwrap();

        assert!(remote_artwork_enabled(&pool, true).await.unwrap());

        set_remote_artwork_enabled(&pool, false)
            .await
            .unwrap();

        assert!(!remote_artwork_enabled(&pool, true).await.unwrap());

        pool.close().await;

        let reopened = open(directory.path()).await.unwrap();

        assert!(!remote_artwork_enabled(&reopened, true).await.unwrap());

        reopened.close().await;
    }

    #[tokio::test]
    async fn remote_artwork_setting_honours_disabled_configuration_default() {
        let directory = tempdir().unwrap();
        let pool = open(directory.path()).await.unwrap();

        assert!(!remote_artwork_enabled(&pool, false).await.unwrap());

        pool.close().await;
    }

    #[tokio::test]
    async fn disabling_remote_artwork_clears_only_confirmed_remote_assignments() {
        let directory = tempdir().unwrap();
        let pool = open(directory.path()).await.unwrap();

        assert!(remote_artwork_enabled(&pool, true).await.unwrap());

        let artwork_dir = directory.path().join("artwork");
        std::fs::create_dir(&artwork_dir).unwrap();
        let cached_image = artwork_dir.join("remote-cover.jpg");
        std::fs::write(&cached_image, b"cached remote image").unwrap();

        let tracks = [
            Track {
                id: "remote-track".into(),
                album_id: "remote-album".into(),
                title: "Remote Track".into(),
                artist: "Artist".into(),
                album_artist: "Artist".into(),
                album: "Remote Album".into(),
                date: String::new(),
                disc_number: 1,
                track_number: 1,
                duration: 1.0,
                codec: "eac3".into(),
                profile: "test".into(),
                atmos: true,
                sample_rate: 48000,
                channels: 6,
                bitrate: 1,
                artwork_id: Some("remote-cover".into()),
            },
            Track {
                id: "local-track".into(),
                album_id: "local-album".into(),
                title: "Local Track".into(),
                artist: "Artist".into(),
                album_artist: "Artist".into(),
                album: "Local Album".into(),
                date: String::new(),
                disc_number: 1,
                track_number: 1,
                duration: 1.0,
                codec: "eac3".into(),
                profile: "test".into(),
                atmos: true,
                sample_rate: 48000,
                channels: 6,
                bitrate: 1,
                artwork_id: Some("my-local-cover".into()),
            },
            Track {
                id: "replaced-track".into(),
                album_id: "replaced-album".into(),
                title: "Replaced Track".into(),
                artist: "Artist".into(),
                album_artist: "Artist".into(),
                album: "Replaced Album".into(),
                date: String::new(),
                disc_number: 1,
                track_number: 1,
                duration: 1.0,
                codec: "eac3".into(),
                profile: "test".into(),
                atmos: true,
                sample_rate: 48000,
                channels: 6,
                bitrate: 1,
                artwork_id: Some("new-local-cover".into()),
            },
        ];

        for track in &tracks {
            sqlx::query(
                "INSERT INTO tracks (
                    id, source_path, file_size, modified_ms, content_hash,
                    metadata, artwork_stamp, metadata_version, lyrics_stamp
                ) VALUES (?, ?, 1, 1, ?, ?, '', 1, '')"
            )
            .bind(&track.id)
            .bind(format!("/virtual/{}.m4a", track.id))
            .bind(format!("hash-{}", track.id))
            .bind(serde_json::to_string(track).unwrap())
            .execute(&pool)
            .await
            .unwrap();
        }

        for (track_id, artwork_id) in [
            ("remote-track", "remote-cover"),
            ("replaced-track", "old-remote-cover"),
        ] {
            sqlx::query(
                "INSERT INTO remote_artwork_assignments (track_id, artwork_id)
                 VALUES (?, ?)"
            )
            .bind(track_id)
            .bind(artwork_id)
            .execute(&pool)
            .await
            .unwrap();
        }

        assert!(set_remote_artwork_enabled(&pool, false).await.unwrap());

        assert_eq!(
            track(&pool, "remote-track").await.unwrap().unwrap().artwork_id,
            None,
            "confirmed remote artwork should be cleared"
        );
        assert_eq!(
            track(&pool, "local-track").await.unwrap().unwrap().artwork_id.as_deref(),
            Some("my-local-cover"),
            "local artwork must remain"
        );
        assert_eq!(
            track(&pool, "replaced-track").await.unwrap().unwrap().artwork_id.as_deref(),
            Some("new-local-cover"),
            "a local replacement must not be cleared by stale provenance"
        );

        assert!(cached_image.is_file(), "cached image files must not be deleted");

        let remaining: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM remote_artwork_assignments")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(remaining, 0);

        assert_eq!(revision(&pool).await.unwrap(), 1);

        assert!(
            !set_remote_artwork_enabled(&pool, false).await.unwrap(),
            "repeating the same setting should not change the library"
        );
        assert_eq!(revision(&pool).await.unwrap(), 1);
        assert!(!remote_artwork_enabled(&pool, true).await.unwrap());

        pool.close().await;
    }

}
