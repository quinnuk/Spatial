use crate::{AppState, LibraryScanStatus, db, scanner};
use axum::{
    Json, Router,
    body::Body,
    extract::{Path, Query, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;
use spatial_core::{Library, PlaybackGrant, SidecarLyrics};
use sqlx::Row;
use std::{
    convert::Infallible,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use subtle::ConstantTimeEq;
use tokio_stream::{StreamExt, wrappers::BroadcastStream};
use tower::ServiceExt;
use tower_http::services::ServeFile;

type ApiResult<T> = Result<T, ApiError>;
#[derive(Debug)]
pub struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({"error": self.1}))).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        tracing::error!(%error, "Request failed");
        Self(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Server error; see server logs".into(),
        )
    }
}
impl From<sqlx::Error> for ApiError {
    fn from(error: sqlx::Error) -> Self {
        anyhow::Error::from(error).into()
    }
}

pub fn router(state: AppState) -> Router {
    let protected = Router::new()
        .route("/api/library", get(library))
        .route("/api/events", get(events))
        .route("/api/scan", get(get_scan_status).post(start_scan))
        .route(
            "/api/settings/artwork",
            get(get_artwork_settings).put(update_artwork_settings),
        )
        .route("/api/tracks/{id}/playback", post(grant))
        .route("/api/tracks/{id}/analysis", get(audio_analysis))
        .route("/api/tracks/{id}/lyrics", get(lyrics))
        .route("/api/artwork/{id}", get(artwork))
        .route("/api/artists/artwork", get(artist_portrait))
        .route_layer(middleware::from_fn_with_state(state.clone(), authorize));
    Router::new()
        .merge(protected)
        .route("/api/stream/{id}", get(stream))
        .route(
            "/health",
            get(|| async {
                Json(serde_json::json!({"status": "ok", "version": env!("CARGO_PKG_VERSION")}))
            }),
        )
        .layer(axum::extract::DefaultBodyLimit::max(64 * 1024))
        .with_state(state)
}

async fn authorize(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");
    if !bool::from(token.as_bytes().ct_eq(state.config.api_token.as_bytes())) {
        return ApiError(StatusCode::UNAUTHORIZED, "Invalid server token".into()).into_response();
    }
    next.run(request).await
}

async fn library(State(state): State<AppState>) -> ApiResult<Json<Library>> {
    Ok(Json(db::library(&state.pool).await?))
}

