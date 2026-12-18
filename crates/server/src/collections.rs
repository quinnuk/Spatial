use crate::AppState;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

type CollectionResult<T> = Result<T, CollectionError>;

#[derive(Debug)]
struct CollectionError(StatusCode, String);

impl CollectionError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, message.into())
    }

    fn conflict(message: impl Into<String>) -> Self {
        Self(StatusCode::CONFLICT, message.into())
    }

    fn internal() -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, "Collection request failed".into())
    }
}

impl IntoResponse for CollectionError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({ "error": self.1 }))).into_response()
    }
}

impl From<sqlx::Error> for CollectionError {
    fn from(_: sqlx::Error) -> Self {
        Self::internal()
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserCollection {
    pub id: String,
    pub name: String,
    pub artwork_id: Option<String>,
    pub sort_order: i64,
    pub is_default: bool,
    pub track_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCollectionRequest {
    pub name: String,
    pub artwork_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCollectionRequest {
    pub name: Option<String>,
    pub artwork_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetTracksRequest {
    pub track_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTrackRequest {
    pub track_id: String,
}

pub async fn list(
    State(state): State<AppState>,
) -> CollectionResult<Json<Vec<UserCollection>>> {
    Ok(Json(load_all(&state.pool).await?))
}

pub async fn create(
    State(state): State<AppState>,
    Json(request): Json<CreateCollectionRequest>,
) -> CollectionResult<(StatusCode, Json<UserCollection>)> {
    let name = validate_name(&request.name)?;
    let artwork_id = validate_artwork_id(request.artwork_id)?;
    let name_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM collections WHERE name = ? COLLATE NOCASE"
    )
    .bind(&name)
    .fetch_one(&state.pool)
    .await?;
    if name_exists > 0 {
        return Err(CollectionError::conflict("A collection with that name already exists."));
    }

    let sort_order: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM collections"
    )
    .fetch_one(&state.pool)
    .await?;
    let id = Uuid::new_v4().to_string();
    let now = unix_time();

    sqlx::query(
        "INSERT INTO collections (id, name, artwork_id, sort_order, is_default, created_at, updated_at)
         VALUES (?, ?, ?, ?, 0, ?, ?)"
    )
    .bind(&id)
    .bind(&name)
    .bind(&artwork_id)
    .bind(sort_order)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;

    let collection = load_one(&state.pool, &id)
        .await?
        .ok_or_else(|| CollectionError::internal())?;
    Ok((StatusCode::CREATED, Json(collection)))
}

pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<UpdateCollectionRequest>,
) -> CollectionResult<Json<UserCollection>> {
    let current = load_one(&state.pool, &id)
        .await?
        .ok_or_else(|| CollectionError::not_found("Collection not found."))?;

    let name = match request.name {
        Some(value) => {
            if current.is_default && value.trim() != current.name {
                return Err(CollectionError::conflict(
                    "The two default collections cannot be renamed."
                ));
            }
            validate_name(&value)?
        }
        None => current.name.clone(),
    };
    let artwork_id = match request.artwork_id {
        Some(value) => validate_artwork_id(Some(value))?,
        None => current.artwork_id.clone(),
    };

    let name_exists: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM collections WHERE name = ? COLLATE NOCASE AND id <> ?"
    )
    .bind(&name)
    .bind(&id)
    .fetch_one(&state.pool)
    .await?;
    if name_exists > 0 {
        return Err(CollectionError::conflict("A collection with that name already exists."));
    }

    sqlx::query(
        "UPDATE collections SET name = ?, artwork_id = ?, updated_at = ? WHERE id = ?"
    )
    .bind(&name)
    .bind(&artwork_id)
    .bind(unix_time())
    .bind(&id)
    .execute(&state.pool)
    .await?;

    let collection = load_one(&state.pool, &id)
        .await?
        .ok_or_else(|| CollectionError::internal())?;
    Ok(Json(collection))
}

pub async fn delete(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> CollectionResult<StatusCode> {
    let is_default: Option<i64> = sqlx::query_scalar(
        "SELECT is_default FROM collections WHERE id = ?"
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await?;

    let is_default = is_default
        .ok_or_else(|| CollectionError::not_found("Collection not found."))?;
    if is_default != 0 {
        return Err(CollectionError::conflict(
            "The two default collections cannot be deleted."
        ));
    }

    let mut tx = state.pool.begin().await?;
    sqlx::query("DELETE FROM collection_tracks WHERE collection_id = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM collections WHERE id = ?")
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;

    Ok(StatusCode::NO_CONTENT)
}

/// Replaces a collection's track list in one transaction. The supplied order
/// becomes the playback order displayed to the Android TV client.
pub async fn set_tracks(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<SetTracksRequest>,
) -> CollectionResult<Json<UserCollection>> {
    replace_tracks(&state.pool, &id, request.track_ids).await?;
    let collection = load_one(&state.pool, &id)
        .await?
        .ok_or_else(|| CollectionError::internal())?;
    Ok(Json(collection))
}

pub async fn add_track(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<AddTrackRequest>,
) -> CollectionResult<Json<UserCollection>> {
    // Acquire SQLite's write reservation before reading the end position so
    // concurrent add requests cannot calculate the same append position.
    let mut tx = state.pool.begin().await?;

    let collection = sqlx::query(
        "UPDATE collections SET updated_at = ? WHERE id = ?"
    )
    .bind(unix_time())
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    if collection.rows_affected() == 0 {
        return Err(CollectionError::not_found("Collection not found."));
    }

    let track_exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM tracks WHERE id = ?"
    )
    .bind(&request.track_id)
    .fetch_optional(&mut *tx)
    .await?;
    if track_exists.is_none() {
        return Err(CollectionError::not_found(
            "Track not found in the Spatial library."
        ));
    }

    let next_position: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(position), -1) + 1 FROM collection_tracks WHERE collection_id = ?"
    )
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query(
        "INSERT INTO collection_tracks (collection_id, track_id, position)
         VALUES (?, ?, ?)
         ON CONFLICT(collection_id, track_id) DO NOTHING"
    )
    .bind(&id)
    .bind(&request.track_id)
    .bind(next_position)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;

    let updated = load_one(&state.pool, &id)
        .await?
        .ok_or_else(|| CollectionError::internal())?;
    Ok(Json(updated))
}

pub async fn remove_track(
    State(state): State<AppState>,
    Path((id, track_id)): Path<(String, String)>,
) -> CollectionResult<Json<UserCollection>> {
    let mut tx = state.pool.begin().await?;

    // Serialize removal and position compaction with concurrent add operations.
    let collection = sqlx::query(
        "UPDATE collections SET updated_at = ? WHERE id = ?"
    )
    .bind(unix_time())
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    if collection.rows_affected() == 0 {
        return Err(CollectionError::not_found("Collection not found."));
    }

    sqlx::query(
        "DELETE FROM collection_tracks WHERE collection_id = ? AND track_id = ?"
    )
    .bind(&id)
    .bind(&track_id)
    .execute(&mut *tx)
    .await?;

    let remaining: Vec<String> = sqlx::query_scalar(
        "SELECT track_id FROM collection_tracks WHERE collection_id = ? ORDER BY position"
    )
    .bind(&id)
    .fetch_all(&mut *tx)
    .await?;

    for (position, remaining_track_id) in remaining.iter().enumerate() {
        sqlx::query(
            "UPDATE collection_tracks SET position = ? WHERE collection_id = ? AND track_id = ?"
        )
        .bind(position as i64)
        .bind(&id)
        .bind(remaining_track_id)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;

    let updated = load_one(&state.pool, &id)
        .await?
        .ok_or_else(|| CollectionError::internal())?;
    Ok(Json(updated))
}

async fn replace_tracks(
    pool: &SqlitePool,
    collection_id: &str,
    track_ids: Vec<String>,
) -> CollectionResult<()> {
    let exists: Option<i64> = sqlx::query_scalar(
        "SELECT 1 FROM collections WHERE id = ?"
    )
    .bind(collection_id)
    .fetch_optional(pool)
    .await?;
    if exists.is_none() {
        return Err(CollectionError::not_found("Collection not found."));
    }
    if track_ids.len() > 2_000 {
        return Err(CollectionError::bad_request("A collection cannot contain more than 2,000 tracks."));
    }

    let unique: HashSet<&str> = track_ids.iter().map(String::as_str).collect();
    if unique.len() != track_ids.len() {
        return Err(CollectionError::bad_request("A track may appear only once in a collection."));
    }

    let mut tx = pool.begin().await?;

    if !track_ids.is_empty() {
        let placeholders = vec!["?"; track_ids.len()].join(", ");
        let sql = format!("SELECT id FROM tracks WHERE id IN ({placeholders})");
        let mut query = sqlx::query_scalar::<_, String>(&sql);
        for track_id in &track_ids {
            query = query.bind(track_id);
        }
        let found: HashSet<String> = query.fetch_all(&mut *tx).await?.into_iter().collect();
        if found.len() != track_ids.len() {
            return Err(CollectionError::not_found(
                "One or more tracks no longer exist in the Spatial library."
            ));
        }
    }

    sqlx::query("DELETE FROM collection_tracks WHERE collection_id = ?")
        .bind(collection_id)
        .execute(&mut *tx)
        .await?;

    for (position, track_id) in track_ids.iter().enumerate() {
        sqlx::query(
            "INSERT INTO collection_tracks (collection_id, track_id, position) VALUES (?, ?, ?)"
        )
        .bind(collection_id)
        .bind(track_id)
        .bind(position as i64)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query("UPDATE collections SET updated_at = ? WHERE id = ?")
        .bind(unix_time())
        .bind(collection_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(())
}

async fn load_all(pool: &SqlitePool) -> CollectionResult<Vec<UserCollection>> {
    let rows = sqlx::query(
        "SELECT id, name, artwork_id, sort_order, is_default
         FROM collections ORDER BY sort_order, name COLLATE NOCASE"
    )
    .fetch_all(pool)
    .await?;

    let item_rows = sqlx::query(
        "SELECT collection_tracks.collection_id, collection_tracks.track_id
         FROM collection_tracks
         INNER JOIN tracks ON tracks.id = collection_tracks.track_id
         ORDER BY collection_tracks.collection_id, collection_tracks.position"
    )
    .fetch_all(pool)
    .await?;

    let mut items: HashMap<String, Vec<String>> = HashMap::new();
    for row in item_rows {
        items
            .entry(row.get::<String, _>("collection_id"))
            .or_default()
            .push(row.get::<String, _>("track_id"));
    }

    Ok(rows
        .into_iter()
        .map(|row| {
            let id: String = row.get("id");
            UserCollection {
                track_ids: items.remove(&id).unwrap_or_default(),
                id,
                name: row.get("name"),
                artwork_id: row.get("artwork_id"),
                sort_order: row.get("sort_order"),
                is_default: row.get::<i64, _>("is_default") != 0,
            }
        })
        .collect())
}

async fn load_one(pool: &SqlitePool, id: &str) -> CollectionResult<Option<UserCollection>> {
    Ok(load_all(pool).await?.into_iter().find(|item| item.id == id))
}

fn validate_name(value: &str) -> CollectionResult<String> {
    let name = value.trim();
    if name.is_empty() {
        return Err(CollectionError::bad_request("Collection name cannot be empty."));
    }
    if name.chars().count() > 80 {
        return Err(CollectionError::bad_request("Collection names must be 80 characters or fewer."));
    }
    Ok(name.to_owned())
}

fn validate_artwork_id(value: Option<String>) -> CollectionResult<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if value.len() > 90
        || !value
            .chars()
            .all(|character| character.is_ascii_hexdigit() || character == '-' || character == 'v')
    {
        return Err(CollectionError::bad_request("Artwork ID is invalid."));
    }
    Ok(Some(value.to_owned()))
}

fn unix_time() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
