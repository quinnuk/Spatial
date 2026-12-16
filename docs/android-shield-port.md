# Android / NVIDIA Shield port plan

This branch is for investigating a native Android TV client for Spatial, with NVIDIA Shield as the first target. It is deliberately separate from `main`; the existing desktop client and playback path are not being changed.

## Confirmed project architecture

- The server is a standalone Rust service (Axum + SQLite) that indexes a configured music directory and serves the original media bytes.
- The desktop client is Tauri + React + TypeScript.
- Desktop playback is a native mpv process. The documented Dolby path requests compressed E-AC-3 / TrueHD output and rejects PCM fallback.
- The authenticated server API exposes catalog data, artwork and short-lived signed playback URLs. HTTP byte ranges support seeking and buffering.
- The repository documents E-AC-3 and TrueHD passthrough on desktop. This is not evidence that Android or NVIDIA Shield passthrough already works.

## Target architecture

Keep the Spatial server on the existing Debian Dell server. Build a separate native Android TV client in Kotlin, using the existing Atmos Player project as the UI/playback foundation where practical.

The Android client should use the Spatial server for:
- server connection and authentication;
- album, artist and track catalog;
- artwork and metadata;
- playback URL acquisition and library revision updates;
- lyrics and queue metadata where supported by the API.

The Android client must own device playback and TV interaction. Do not port Tauri/WebView or assume desktop mpv output settings transfer to Android.

## Critical playback requirement

The first technical gate is to establish whether the target Shield model, Android version, selected player implementation and HDMI audio route can deliver the required original Dolby formats to the Denon AVR-S760H.

Required test cases:
1. E-AC-3 Atmos sample, where available.
2. Dolby TrueHD Atmos sample.
3. Verify the AVR reports the expected incoming codec / Atmos mode.
4. Confirm no decode-to-PCM, downmix, transcode or lossy fallback occurs in the bitstream test.
5. Confirm pause, resume, seek, track changes and error handling do not silently switch the output path.

Do not claim Atmos support from file metadata, channel count, a successful play event, or an Android capability flag alone. Record the exact Shield model, firmware, Android version, app/player version, HDMI topology and AVR display for every verified test.

If Android's public playback APIs cannot provide the required passthrough on the target Shield, investigate supported platform/player alternatives before changing the existing working Atmos Player.

## Porting sequence

1. **API audit:** enumerate actual routes, request/response schemas, authentication, signed URL lifetime, range behavior, server-sent events and error responses from the Rust server source.
2. **Playback feasibility spike:** build a minimal Android TV test client that connects to the server and tests the required audio formats on the Shield/AVR. No broad UI work before this gate.
3. **Catalog client:** implement connection management, secure token storage, library browsing, artwork and track selection.
4. **TV experience:** adapt the existing Atmos Player design for D-pad focus, remote control, landscape TV layouts and accessibility.
5. **Queue and lyrics:** add queue persistence/controls and lyrics once catalog and playback are stable.
6. **Regression and release:** test on the Shield and ensure the existing Android project and desktop Spatial client remain unaffected.

## Guardrails

- Keep this work on `android/shield-port-plan` until there is a reviewed implementation.
- Do not alter the Spatial desktop playback implementation as part of the Android port.
- Do not change the production music library, server configuration or existing Atmos Player playback while investigating.
- Prefer small, independently testable commits.
- Preserve source media bytes; the server should not transcode Atmos tracks for the passthrough path.
- Document limitations honestly. A format being supported by Android in general does not guarantee support on every Shield firmware / HDMI chain.

## Initial source references

- `README.md` — project overview and current playback claims.
- `docs/development.md` — architecture, repository layout, API behavior and desktop playback implementation.
- `docs/server.md` — server deployment, authentication, media streaming and lyrics endpoints.
- `docs/settings.md` — current playback modes and client preferences.
- `docs/linux.md` — Linux desktop passthrough notes; these are not Android compatibility evidence.