async fn get_artwork_settings(
    State(state): State<AppState>,
) -> Json<serde_json::Value> {
    let remote_enabled = state.remote_artwork_is_enabled();
    Json(serde_json::json!({
        "use_my_own_artwork": !remote_enabled,
        "remote_artwork_enabled": remote_enabled
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArtworkSettingsUpdate {
    use_my_own_artwork: bool,
}

async fn update_artwork_settings(
    State(state): State<AppState>,
    Json(update): Json<ArtworkSettingsUpdate>,
) -> ApiResult<Json<serde_json::Value>> {
    // Serialize preference changes with library scans and album artwork resolution.
    let _scan_guard = state.scan_lock.lock().await;
    let previous_enabled = state.remote_artwork_is_enabled();
    let remote_enabled = !update.use_my_own_artwork;

    state.set_remote_artwork_enabled(remote_enabled);

    let library_changed =
        match db::set_remote_artwork_enabled(&state.pool, remote_enabled).await {
            Ok(changed) => changed,
            Err(error) => {
                state.set_remote_artwork_enabled(previous_enabled);
                return Err(error.into());
            }
        };

    if library_changed {
        let revision = db::revision(&state.pool).await?;
        let _ = state.events.send(revision);
    }

    Ok(Json(serde_json::json!({
        "use_my_own_artwork": update.use_my_own_artwork,
        "remote_artwork_enabled": remote_enabled
    })))
}

fn scan_status_json(status: &LibraryScanStatus) -> serde_json::Value {
    match status {
        LibraryScanStatus::Idle => serde_json::json!({"status": "idle"}),
        LibraryScanStatus::Running => serde_json::json!({"status": "scanning"}),
        LibraryScanStatus::Complete { changed } => {
            serde_json::json!({"status": "complete", "changed": changed})
        }
        LibraryScanStatus::Failed { message } => {
            serde_json::json!({"status": "failed", "message": message})
        }
    }
}

async fn get_scan_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let status = state.library_scan_status.lock().await;
    Json(scan_status_json(&status))
}

async fn start_scan(
    State(state): State<AppState>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let mut status = state.library_scan_status.lock().await;
    if matches!(&*status, &LibraryScanStatus::Running) {
        return Ok((StatusCode::ACCEPTED, Json(scan_status_json(&status))));
    }

    *status = LibraryScanStatus::Running;
    drop(status);

    let task_state = state.clone();
    tokio::spawn(async move {
        let next_status = match scanner::scan(&task_state).await {
            Ok(changed) => LibraryScanStatus::Complete { changed },
            Err(error) => {
                tracing::error!(%error, "Requested library scan failed");
                LibraryScanStatus::Failed { message: error.to_string() }
            }
        };
        *task_state.library_scan_status.lock().await = next_status;
    });

    Ok((StatusCode::ACCEPTED, Json(serde_json::json!({"status": "scanning"}))))
}

async fn lyrics(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let path: String = sqlx::query_scalar("SELECT source_path FROM tracks WHERE id=?")
        .bind(id)
        .fetch_optional(&state.pool)
        .await?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Track not found".into()))?;
    // A missing, partially copied or invalid sidecar leaves the service fallback available.
    let value: Option<SidecarLyrics> =
        match crate::lyrics::load(std::path::Path::new(&path), &state.media_root).await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(%error, "Local lyrics unavailable; client may use its fallback");
                None
            }
        };
    Ok((
        [
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Json(value),
    )
        .into_response())
}

fn event(revision: u64) -> Result<Event, Infallible> {
    Ok(Event::default()
        .event("library-changed")
        .id(revision.to_string())
        .data(revision.to_string()))
}

async fn events(State(state): State<AppState>) -> ApiResult<impl IntoResponse> {
    let receiver = state.events.subscribe();
    let revision = db::revision(&state.pool).await?;
    let pool = state.pool.clone();
    // Lagged receivers get the current revision rather than silently missing updates.
    let changes = BroadcastStream::new(receiver).then(move |result| {
        let pool = pool.clone();
        async move {
            event(match result {
                Ok(revision) => revision,
                Err(_) => db::revision(&pool).await.unwrap_or(0),
            })
        }
    });
    Ok(
        Sse::new(tokio_stream::once(event(revision)).chain(changes)).keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(15))
                .text("heartbeat"),
        ),
    )
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn signature(state: &AppState, id: &str, expires: u64, content_hash: &str) -> Hmac<Sha256> {
    let mut mac = Hmac::<Sha256>::new_from_slice(state.config.api_token.as_bytes())
        .expect("HMAC accepts any key size");
    mac.update(format!("stream\n{id}\n{expires}\n{content_hash}").as_bytes());
    mac
}

async fn grant(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<PlaybackGrant>> {
    let track = db::track(&state.pool, &id)
        .await?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Track not found".into()))?;
    let hash: String = sqlx::query_scalar("SELECT content_hash FROM tracks WHERE id=?")
        .bind(&id)
        .fetch_one(&state.pool)
        .await?;
    let expires = now() + 3600;
    let signature = hex::encode(
        signature(&state, &id, expires, &hash)
            .finalize()
            .into_bytes(),
    );
    Ok(Json(PlaybackGrant {
        path: format!("/api/stream/{id}?expires={expires}&signature={signature}"),
        expires,
        track,
    }))
}


#[derive(Deserialize)]
struct AudioAnalysisQuery {
    start_ms: u64,
    duration_ms: u64,
}

/// Generate a short, independent PCM analysis window from the indexed source file.
///
/// This endpoint is deliberately separate from /api/stream and playback grants. FFmpeg decodes
/// the original file to unsigned 8-bit mono PCM for the visualiser; no decoded audio is returned
/// to the receiver or fed into the Media3 playback service.
fn analysis_stream_index(track: &spatial_core::Track) -> ApiResult<u32> {
    match track.audio_stream_count {
        0 => Err(ApiError(
            StatusCode::CONFLICT,
            "The library entry needs a metadata refresh before audio analysis.".into(),
        )),
        1 => track.audio_stream_index.ok_or_else(|| {
            ApiError(
                StatusCode::CONFLICT,
                "The selected audio stream index is missing from the library entry.".into(),
            )
        }),
        _ => Err(ApiError(
            StatusCode::CONFLICT,
            "This file has multiple audio streams; visual analysis is disabled to avoid selecting the wrong one.".into(),
        )),
    }
}

fn validate_analysis_window(
    start_ms: u64,
    duration_ms: u64,
    track_duration_seconds: f64,
) -> ApiResult<(u64, u64)> {
    if duration_ms == 0 || duration_ms > 5_000 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "Analysis window must be between 1 and 5000 milliseconds.".into(),
        ));
    }
    if !track_duration_seconds.is_finite() || track_duration_seconds <= 0.0 {
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Track duration is unavailable for analysis.".into(),
        ));
    }

    let track_duration_ms = (track_duration_seconds * 1_000.0).floor() as u64;
    if start_ms >= track_duration_ms {
        return Err(ApiError(
            StatusCode::RANGE_NOT_SATISFIABLE,
            "Analysis start is outside the track.".into(),
        ));
    }
    Ok((
        start_ms,
        duration_ms.min(track_duration_ms.saturating_sub(start_ms)),
    ))
}

