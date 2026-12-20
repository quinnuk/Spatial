# Source-file audio analysis for AtmosPlayer

## Decision

AtmosPlayer's ProjectM visualiser must respond to the music without observing, decoding or modifying the audio path that feeds the Denon receiver.

The selected design uses two independent paths:

```text
Original file ── Spatial /api/stream ── Media3 passthrough ── HDMI bitstream ── Denon
      │
      └──────── Spatial FFmpeg analysis ── short PCM windows ── ProjectM on Shield
```

The analysis output is data for graphics only. It is never sent to an Android audio output, never passed to Media3, and never mixed into the source stream.

## Why decode on Spatial

Android's MediaExtractor and MediaCodec can decode formats for which the Shield exposes a regular buffer-to-buffer decoder. That is useful for formats such as AAC, FLAC and other ordinary decoded audio. However, a passthrough capability for Dolby TrueHD and DTS-HD does not guarantee that an Android application can request PCM buffers from a MediaCodec decoder for those formats.

The Spatial server already uses FFmpeg and FFprobe to scan the original music files. Using that decoder for the separate analysis copy avoids adding another native decoder or depending on the Shield's format-specific decoder inventory. ProjectM remains a native renderer on the Shield.

## API

The protected endpoint is:

```http
GET /api/tracks/{id}/analysis?start_ms=0&duration_ms=5000
Authorization: Bearer <Spatial API token>
Accept: application/octet-stream
```

A successful response is raw, unsigned 8-bit, mono PCM at **14,400 samples/second**. Response headers identify the sample rate, start time and source stream index. The response is private and is not cached by HTTP intermediaries.

AtmosPlayer currently requests two-second windows (28,800 samples, at most 28,800 bytes) rather than the full five-second API maximum. This reduces response latency and makes seeks more responsive. Stale windows are discarded if playback has already passed their end when decoding completes.

- A request is limited to 5 seconds (72,000 PCM bytes at 14.4 kHz).
- FFmpeg runs with a 20-second timeout.
- A dedicated semaphore permits one analysis decode at a time.
- FFmpeg reads only the selected audio stream and emits PCM to the HTTP response.
- The server verifies the source file is still inside the configured media root and that its size and modification time match the indexed library entry.
- The request is bearer-authenticated. It does not expose a source path or a signed playback URL.
- No analysis PCM is persisted. Windows are generated on demand, so there is no unbounded sidecar cache to manage.

The analysis route is separate from `/api/stream/{id}` and `/api/tracks/{id}/playback`. Neither of those playback routes is modified by this feature.

### ProjectM sample-rate compatibility

The 14.4 kHz output is an AtmosPlayer client scheduling compromise: its pinned ProjectM TV bridge accepts at most 576 PCM samples per rendered frame, which fits 14.4 kHz at 25 fps (or 480 samples at 30 fps). It is not a claim that 14.4 kHz is ProjectM's preferred analysis rate.

ProjectM's integration guide says its PCM API does not carry sample-frequency metadata, is optimized for 44.1 kHz, and can produce unexpected beat-detection or spectrum behaviour at other sample rates (48 kHz is described as close enough). See the [ProjectM integration guide](https://github.com/projectM-visualizer/projectm/wiki/Integration-Quickstart-Guide). The server returns the requested fixed 14.4 kHz contract; it does not resample to compensate for ProjectM's internal assumptions. The end-to-end Shield test must therefore verify both that PCM reaches the JNI bridge and that bass/mid/treble response is useful. Any higher-rate design must account for the bridge's 576-sample per-frame limit rather than simply changing this endpoint's sample rate.


## Stream selection and safety

Spatial stores the global FFprobe index of the audio stream used to build the track metadata and the number of audio streams in the source file. The metadata version is incremented so older catalogue entries are re-probed. When a file's size and modification time are unchanged, its already-verified content hash is reused; the metadata probe still runs for the version migration.

The current AtmosPlayer Media3 integration does not yet publish its selected audio-stream index to Spatial. Therefore this first implementation deliberately rejects files containing more than one audio stream. It is safer to show no audio-reactive feed than to visualise a commentary or alternate-language stream while the receiver plays a different one.

Once AtmosPlayer exposes and pins its actual selected stream, this restriction can be lifted with a focused regression test for containers whose default audio stream is not the first audio stream.

## Shield-side scheduling

The Android analysis feed uses 14.4 kHz unsigned 8-bit mono samples to fit ProjectM's native 576-sample input capacity without dropping most of each render batch:

- 30 fps: 480 samples per render frame.
- 25 fps: 576 samples per render frame.
- 60 fps: 240 samples per render frame.

The Android client derives its polling interval from the display refresh rate and render-frame divisor. It uses a ceiling interval so polling does not run faster than the renderer: 40 ms at 50 Hz, 34 ms at 60 Hz and 17 ms at 120 Hz. Each poll is bounded to the corresponding sample budget.

The playback clock is updated from Media3's reported position and extrapolated between progress updates. A seek or track change invalidates the outstanding window, cancels and disconnects its HTTP request, and starts a new request at the new playback position. Pause stops feeding samples; it does not pause or change the main Media3 audio path.

The ProjectM API accepts unsigned 8-bit mono waveform samples. ProjectM then performs its own waveform, spectrum and beat analysis for the active MilkDrop preset. This analysis rate and buffer scheduling affect graphics only; they do not alter, delay or downmix the original HDMI audio.

## Required verification before deployment

1. Run the Spatial server tests and release build.
2. Run the AtmosPlayer unit tests and Android debug build.
3. On the actual Shield, test representative TrueHD Atmos, E-AC-3 Atmos, DTS-HD MA, FLAC and AAC files.
4. Confirm the visualiser reacts to bass, transients and quieter passages without drifting during pause, resume, seeking or track changes.
5. With the visualiser on and off, confirm the Denon AVR-S760H continues to report the original Dolby Atmos or DTS-HD format.
6. Check CPU use on the Dell and ensure the one-request analysis limit does not delay normal playback, library scans or artwork.

This branch is source-only. It does not deploy the endpoint to the running Dell service.
