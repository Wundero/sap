# In-process tinyasr backend

`crates/sap-tinyasr` adds an in-process CPU ASR backend for additional languages.
It implements the shared `BackendFactory` / `AsrStage` / `Transcriber` contracts as
`backend = "native"` with `architecture = "tinyasr"`, alongside Candle Whisper.
The server's native factory dispatches on the manifest's `architecture`
(`whisper` or `tinyasr`). No extra process, container, or network service is used.

## Pinned source and licence

- Dependency: `tinyasr = { git = "https://github.com/dkaraush/tinyasr", rev = "ded454fb883c967cbb970a866170ada4b7f85fc9" }`.
- That commit and its models are **Apache-2.0**. The crates.io `tinyasr` 0.1.0 release is
  GPL-3.0-or-later and must never be used.
- Model catalog: `config/tinyasr-models.json` pins the 38 upstream packs, shared
  `silero_vad.onnx` / `tinypar.tpar` / `tinylid.bin`, download URLs on Hugging Face
  `TelegramMessenger/TinyASR` at commit `0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239`,
  gzip and runtime SHA-256 checksums, sizes, language/script codes, and attribution.
  It records YODAS v3 (CC BY 3.0), Silero VAD (MIT), and the Uzbek model collaboration
  with kotib.ai. The Hugging Face gzip bytes differ from GitHub's for 16 of the older
  archives (identical uncompressed runtime bytes/hashes); the catalog stores the verified
  HF compressed SHA-256/sizes and both runtime SHA-256/sizes. No model URL uses
  `main`, `raw.githubusercontent.com`, or jsDelivr.
- The client SDK generates its browser catalog from this JSON file (and
  `config/on-device-models.json`) and unpacks gzip assets with `DecompressionStream`,
  verifying the compressed download first and the unpacked runtime second.
- The runtime images copy `config/tinyasr-models.json` to `/usr/share/doc/sap/` with
  the project licence texts and `THIRD_PARTY_NOTICES.md`; the catalog is included in the
  generated Rust crate notices and `cargo deny check licenses`.

## Configuring and fetching packs

No model packs are in git and none are downloaded by default. Configure only the packs
you need (all 38 are about 1.4 GiB compressed):

```bash
TINYASR_PACKS=kk-ky,tr-az scripts/fetch-models.sh
# or directly:
python3 scripts/fetch_tinyasr_packs.py --packs kk-ky,tr-az --dest docker/models/tinyasr
```

The fetch script downloads only the selected packs plus the shared VAD/optional tinypar,
validates manifest entries as single safe path components, caps downloads to declared
compressed/uncompressed sizes while streaming, verifies both gzip and uncompressed
SHA-256 and sizes, and publishes files atomically. With no `TINYASR_PACKS` (or an empty
value) `scripts/fetch-models.sh` does not invoke Python and downloads nothing. To build a verified artifact
for the existing model weight cache, add `--archive path/to/tinyasr-packs.tar`; this
creates a deterministic tar of only the fetched files and prints its SHA-256 for the
manifest's `[weights]` checksum. Package for S3/the model cache as that tar (or point a
test/fixture at a directory with the same files).

Example manifest: `config/tinyasr-model.example.toml`. Replace the weight URI/checksum
with the archive you published, list only languages present in the packaged packs in
`capabilities.languages`, and keep `[license]` Apache-2.0/YODAS attribution plus
`[compliance]` local/zero-retention/non-foreign defaults. Validation at startup rejects
manifest languages that the packaged packs cannot serve; existing pipeline compliance
filtering and model audit records include the tinyasr binding, checksum, purpose, and
request language.

## Language and script selection

Importing a pack never loads all packs. A request's language picks a pack from the
packaged/configured set, packs load lazily after their runtime SHA-256 is checked, and
`SAP_TINYASR_MAX_PACKS` (default 1) bounds how many loaded packs stay in memory. Evicted
packs stay valid for in-flight calls through `Arc` references. Checksum/model loading
happens outside the global cache lock; concurrent requests for the same new pack share
one single-flight load while requests for already cached packs proceed concurrently.