async fn audio_analysis(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<AudioAnalysisQuery>,
) -> ApiResult<Response> {
    const SAMPLE_RATE: u64 = 14_400;
    const MAX_WINDOW_MS: u64 = 5_000;
    const PROCESS_TIMEOUT: Duration = Duration::from_secs(20);

    // Only one analysis decode runs at a time. Artwork and original bitstream requests use
    // separate paths and are not blocked by this permit.
    let _permit = state.analysis_requests.acquire().await.map_err(|_| {
        ApiError(StatusCode::SERVICE_UNAVAILABLE, "Audio analysis is unavailable.".into())
    })?;

    let row = sqlx::query(
        "SELECT source_path,file_size,modified_ms,metadata FROM tracks WHERE id=?",
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Track not found.".into()))?;

    let track: spatial_core::Track =
        serde_json::from_str(row.get::<&str, _>("metadata")).map_err(anyhow::Error::from)?;
    let (start_ms, duration_ms) = validate_analysis_window(
        query.start_ms,
        query.duration_ms,
        track.duration,
    )?;

    // Apply the same canonical-path and indexed-file fingerprint checks as the signed stream.
    let source_path = tokio::fs::canonicalize(row.get::<&str, _>("source_path"))
        .await
        .map_err(|_| ApiError(StatusCode::NOT_FOUND, "Media file unavailable.".into()))?;
    if !source_path.starts_with(&*state.media_root) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Media path outside configured root.".into(),
        ));
    }
    let metadata = tokio::fs::metadata(&source_path)
        .await
        .map_err(anyhow::Error::from)?;
    let modified_ms = metadata
        .modified()
        .map_err(anyhow::Error::from)?
        .duration_since(UNIX_EPOCH)
        .map_err(anyhow::Error::from)?
        .as_millis() as i64;
    if metadata.len() as i64 != row.get::<i64, _>("file_size")
        || modified_ms != row.get::<i64, _>("modified_ms")
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "File changed; wait for the library update.".into(),
        ));
    }

    // Media3's selected audio stream is not exposed to this API yet. Refuse ambiguous files
    // rather than risk visualising a commentary/alternate stream while the receiver plays another.
    let stream_index = analysis_stream_index(&track)?;
    let start_seconds = format!("{:.3}", start_ms as f64 / 1_000.0);
    let duration_seconds = format!("{:.3}", duration_ms as f64 / 1_000.0);
    let stream_map = format!("0:{stream_index}");

    let result = tokio::time::timeout(
        PROCESS_TIMEOUT,
        scanner::process(&state.config.ffmpeg)
            .args([
                "-hide_banner",
                "-nostdin",
                "-loglevel",
                "error",
                "-threads",
                "1",
                "-ss",
                &start_seconds,
                "-i",
            ])
            .arg(&source_path)
            .args([
                "-map",
                &stream_map,
                "-vn",
                "-sn",
                "-dn",
                "-t",
                &duration_seconds,
                "-ac",
                "1",
                "-ar",
                "14400",
                "-c:a",
                "pcm_u8",
                "-f",
                "u8",
                "pipe:1",
            ])
            .output(),
    )
    .await
    .map_err(|_| {
        ApiError(
            StatusCode::GATEWAY_TIMEOUT,
            "Audio analysis decoding timed out.".into(),
        )
    })?
    .map_err(anyhow::Error::from)?;

    if !result.status.success() {
        tracing::warn!(
            track_id = %id,
            status = %result.status,
            "FFmpeg could not generate an audio analysis window"
        );
        return Err(ApiError(
            StatusCode::UNPROCESSABLE_ENTITY,
            "This track could not be decoded for visual analysis.".into(),
        ));
    }

    // A 5-second mono u8 window is at most 72,000 bytes at 14.4 kHz. Allow one
    // additional second for container timestamp rounding, but reject unexpected output.
    let maximum_bytes = MAX_WINDOW_MS * SAMPLE_RATE / 1_000 + SAMPLE_RATE;
    if result.stdout.len() as u64 > maximum_bytes {
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            "Audio analysis returned an unexpectedly large window.".into(),
        ));
    }

    let mut response = (
        [
            (header::CONTENT_TYPE, "application/octet-stream"),
            (header::CACHE_CONTROL, "private, no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Body::from(result.stdout),
    )
        .into_response();
    response.headers_mut().insert(
        "x-spatial-analysis-sample-rate",
        SAMPLE_RATE.to_string().parse().unwrap(),
    );
    response.headers_mut().insert(
        "x-spatial-analysis-start-ms",
        start_ms.to_string().parse().unwrap(),
    );
    response.headers_mut().insert(
        "x-spatial-analysis-stream-index",
        stream_index.to_string().parse().unwrap(),
    );
    Ok(response)
}

#[derive(Deserialize)]
struct StreamQuery {
    expires: u64,
    signature: String,
}

async fn stream(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<StreamQuery>,
    request: Request,
) -> ApiResult<Response> {
    let row =
        sqlx::query("SELECT source_path,file_size,modified_ms,content_hash FROM tracks WHERE id=?")
            .bind(&id)
            .fetch_optional(&state.pool)
            .await?
            .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Track not found".into()))?;
    let current = now();
    if query.expires < current || query.expires > current + 3600 {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Playback link expired; reload the track".into(),
        ));
    }
    let supplied = hex::decode(&query.signature)
        .map_err(|_| ApiError(StatusCode::UNAUTHORIZED, "Invalid playback link".into()))?;
    if signature(&state, &id, query.expires, row.get("content_hash"))
        .verify_slice(&supplied)
        .is_err()
    {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "Invalid playback link".into(),
        ));
    }
    let path = tokio::fs::canonicalize(row.get::<&str, _>("source_path"))
        .await
        .map_err(|_| ApiError(StatusCode::NOT_FOUND, "Media file unavailable".into()))?;
    if !path.starts_with(&*state.media_root) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "Media path outside configured root".into(),
        ));
    }
    let metadata = tokio::fs::metadata(&path)
        .await
        .map_err(anyhow::Error::from)?;
    let modified_ms = metadata
        .modified()
        .map_err(anyhow::Error::from)?
        .duration_since(UNIX_EPOCH)
        .map_err(anyhow::Error::from)?
        .as_millis() as i64;
    if metadata.len() as i64 != row.get::<i64, _>("file_size")
        || modified_ms != row.get::<i64, _>("modified_ms")
    {
        return Err(ApiError(
            StatusCode::CONFLICT,
            "File changed; wait for the library update".into(),
        ));
    }
    serve_file(path, request, false).await
}


