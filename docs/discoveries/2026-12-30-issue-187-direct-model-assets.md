# Direct public-host model assets findings (#187)

- **Hugging Face gzip bytes differ from GitHub for older tinyasr packs**: at pinned HF
  commit `0b8ad96c026b90e3d47e20fa2b3d7b0c87a68239`, 15 of the 38 packs plus
  `tinypar.tpar.gz` (16 archives total) have different compressed sizes/SHA-256 values
  than the same files at the GitHub commit `ded454f` recorded by PR #156 (for example
  `ar.tzf.gz` is 31,288,180 bytes at HF vs 31,288,207 on GitHub, `fa.tzf.gz` 35,815,690
  vs 35,815,700). All 40 PR #156 archives plus the new `tinylid.bin.gz` were verified
  by full download and `gzip` decompression: every existing uncompressed runtime
  SHA-256/size matches PR #156 exactly, and the new tinylid runtime size (4,443,098) and
  SHA-256 (`fd453584...`) were recorded from the verified download. The catalog now pins
  the verified HF compressed values and URLs for the browser/server fetchers, adds
  `tinylid.bin.gz`, and keeps both compressed and runtime hashes. Do not copy GitHub
  compressed hashes onto HF URLs.
- **HF redirects and CORS**: HF `resolve/<commit>/...` URLs redirect to `*.hf.co`
  CDN/Xet hosts. The final responses send `Access-Control-Allow-Origin: *` without a
  `Cross-Origin-Resource-Policy` header. A CORS-mode `fetch` works under a page with
  `COOP: same-origin` + `COEP: require-corp` in Chromium, Firefox, and WebKit; the
  browser tests cover cross-origin mirror fetches with and without those page headers.
  Mirrors must send CORS headers and should expose `Content-Length` and `Retry-After`
  (the latter is not a CORS-safelisted response header).
- **Gzip verification and caching**: the direct resolver downloads and verifies the
  compressed archive, stores those verified bytes in Cache Storage under the canonical
  pinned URL (so mirror switches/offline reuse hit the same entry), then uses
  `DecompressionStream("gzip")` and verifies the unpacked runtime SHA-256/size before
  returning bytes. `.bytes()` accepts either the runtime name (`en-ru-uk.tzf`) or archive
  name (`en-ru-uk.tzf.gz`) and returns unpacked runtime bytes. Cache Storage quota/write
  failures are non-fatal; persistence only calls `navigator.storage.persist()` when the
  caller opts in.
- **Catalog generation and licence metadata**: the SDK catalog is generated from both
  `config/on-device-models.json` and `config/tinyasr-models.json`; `PINNED_MODEL_FILES`
  and built-in metadata derive from it. The `tinyasr` catalog entry carries the packs,
  `tinylid.bin`, `tinypar.tpar`, and the shared VAD file, with per-file licence
  overrides so Silero VAD reads as MIT while tinyasr components remain Apache-2.0.
- **Credential separation**: direct downloads set `credentials: "omit"`, send no custom
  headers, and ignore credential/header-shaped extra options; the proxy resolver keeps
  its bearer/header behavior for sap server requests.
- **Automated validation completed locally**: Bun unit tests cover catalog drift,
  compressed/unpacked checksum failures, 404, 429 retry/exhaustion/mirror fallback,
  offline start and cache hits, cancellation, quota failure, persistence opt-in,
  credential separation, and mirror URL generation for every catalog model/file.
  Playwright direct-asset tests passed in Chromium, Firefox, and WebKit with and without
  COOP/COEP. With `SAP_TEST_PUBLIC_MODELS=1`, all three browsers also downloaded real
  pinned files directly from HF (`parakeet-v3/vocab.txt`, gzipped
  `tinyasr/silero_vad.onnx`) and `download.moonshine.ai`
  (`moonshine-tiny/streaming_config.json`). Full-size public-host model downloads and
  real inference through the direct resolver, plus physical-device validation, remain
  manual follow-ups; the tinyasr WebAssembly runtime files are not shipped in this PR
  and remain for the local-transcription loader (#188).
