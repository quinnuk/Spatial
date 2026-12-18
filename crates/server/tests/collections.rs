use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use spatial_server::{AppState, config::Config, http};
use tempfile::TempDir;
use tower::ServiceExt;

const TOKEN: &str = "spatial-collections-test-token-123456";

async fn fixture() -> (TempDir, AppState) {
    let root = TempDir::new().unwrap();
    let media = root.path().join("media");
    tokio::fs::create_dir(&media).await.unwrap();

    let state = AppState::new(Config {
        media_dir: media,
        data_dir: root.path().join("data"),
        api_token: TOKEN.into(),
        remote_artwork: false,
        ..Default::default()
    })
    .await
    .unwrap();

    (root, state)
}

fn request(method: &str, path: &str, token: bool, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if token {
        builder = builder.header("Authorization", format!("Bearer {TOKEN}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header("Content-Type", "application/json");
            Body::from(serde_json::to_vec(&value).unwrap())
        }
        None => Body::empty(),
    };
    builder.body(body).unwrap()
}

async fn json_body(response: axum::response::Response) -> Value {
    serde_json::from_slice(
        &response.into_body().collect().await.unwrap().to_bytes()
    )
    .unwrap()
}

async fn add_track(state: &AppState, id: &str) {
    sqlx::query(
        "INSERT INTO tracks
         (id, source_path, file_size, modified_ms, content_hash, metadata, artwork_stamp, metadata_version, lyrics_stamp)
         VALUES (?, ?, 0, 0, ?, '{}', '', 1, '')"
    )
    .bind(id)
    .bind(format!("/unused/{id}.m4a"))
    .bind(format!("hash-{id}"))
    .execute(&state.pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn collections_require_the_spatial_bearer_token_and_seed_two_defaults() {
    let (_root, state) = fixture().await;
    let router = http::router(state.clone());

    let denied = router
        .clone()
        .oneshot(request("GET", "/api/collections", false, None))
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);

    let response = router
        .oneshot(request("GET", "/api/collections", true, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let collections = json_body(response).await;
    assert_eq!(collections.as_array().unwrap().len(), 2);
    assert_eq!(collections[0]["id"], "favourite-atmos-tracks");
    assert_eq!(collections[0]["name"], "Favourite Atmos Tracks");
    assert_eq!(collections[0]["isDefault"], true);
    assert_eq!(collections[1]["id"], "concert-sessions");
    assert_eq!(collections[1]["name"], "Concert Sessions");
    assert_eq!(collections[1]["isDefault"], true);

    state.pool.close().await;
}

#[tokio::test]
async fn custom_collections_can_be_created_renamed_and_deleted() {
    let (_root, state) = fixture().await;
    let router = http::router(state.clone());

    let created = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/collections",
            true,
            Some(json!({"name": "Sunday Listening"})),
        ))
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    let collection = json_body(created).await;
    let id = collection["id"].as_str().unwrap();
    assert_eq!(collection["name"], "Sunday Listening");
    assert_eq!(collection["isDefault"], false);

    let updated = router
        .clone()
        .oneshot(request(
            "PUT",
            &format!("/api/collections/{id}"),
            true,
            Some(json!({"name": "Sunday Atmos", "artworkId": "a1b2c3"})),
        ))
        .await
        .unwrap();
    assert_eq!(updated.status(), StatusCode::OK);
    let collection = json_body(updated).await;
    assert_eq!(collection["name"], "Sunday Atmos");
    assert_eq!(collection["artworkId"], "a1b2c3");

    let deleted = router
        .oneshot(request(
            "DELETE",
            &format!("/api/collections/{id}"),
            true,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::NO_CONTENT);

    state.pool.close().await;
}

#[tokio::test]
async fn default_collections_cannot_be_renamed_or_deleted() {
    let (_root, state) = fixture().await;
    let router = http::router(state.clone());

    let renamed = router
        .clone()
        .oneshot(request(
            "PUT",
            "/api/collections/favourite-atmos-tracks",
            true,
            Some(json!({"name": "Renamed favourites"})),
        ))
        .await
        .unwrap();
    assert_eq!(renamed.status(), StatusCode::CONFLICT);

    let deleted = router
        .oneshot(request(
            "DELETE",
            "/api/collections/concert-sessions",
            true,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(deleted.status(), StatusCode::CONFLICT);

    state.pool.close().await;
}

#[tokio::test]
async fn collection_names_are_validated_and_case_insensitively_unique() {
    let (_root, state) = fixture().await;
    let router = http::router(state.clone());

    let blank = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/collections",
            true,
            Some(json!({"name": "   "})),
        ))
        .await
        .unwrap();
    assert_eq!(blank.status(), StatusCode::BAD_REQUEST);

    let duplicate = router
        .oneshot(request(
            "POST",
            "/api/collections",
            true,
            Some(json!({"name": "favourite ATMOS tracks"})),
        ))
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::CONFLICT);

    state.pool.close().await;
}

#[tokio::test]
async fn collection_tracks_can_be_added_removed_and_reordered() {
    let (_root, state) = fixture().await;
    add_track(&state, "track-one").await;
    add_track(&state, "track-two").await;
    let router = http::router(state.clone());

    let created = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/collections",
            true,
            Some(json!({"name": "Test queue"})),
        ))
        .await
        .unwrap();
    let id = json_body(created).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let first = router
        .clone()
        .oneshot(request(
            "POST",
            &format!("/api/collections/{id}/tracks"),
            true,
            Some(json!({"trackId": "track-one"})),
        ))
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::OK);

    let second = router
        .clone()
        .oneshot(request(
            "POST",
            &format!("/api/collections/{id}/tracks"),
            true,
            Some(json!({"trackId": "track-two"})),
        ))
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    assert_eq!(
        json_body(second).await["trackIds"],
        json!(["track-one", "track-two"])
    );

    let reordered = router
        .clone()
        .oneshot(request(
            "PUT",
            &format!("/api/collections/{id}/tracks"),
            true,
            Some(json!({"trackIds": ["track-two", "track-one"]})),
        ))
        .await
        .unwrap();
    assert_eq!(reordered.status(), StatusCode::OK);
    assert_eq!(
        json_body(reordered).await["trackIds"],
        json!(["track-two", "track-one"])
    );

    let removed = router
        .clone()
        .oneshot(request(
            "DELETE",
            &format!("/api/collections/{id}/tracks/track-two"),
            true,
            None,
        ))
        .await
        .unwrap();
    assert_eq!(removed.status(), StatusCode::OK);
    assert_eq!(json_body(removed).await["trackIds"], json!(["track-one"]));

    let invalid = router
        .oneshot(request(
            "PUT",
            &format!("/api/collections/{id}/tracks"),
            true,
            Some(json!({"trackIds": ["track-one", "missing-track"]})),
        ))
        .await
        .unwrap();
    assert_eq!(invalid.status(), StatusCode::NOT_FOUND);

    state.pool.close().await;
}