#[cfg(test)]
mod audio_analysis_tests {
    use super::{validate_analysis_window, ApiError};
    use axum::http::StatusCode;

    fn test_track(audio_stream_count: u32, audio_stream_index: Option<u32>) -> spatial_core::Track {
        spatial_core::Track {
            id: "test".into(),
            album_id: "album".into(),
            title: "title".into(),
            artist: "artist".into(),
            album_artist: "artist".into(),
            album: "album".into(),
            date: String::new(),
            disc_number: 1,
            track_number: 1,
            duration: 60.0,
            codec: "truehd".into(),
            profile: "Atmos".into(),
            atmos: true,
            sample_rate: 48_000,
            channels: 8,
            bitrate: 1,
            audio_stream_count,
            audio_stream_index,
            artwork_id: None,
        }
    }

    #[test]
    fn audio_analysis_requires_a_metadata_refresh_for_legacy_entries() {
        let error = super::analysis_stream_index(&test_track(0, None)).unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert!(error.1.contains("metadata refresh"));
    }

    #[test]
    fn audio_analysis_rejects_multi_stream_files() {
        let error = super::analysis_stream_index(&test_track(2, Some(0))).unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert!(error.1.contains("multiple audio streams"));
    }

    #[test]
    fn audio_analysis_uses_the_global_stream_index() {
        assert_eq!(super::analysis_stream_index(&test_track(1, Some(3))).unwrap(), 3);
    }

