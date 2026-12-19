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

Android's MediaExtractor and MediaCodec can decode formats for which the Shield exposes a regular buffer-to-buffer decoder. That is useful for formats such as AAC, FLAC and other ordinary decoded audio. However, NVIDIA's SHIELD product specifications explicitly identify Dolby TrueHD and DTS-HD as HDMI passthrough formats. A passthrough capability does not guarantee that an Android application can request PCM buffers from a MediaCodec decoder for those formats.

The Spatial server already uses FFmpeg and FFprobe to scan the original music files. Using that decoder for the separate analysis copy avoids adding another native decoder or depending on the Shield's format-specific decoder inventory. ProjectM remains a native renderer on the Shield.

## API

The protected endpoint is:

```http
GET /api/tracks/{id}/analysis?start_ms=0&duration_ms=5000
Authorization: Bearer <Spatial API token>
Accept: application/octet-stream
```

A successful response is a raw, unsigned 8-bit, mono PCM window at 44,100 samples/second. Response headers identify the sample rate, start time and source stream index. The response is private and is not cached by HTTP intermediaries.

AtmosPlayer currently requests two-second windows (rather than the full five-second API maximum) to reduce response latency and make seeks more responsive. Stale windows are discarded if playback has already passed their end when decoding completes.

- A request is limited to 5 seconds (up to 220,500 PCM bytes).
- FFmpeg runs with a 20-second timeout.
- A dedicated semaphore permits one analysis decode at a time.
- FFmpeg reads only the selected audio stream and emits PCM to the HTTP response.
- The server verifies the source file is still inside the configured media root and that its size and modification time match the indexed library entry.
- The request is bearer-authenticated. It does not expose a source path or a signed playback URL.
- No analysis PCM is persisted. Windows are generated on demand, so there is no unbounded sidecar cache to manage.

The analysis route is separate from `/api/stream/{id}` and `/api/tracks/{id}/playback`. Neither of those playback routes is modified by this feature.

## Stream selection and safety

Spatial stores the global FFprobe index of the audio stream used to build the track metadata and the number of audio streams in the source file. The metadata version is incremented so older catalogue entries are re-probed.

The current AtmosPlayer Media3 integration does not yet publish its selected audio-stream index to Spatial. Therefore this first implementation deliberately rejects files containing more than one audio stream. It is safer to show no audio-reactive feed than to visualise a commentary or alternate-language stream while the receiver plays a different one.

Once AtmosPlayer exposes and pins its actual selected stream, this restriction can be lifted with a focused regression test for containers whose default audio stream is not the first audio stream.

## Shield-side scheduling

The Android client currently fetches one 2-second window at a time (88,200 samples at 44.1 kHz). ProjectM expects PCM input at approximately 44.1 kHz; the client feeds up to 1,470 samples per 30-fps visualiser tick, selected by the interpolated Media3 playback position.

The clock is updated from Media3's reported position and extrapolated between progress updates. A seek or track change invalidates the outstanding window, cancels and disconnects its HTTP request, and starts a new request at the new playback position. Pause stops feeding samples; it does not pause or change the main Media3 audio path.

The ProjectM API accepts unsigned 8-bit mono waveform samples. ProjectM then performs its own waveform, spectrum and beat analysis for the active MilkDrop preset.

The pinned ProjectM TV 2.3.57 Android core reports a 576-sample input capacity through `projectm_pcm_get_max_samples()`. Its JNI bridge submits the newest 576 pending samples at each GL frame, even when AtmosPlayer has queued a larger batch (up to 1,470 samples for a 30-fps tick). At 44.1 kHz, 576 samples represent approximately 13.1 ms. This is the renderer's existing analysis-buffer contract; it does not alter, delay or downmix the original HDMI audio. We are retaining that upstream boundary until the actual Shield test establishes whether a different render cadence or sampling strategy is worthwhile.

## Required verification before deployment

1. Run the Spatial server tests and release build.
2. Run the AtmosPlayer unit tests and Android debug build.
3. On the actual Shield, test representative TrueHD Atmos, E-AC-3 Atmos, DTS-HD MA, FLAC and AAC files.
4. Confirm the visualiser reacts to bass, transients and quieter passages without drifting during pause, resume, seeking or track changes.
5. With the visualiser on and off, confirm the Denon AVR-S760H continues to report the original Dolby Atmos or DTS-HD format.
6. Check CPU use on the Dell and ensure the one-request analysis limit does not delay normal playback, library scans or artwork.

This branch is source-only. It does not deploy the endpoint to the running Dell service.