#[tokio::test]
async fn collections_and_track_order_survive_reopening_the_server_database() {
    let (root, state) = fixture().await;
    add_track(&state, "persistent-track").await;
    let router = http::router(state.clone());

    let created = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/collections",
            true,
            Some(json!({"name": "Persistent Listening"})),
        ))
        .await
        .unwrap();
    let id = json_body(created).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let added = router
        .oneshot(request(
            "POST",
            &format!("/api/collections/{id}/tracks"),
            true,
            Some(json!({"trackId": "persistent-track"})),
        ))
        .await
        .unwrap();
    assert_eq!(added.status(), StatusCode::OK);
    state.pool.close().await;

    let reopened = AppState::new(Config {
        media_dir: root.path().join("media"),
        data_dir: root.path().join("data"),
        api_token: TOKEN.into(),
        remote_artwork: false,
        ..Default::default()
    })
    .await
    .unwrap();
    let response = http::router(reopened.clone())
        .oneshot(request("GET", "/api/collections", true, None))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let collections = json_body(response).await;
    let saved = collections
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap();
    assert_eq!(saved["name"], "Persistent Listening");
    assert_eq!(saved["trackIds"], json!(["persistent-track"]));

    reopened.pool.close().await;
}


#[tokio::test]
async fn simultaneous_track_adds_keep_both_items_with_unique_positions() {
    let (_root, state) = fixture().await;
    add_track(&state, "concurrent-one").await;
    add_track(&state, "concurrent-two").await;
    let router = http::router(state.clone());

    let created = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/collections",
            true,
            Some(json!({"name": "Concurrent additions"})),
        ))
        .await
        .unwrap();
    let id = json_body(created).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let first_request = request(
        "POST",
        &format!("/api/collections/{id}/tracks"),
        true,
        Some(json!({"trackId": "concurrent-one"})),
    );
    let second_request = request(
        "POST",
        &format!("/api/collections/{id}/tracks"),
        true,
        Some(json!({"trackId": "concurrent-two"})),
    );

    let (first, second) = tokio::join!(
        router.clone().oneshot(first_request),
        router.clone().oneshot(second_request)
    );
    assert_eq!(first.unwrap().status(), StatusCode::OK);
    assert_eq!(second.unwrap().status(), StatusCode::OK);

    let response = router
        .oneshot(request("GET", "/api/collections", true, None))
        .await
        .unwrap();
    let collections = json_body(response).await;
    let saved = collections
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap();
    let mut ids = saved["trackIds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap().to_owned())
        .collect::<Vec<_>>();
    ids.sort();
    assert_eq!(ids, vec!["concurrent-one", "concurrent-two"]);

    let positions: Vec<i64> = sqlx::query_scalar(
        "SELECT position FROM collection_tracks WHERE collection_id = ? ORDER BY position"
    )
    .bind(&id)
    .fetch_all(&state.pool)
    .await
    .unwrap();
    assert_eq!(positions, vec![0, 1]);

    state.pool.close().await;
}

#[tokio::test]
async fn collection_track_order_rejects_duplicates_without_changing_existing_items() {
    let (_root, state) = fixture().await;
    add_track(&state, "track-one").await;
    let router = http::router(state.clone());

    let created = router
        .clone()
        .oneshot(request(
            "POST",
            "/api/collections",
            true,
            Some(json!({"name": "Duplicate guard"})),
        ))
        .await
        .unwrap();
    let id = json_body(created).await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let added = router
        .clone()
        .oneshot(request(
            "POST",
            &format!("/api/collections/{id}/tracks"),
            true,
            Some(json!({"trackId": "track-one"})),
        ))
        .await
        .unwrap();
    assert_eq!(added.status(), StatusCode::OK);

    let duplicate = router
        .clone()
        .oneshot(request(
            "PUT",
            &format!("/api/collections/{id}/tracks"),
            true,
            Some(json!({"trackIds": ["track-one", "track-one"]})),
        ))
        .await
        .unwrap();
    assert_eq!(duplicate.status(), StatusCode::BAD_REQUEST);

    let unchanged = router
        .oneshot(request("GET", "/api/collections", true, None))
        .await
        .unwrap();
    let collections = json_body(unchanged).await;
    let saved = collections
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap();
    assert_eq!(saved["trackIds"], json!(["track-one"]));

    state.pool.close().await;
}