    #[test]
    fn audio_analysis_rejects_a_missing_single_stream_index() {
        let error = super::analysis_stream_index(&test_track(1, None)).unwrap_err();
        assert_eq!(error.0, StatusCode::CONFLICT);
        assert!(error.1.contains("stream index"));
    }

    #[test]
    fn analysis_window_is_capped_at_five_seconds() {
        let error = validate_analysis_window(0, 5_001, 120.0).unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn analysis_window_rejects_zero_duration() {
        let error = validate_analysis_window(0, 0, 120.0).unwrap_err();
        assert_eq!(error.0, StatusCode::BAD_REQUEST);
    }

    #[test]
    fn analysis_window_clamps_to_track_end() {
        assert_eq!(
            validate_analysis_window(9_000, 5_000, 10.0).unwrap(),
            (9_000, 1_000)
        );
    }

    #[test]
    fn analysis_window_rejects_a_start_past_track_end() {
        let error = validate_analysis_window(10_000, 1_000, 10.0).unwrap_err();
        assert_eq!(error.0, StatusCode::RANGE_NOT_SATISFIABLE);
    }

    #[test]
    fn analysis_window_rejects_missing_or_invalid_track_duration() {
        for duration in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            let error: ApiError = validate_analysis_window(0, 1_000, duration).unwrap_err();
            assert_eq!(error.0, StatusCode::UNPROCESSABLE_ENTITY);
        }
    }
}

async fn artwork(
    State(state): State<AppState>,
    Path(id): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    if id.is_empty()
        || id.len() > 90
        || !id
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '-' || c == 'v')
    {
        return Err(ApiError(StatusCode::NOT_FOUND, "Artwork not found".into()));
    }
    serve_file(state.artwork_root.join(format!("{id}.jpg")), request, true).await
}

#[derive(Deserialize)]
struct ArtistQuery {
    name: String,
}

async fn artist_portrait(
    State(state): State<AppState>,
    Query(query): Query<ArtistQuery>,
    request: Request,
) -> ApiResult<Response> {
    let path = crate::artists::portrait_path(&state, &query.name)
        .await?
        .ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "Artist portrait not found".into()))?;
    serve_file(path, request, true).await
}

async fn serve_file(
    path: std::path::PathBuf,
    request: Request,
    cache: bool,
) -> ApiResult<Response> {
    let response = ServeFile::new(path)
        .oneshot(request)
        .await
        .map_err(anyhow::Error::from)?;
    let (mut parts, body) = response.into_parts();
    parts.headers.insert(
        header::CACHE_CONTROL,
        if cache {
            "private, max-age=31536000, immutable"
        } else {
            "private, no-store"
        }
        .parse()
        .unwrap(),
    );
    parts
        .headers
        .insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().unwrap());
    Ok(Response::from_parts(parts, Body::new(body)))
}


#[cfg(test)]
mod audio_analysis_endpoint_tests {
    use super::router;
    use crate::{AppState, config::Config};
    use axum::{
        body::Body,
        http::{Request, StatusCode, header},
    };
    use http_body_util::BodyExt;
    use spatial_core::Track;
    use std::{
        f64::consts::TAU,
        fs::File,
        io::Write,
        time::UNIX_EPOCH,
    };
    use tempfile::tempdir;
    use tower::ServiceExt;

    const TOKEN: &str = "spatial-analysis-test-token-123456";

