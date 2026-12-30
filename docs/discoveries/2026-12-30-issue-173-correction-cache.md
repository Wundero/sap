# Discoveries — issue #173: rolling correction audio cache

- **Derived audio cache**: live tracks write decoded mono 16 kHz `i16` PCM into the
  session destination under
  `sessions/{session_id}/cache/{stream_id}/{channel_index}/{start_sample:020}.pcm` and
  store sample ranges in `session_audio_cache` (migration `0037`). Cache rows share the
  session tenant/app ownership and `user_ref`, participate in `stored_bytes` quota
  triggers, and are only written when rolling correction is enabled.
- **Merge coordination**: migration was renumbered from `0036` to `0037` because
  `0036_track_echo.sql` is reserved by PR #178; keep `0036` for track echo and `0037`
  for this cache when merging both branches.
- **Coalesced segments**: live PCM is buffered per track and sealed into ~10 s segments
  (or overwritten as the current open tail on completed turns) rather than creating one
  object/row per 250 ms publish. On reconnect/restart, the live track reads the existing
  cache end from Postgres, replays committed chunks, backfills any unflushed tail into
  the open segment, and continues from `processed_samples`. Cache write failures disable
  further cache writes for that track without affecting live transcription.
- **Bounded correction reads**: correction determines the session's tracks from
  `session_audio_cache`, `session_chunks`, and provisional transcripts; multi-track
  sessions fall back to full decode because correction windows carry no track id. For a
  single track it queries only cache rows overlapping the window plus 2 s padding in SQL
  (`list_session_audio_cache_range`), requires contiguous coverage through the exact
  requested `end_sample` (no tail clamping/truncation), validates each object's byte
  length, and slices the exact `[start_ms*16, end_ms*16)` samples. Missing/gapped/
  corrupt/missing-tail cache falls back to the original full decode for parity.
- **Lifecycle and patient data**: `delete_recording` / retention pruning include cache
  object keys and lock the session row `FOR UPDATE` before collecting keys so a racing
  cache insert cannot leave an orphan; `delete_session` returns cache+chunk keys for
  cleanup; `complete_assembly` deletes the track's cache rows atomically, returns their
  object keys to the worker for deletion, and releases stored-bytes quota. The table
  cascades with the session and has no Postgres audio bytes.
- **Tests (local Postgres + local audio store, no cloud/bulk data)**:
  - `sap-store`: cache roundtrip/ownership/`user_ref`, quota accounting, late-cache
    deletion lock ordering, assembly cache deletion + returned keys, retention pruning.
  - `services/sap/tests/correction_cache.rs`: contiguous WebM/Opus live caching across
    reconnect/server restart with ~10 s coalesced segments, HTTP recording deletion,
    early-vs-late window byte equality in a 180 s session, WebM/Opus and PCM
    cached-vs-fallback WAV/span parity, gapped/missing-tail/corrupt/multi-track fallback,
    live audio continuing on cache write failure, and fresh correction worker reads.
- **Synthetic 3-hour-scale measurement (run locally, debug build, no real model
  weights)**: ignored test `three_hour_synthetic_cache_measurement` seeds 1,080 10 s
  cache rows (3 h) referencing one shared 320 KB PCM object in local storage and uses a
  fake capturing transcriber that receives the 30 s WAV (no ASR model/GPU/S3). Measured:
  - seed 1,080 rows: 3.08 s
  - early 30 s window: process 39.4 ms, SQL metadata query 0.84 ms (3 window rows),
    4 object reads, 1,280,000 bytes read, RSS 24,980 KB -> 28,684 KB
  - mid 30 s window: process 33.8 ms, SQL metadata query 0.73 ms, 5 object reads,
    1,600,000 bytes read, RSS 28,684 KB -> 31,500 KB
  - late 30 s window: process 32.2 ms, SQL metadata query 0.78 ms, 5 object reads,
    1,600,000 bytes read, RSS 31,500 KB -> 32,116 KB
  These are local synthetic numbers (debug build, shared object key, fake transcriber);
  per-window work/bytes stay window-sized rather than session-sized.
- **Remaining manual real-model measurement (not run here)**: on a real local server
  with the actual ASR/GPU pipeline and local S3-compatible storage, stream a 3-hour
  locally generated Opus/WebM (and PCM/WAV) session with rolling correction windows,
  and record `sap_work_run_seconds` for `class="correction"` (early/mid/late), worker
  `VmHWM`, bytes read per window, and per-window time with real model inference. Use only
  local files/services and no cloud or bulk corpus data. The issue's 60/540-hour figures
  remain calculated, not measured.
