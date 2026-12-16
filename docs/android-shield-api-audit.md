# Android client API audit

Audited against the Rust server source on `main` (Spatial 0.1.18). This is a source-level API inventory, not a claim that an Android client has been implemented or tested.

## Base URL and authentication

The server listens at the configured `bind` address (default `127.0.0.1:8787`). The Android client should store the configured server URL and API token securely and send the token as:

```http
Authorization: Bearer <api_token>
```

The server compares the token in constant time. Protected endpoints return HTTP 401 with a JSON `error` field for an invalid or missing token. The health endpoint is public.

Use the server's reachable LAN/VPN address from the Shield, not its bind address if that is `0.0.0.0`. The server itself speaks HTTP; for untrusted networks, the project documentation recommends an HTTPS reverse proxy or private VPN. Do not expose the token or playback grant in logs or UI diagnostics.

## Endpoints confirmed in `crates/server/src/http.rs`

| Method | Path | Auth | Purpose |
| --- | --- | --- | --- |
| GET | `/health` | No | Returns `{ status: "ok", version }`. |
| GET | `/api/library` | Bearer | Returns the complete catalog and revision. |
| GET | `/api/events` | Bearer | Server-Sent Events for library revisions. |
| POST | `/api/tracks/{id}/playback` | Bearer | Creates a signed, time-limited stream grant. |
| GET | `/api/stream/{id}?expires=...&signature=...` | Signed URL | Streams original media bytes; bearer token is not required on this URL. |
| GET | `/api/artwork/{id}` | Bearer | Returns cached album artwork. |
| GET | `/api/artists/artwork?name=...` | Bearer | Resolves and returns an artist portrait. |
| GET | `/api/tracks/{id}/lyrics` | Bearer | Returns local TTML lyrics, or JSON null when unavailable. |

All protected API routes are behind the Bearer-token middleware. The stream route is intentionally outside that middleware and validates its HMAC grant instead.

## Catalog models

The shared Rust types in `crates/core/src/lib.rs` are serialized with Serde.

- `Library`: `revision`, `albums[]`, `tracks[]`.
- `Album`: `id`, `title`, `artist`, `date`, `track_count`, `duration`, `atmos`, `artwork_id`.
- `Track`: `id`, `album_id`, `title`, `artist`, `album_artist`, `album`, `date`, `disc_number`, `track_number`, `duration`, `codec`, `profile`, `atmos`, `sample_rate`, `channels`, `bitrate`, `artwork_id`.

The library endpoint returns the complete library rather than paginated results. The server sorts tracks by album artist, album, disc and track; albums by artist then title. The Android client can apply its own presentation sorting without mutating server data.

An `atmos` flag is metadata derived during scanning. It is useful for display/filtering, but it is not proof that a receiver has decoded Atmos during playback.

## Playback grant and byte streaming

1. Send `POST /api/tracks/{id}/playback` with the Bearer token.
2. The response is `PlaybackGrant { path, expires, track }`. Resolve `path` against the configured server base URL.
3. Request the returned path as a normal media URL. The signed URL is valid for up to one hour.
4. The server validates expiry and HMAC signature, verifies that the file remains inside the configured media root, and rejects files whose size or modification timestamp changed since indexing.
5. The file is served using Axum's `ServeFile`, which supports HTTP range requests. The Android player must use the returned URL as a streaming source and handle range/seek behavior.

Important: the signed grant is not a new transcode. The server serves the original file. The client/player must still be independently validated for codec passthrough to the Shield HDMI output.

## Library change events

`GET /api/events` is an SSE endpoint. It immediately emits a `library-changed` event containing the current revision, then emits updates when the server's revision changes. Keep-alive heartbeats are sent every 15 seconds. If a broadcast receiver has lagged, the server sends the current database revision rather than silently dropping the update.

Android implementation should:
- reconnect after network loss with bounded backoff;
- treat an event as a signal to refresh `/api/library`;
- refresh after reconnect even if no event was observed while offline;
- avoid repeatedly downloading the full catalog when the revision has not changed.

## Lyrics and artwork

- `GET /api/tracks/{id}/lyrics` returns `SidecarLyrics` with `plainLyrics` and `lines[]`, or `null`. Each line has `time`, `text`, optional `end`, and optional `words[]` with `text`, `start`, `end`.
- `GET /api/artwork/{id}` serves cached JPEG artwork. Artwork responses are privately cached as immutable for one year.
- `GET /api/artists/artwork?name=...` resolves portraits on the server; only the artist name is sent to the external image provider by the server. A missing portrait can return 404.

## Error handling

The server's API errors use JSON of the form `{ "error": "..." }` with an appropriate HTTP status. The Android client should handle at least:
- 401: token invalid or missing; ask the user to re-enter it.
- 404: track, artwork, lyrics or portrait not found; use a graceful fallback for optional artwork/lyrics.
- 409 on stream: file changed since indexing; refresh the library and request a new playback grant.
- 403 on stream: path rejected as outside the configured media root; surface as a server-side error.
- network timeout / connection loss: retain the current library for browsing and offer retry.

## Open questions before Android implementation

1. Does the chosen Android player on the actual NVIDIA Shield deliver E-AC-3 Atmos and TrueHD Atmos as passthrough through the exact HDMI chain to the Denon AVR-S760H?
2. Which Android TV / Shield firmware and player API combination is required for TrueHD passthrough?
3. Should the first Android client use a direct HTTP client plus a Media3 data source, or another player integration? Choose only after the playback feasibility test.
4. Is the full-library JSON response acceptable for the user's library size, or should a future server API add paging/search? Do not add server API complexity until measurements show it is needed.

## Source files reviewed

- `crates/server/src/http.rs`
- `crates/server/src/config.rs`
- `crates/server/src/db.rs`
- `crates/core/src/lib.rs`
- `docs/server.md`
- `docs/development.md`

## Safety boundary

This audit does not change the server, media library, desktop player, or existing Android Atmos Player. It only records the current API contract to guide a separate Android client.