    fn write_test_wave(path: &std::path::Path) {
        const SAMPLE_RATE: u32 = 44_100;
        const SAMPLE_COUNT: u32 = 22_050;
        const DATA_BYTES: u32 = SAMPLE_COUNT * 2;
        let mut file = File::create(path).unwrap();

        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + DATA_BYTES).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16_u32.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&1_u16.to_le_bytes()).unwrap();
        file.write_all(&SAMPLE_RATE.to_le_bytes()).unwrap();
        file.write_all(&(SAMPLE_RATE * 2).to_le_bytes()).unwrap();
        file.write_all(&2_u16.to_le_bytes()).unwrap();
        file.write_all(&16_u16.to_le_bytes()).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&DATA_BYTES.to_le_bytes()).unwrap();

        for index in 0..SAMPLE_COUNT {
            let phase = index as f64 * 440.0 * TAU / SAMPLE_RATE as f64;
            let sample = (phase.sin() * 8_000.0) as i16;
            file.write_all(&sample.to_le_bytes()).unwrap();
        }
        file.flush().unwrap();
    }

    #[tokio::test]
    async fn authenticated_analysis_returns_bounded_unsigned_pcm_without_touching_stream_route() {
        let root = tempdir().unwrap();
        let media = root.path().join("media");
        let data = root.path().join("data");
        std::fs::create_dir_all(&media).unwrap();
        let source = media.join("analysis.wav");
        write_test_wave(&source);

        let file_metadata = std::fs::metadata(&source).unwrap();
        let size = file_metadata.len() as i64;
        let modified_ms = file_metadata
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;

        let state = AppState::new(Config {
            media_dir: media,
            data_dir: data,
            api_token: TOKEN.into(),
            ..Config::default()
        })
        .await
        .unwrap();

        let track = Track {
            id: "analysis-track".into(),
            album_id: "analysis-album".into(),
            title: "Analysis Test".into(),
            artist: "Spatial Tests".into(),
            album_artist: "Spatial Tests".into(),
            album: "Analysis".into(),
            date: String::new(),
            disc_number: 1,
            track_number: 1,
            duration: 0.5,
            codec: "pcm_s16le".into(),
            profile: String::new(),
            atmos: false,
            sample_rate: 44_100,
            channels: 1,
            bitrate: 705_600,
            audio_stream_count: 1,
            audio_stream_index: Some(0),
            artwork_id: None,
        };

        sqlx::query(
            "INSERT INTO tracks (
                id, source_path, file_size, modified_ms, content_hash, metadata,
                artwork_stamp, metadata_version, lyrics_stamp
             ) VALUES (?, ?, ?, ?, ?, ?, '', 4, '')",
        )
        .bind(&track.id)
        .bind(source.to_string_lossy().as_ref())
        .bind(size)
        .bind(modified_ms)
        .bind("analysis-test-hash")
        .bind(serde_json::to_string(&track).unwrap())
        .execute(&state.pool)
        .await
        .unwrap();

        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/tracks/analysis-track/analysis?start_ms=0&duration_ms=500")
                    .header(header::AUTHORIZATION, format!("Bearer {TOKEN}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert_eq!(
            response
                .headers()
                .get("cache-control")
                .unwrap(),
            "private, no-store"
        );
        assert_eq!(
            response
                .headers()
                .get("x-spatial-analysis-sample-rate")
                .unwrap(),
            "14400"
        );
        assert_eq!(
            response
                .headers()
                .get("x-spatial-analysis-start-ms")
                .unwrap(),
            "0"
        );
        assert_eq!(
            response
                .headers()
                .get("x-spatial-analysis-stream-index")
                .unwrap(),
            "0"
        );
        let pcm = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(pcm.len(), 7_200);
        let minimum = pcm.iter().map(|sample| *sample as u8).min().unwrap();
        let maximum = pcm.iter().map(|sample| *sample as u8).max().unwrap();
        assert!(minimum < 128, "expected waveform below unsigned silence midpoint");
        assert!(maximum > 128, "expected waveform above unsigned silence midpoint");

        state.pool.close().await;
    }

    #[tokio::test]
    async fn analysis_endpoint_rejects_requests_without_the_bearer_token() {
        let root = tempdir().unwrap();
        let media = root.path().join("media");
        std::fs::create_dir_all(&media).unwrap();
        let state = AppState::new(Config {
            media_dir: media,
            data_dir: root.path().join("data"),
            api_token: TOKEN.into(),
            ..Config::default()
        })
        .await
        .unwrap();

        let response = router(state.clone())
            .oneshot(
                Request::builder()
                    .uri("/api/tracks/unknown/analysis?start_ms=0&duration_ms=500")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        state.pool.close().await;
    }
}
