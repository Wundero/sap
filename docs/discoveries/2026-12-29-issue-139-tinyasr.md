# tinyasr backend findings (#139)

- **Pinned Apache-2.0 source**: crates.io `tinyasr` 0.1.0 is GPL-3.0-or-later; the
  backend depends on git commit `ded454fb883c967cbb970a866170ada4b7f85fc9` (Apache-2.0).
  The upstream repository carries ~1.3 GiB of model files in git, so a fresh Cargo git
  fetch is heavier than an ordinary crate fetch; the crate pins the exact revision and
  Cargo caches it after first fetch.
- **Pack layout discovered from upstream files**: 38 `.tzf.gz` packs cover 94 model
  language/script codes (75 languages plus regional/script variants). Script handling is
  embedded in the packs: Serbian has `sr` (Cyrillic) and `sr_latn` (Latin), Uzbek has
  `uz-Latn`, `uz-Latin-Russian`, `uz-Cyrl`, and `nn`/`nb` map to Norwegian Nynorsk/Bokmål.
  `config/tinyasr-models.json` canonicalizes `sr_latn` to `sr-Latn` and records both
  gzip and uncompressed checksums/sizes plus YODAS v3/Silero VAD/kotib.ai attribution.
  Upstream README/benchmark lists Sinhala and several languages without published
  results; do not route those until measured.
- **Fetch and runtime verification**: `scripts/fetch_tinyasr_packs.py` only downloads
  selected packs + shared `silero_vad.onnx`/`tinypar.tpar` (empty config is a no-op) and
  verifies both archive and uncompressed SHA-256/size. The backend verifies shared files
  at build and each pack's runtime checksum/size before `Models::load_file`, and rejects
  tampered tar paths/links via the shared `sap_processing::prepare_model_assets` helper
  moved from Candle.
- **Self-referential streaming avoided**: tinyasr's `Session<'m>` borrows `Models`.
  Instead of unsafe/self-referential storage, `open_stream` starts a blocking worker
  that owns `Arc<LoadedPack>` and constructs/uses the session inside the same closure,
  receiving push/finish commands over channels. `BoundAsr`/`FaultIsolatedTranscriber`
  now delegate streaming/model metadata so live sessions can reach in-process backends.
- **Panic isolation in release**: workspace release profile changed from
  `panic = "abort"` to `panic = "unwind"`. `crates/sap-processing/tests/panic_isolation.rs`
  asserts unwind and verifies one panicking call fails while the next succeeds; it was
  run in both debug and release. A process abort/segfault still needs process isolation.
- **Native factory sharing**: `BackendRegistry` holds one factory per `BackendKind`, so
  the server composes a `NativeBackendFactory` dispatching `architecture = "whisper"`
  to Candle and `architecture = "tinyasr"` to the new crate. The example manifest uses
  local/zero-retention compliance and existing audit planning records tinyasr bindings.
- **Unverified without real weights**: real pack loading/transcription accuracy,
  streaming latency, CPU/memory, API responsiveness at the job limit, and 34-language
  measurement are not exercised by this change (unit tests use fixtures/fakes). These
  remain manual follow-up items before #134 routing.