- A missing or blank language returns an error asking for an explicit language and
  listing the languages of the packs actually present.
- Unknown or unconfigured languages return a clear error naming the requested tag and
  the available choices.
- Script variants are resolved and reported as requested: for example `sr-Latn` selects
  the Latin Serbian model and returns `sr-Latn`, `sr-Cyrl` maps to the pack's Serbian
  model and reports `sr-Cyrl`, `uz-Cyrl` returns `uz-Cyrl`, and `uz` resolves to the
  pack's first variant (`uz-Latn`). `nn`/`nb` aliases select Nynorsk/Bokmål.
- Requests must name exactly one language; multiple-language hints are rejected here
  until language detection (#133) and routing (#134) pass one chosen language.

Both whole-file transcription and streaming are exposed: `Transcriber::transcribe`
uses tinyasr's chunked full-context `Transcription`, and `supports_streaming` /
`open_stream` drive tinyasr's stateful `Session`. Stream events map commits to
`StreamEvent::Final` + `TurnEnd` and open/tail words to `Partial`; `Eou` diagnostics are
ignored. `BoundAsr` and `FaultIsolatedTranscriber` delegate streaming and metadata so
live routing (#148) can use the backend through the existing traits. #134 owns the
route table; it can use manifest `capabilities.languages`, the backend's language
validation, and streaming capability without backend changes.

## Concurrency, limits, and crash safety

| Environment variable | Default | Purpose |
| --- | ---: | --- |
| `SAP_TINYASR_CONCURRENCY` | 1 | Max in-flight blocking transcription jobs plus active live streams |
| `SAP_TINYASR_QUEUE_TIMEOUT_MS` | 30000 | Max queue wait and stream-open timeout before a retryable error |
| `SAP_TINYASR_THREADS` | 1 | tinyasr worker threads per loaded pack |
| `SAP_TINYASR_MAX_PACKS` | 1 | Loaded pack LRU bound (~120 MiB RAM per pack) |

Inference runs in `tokio::task::spawn_blocking` (blocked by the concurrency semaphore
and queue timeout in `FaultIsolatedTranscriber`) with `catch_unwind` inside the
blocking task. A panic evicts that pack and becomes a `TranscribeError`; the next
request can reload it. Streaming sessions acquire the same concurrency permit with the
queue timeout, fail if opening the stream exceeds that timeout, and keep the permit for
the session lifetime (released on `finish` or drop), so unbounded live sessions cannot
exhaust the blocking pool. A session uses a dedicated blocking worker that owns the
shared `Arc<LoadedPack>` and its borrowed tinyasr session, so no unsafe self-reference
is needed. `last_first_text_ms` is reset on each `push_pcm` and on `finish` to match the
streaming trait contract. The workspace release profile now uses `panic = "unwind"` so panic isolation
works in release builds too; process aborts, segfaults, or runtime bugs that corrupt
global state still require process/sidecar isolation.

## Manual verification still required with real weights

No real pack weights are included in CI or this change. Unit tests cover catalog
metadata/checksums, language/script resolution, LRU cache behavior, transcript/event
mapping, artifact extraction, wrapper delegation, release panic isolation, and
missing/corrupt artifact errors using fixtures/fakes. Before routing languages to
tinyasr (#134/#148), run with real packs:

1. Fetch two packs (for example `kk-ky` and `tr-az`), build the tar, publish/verify its
   SHA-256 through the S3 weight cache, and transcribe a short known clip in each
   language/script; confirm punctuation, word times, and `sr-Latn`/`uz-Cyrl` output.
2. Run `cargo test --release -p sap-processing --test panic_isolation` and a real
   release-build run to confirm a model panic fails only one segment while sap stays up.
3. Measure API latency while tinyasr runs at its job limit, plus CPU speed and peak
   memory per pack (the `sap-processing::benchmark_transcriber` hooks can help).
4. Measure accuracy/CPU/memory for each of the 34 languages with test data. Keep
   Sinhala and other languages with no published/measured results out of routes until
   measured, then compare with Omnilingual (#138) using only `tuning` + `dev` data.
