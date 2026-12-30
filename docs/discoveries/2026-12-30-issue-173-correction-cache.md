# Discoveries — issue #173: rolling correction audio cache

- **Derived audio cache**: live tracks now write decoded mono 16 kHz `i16` PCM batches
  (published newly processed samples only) to the session destination under
  `sessions/{session_id}/cache/{stream_id}/{channel_index}/{start_sample:020}.pcm`
  and store the sample range in `session_audio_cache` (migration `0036`). Cache rows
  have the same tenant/app ownership and `user_ref` as session chunks, participate in
  `stored_bytes` quota triggers, and are written only when rolling correction is enabled.
  The cache is written after a successful live publication; cache write failures are
  best-effort and logged, leaving live audio/transcription unaffected.
- **Bounded correction reads**: correction loads cache metadata, selects the overlapping
  segments for the window plus 2 s padding, validates contiguous coverage and object
  sizes, and slices the exact `[start_ms*16, end_ms*16)` samples. It never downloads or
  decodes the original session chunks on the cache path. If cache is absent, gapped,
  corrupt, or the session has multiple tracks (correction windows carry no track id),
  it falls back to the original full decode, preserving existing results.
- **Reconnect / restart**: reconnecting or replacing the live server restores the track
  from committed chunks and continues writing cache segments from the stored
  `processed_samples` offset; deterministic start-sample keys avoid duplicates. A fresh
  correction worker instance reads the persisted cache from the destination.
- **Deletion and retention**: `delete_recording` / retention pruning include cache object
  keys in `chunk_keys`; `delete_session` returns destination and chunk+cache keys for
  object cleanup; the table cascades with the session and releases stored-bytes quota.
- **Tests (local Postgres + local audio store, no cloud/bulk data)**: `sap-store` tests
  cover cache roundtrip, owner scoping, `user_ref`, deletion keys, and retention pruning.
  `services/sap/tests/correction_cache.rs` covers contiguous WebM/Opus live caching across
  reconnect and server restart, HTTP recording deletion of cache objects, early-vs-late
  window byte equality in a 180 s session, WebM/Opus and PCM cached-vs-fallback WAV and
  correction-span parity, gapped-cache fallback, and fresh correction worker reads.
- **Manual 3-hour measurement (not run here)**: generate a local 3-hour Opus/WebM (and a
  PCM/WAV variant) with `ffmpeg` from a synthetic local source, stream it into a local
  server with rolling correction enabled (30 s windows) using local Postgres and local
  audio storage, and drive correction with the local transcriber setup. Record per-window
  `sap_work_run_seconds` for `class="correction"` (early, middle, late windows), worker
  RSS peak from `/proc/<pid>/status` (`VmHWM`), bytes read per window, and confirm no
  whole-session size/time growth. Use only local files and local services; no cloud or
  bulk corpus data. The issue's 60/540-hour figures remain calculated, not measured.
