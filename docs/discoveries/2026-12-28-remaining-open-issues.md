# Discoveries — remaining open issues (#28, #31, #43)

### Release change workflow (#28)

- **Already fixed on main**: `release-check.yml` passes on current PRs and the
  `knope-dev/action@*` allowlist entry plus the `gh --repo` fix from PR #60 are in
  place. A PR with no change file and no `no-release` label still fails in the
  `Require a change file` job with the intended annotation, not a startup failure.
  No workflow change was needed for this PR.

### On-device model loaders (#31)

- **Real Moonshine/Parakeet inference works with the pinned packages**: running the
  browser tests against the files pinned in `config/on-device-models.json` produced
  plausible transcripts in Chromium, Firefox, and WebKit. Moonshine's default WASM
  build needs `SharedArrayBuffer`, so the test mock server must send COOP/COEP
  headers just like a production host.
- **Parakeet WebGPU mode name**: `parakeet.js@1.4.4` `fromUrls` only enables the
  WebGPU execution provider for `backend: "webgpu-hybrid"` or `"webgpu-strict"`;
  passing `"webgpu"` leaves `executionProviders` empty. The loader now maps its
  public `webgpu` option to `webgpu-hybrid` and still retries `wasm` on failure.
- **Self-hosted ORT WASM assets**: added `BuiltInLoaderOptions.wasmPaths` and
  forwarded it to `parakeet.js` so applications and the browser tests can serve
  ONNX Runtime Web's WASM files locally instead of the package's CDN default.
- **Measured browser baselines**: desktop Chromium, Firefox, and WebKit load and
  batch-inference times are recorded in `docs/model-loader-gaps.md`; Chromium 4x
  CPU throttling is recorded as a coarse older-phone proxy, not a physical Galaxy
  S10-class measurement. Real WebGPU execution remains unvalidated.

### Accuracy measurement corpus tests (#43)

- **Stale mixed-item ID in a test**: `test_acquire_pilot.py` still looked up the
  `mixed-en-fr-es-001` composed item after PR #74 renamed the corpus-v1 item to
  `mixed-en-fr-es-v1-001` to avoid colliding with the pilot manifest's audio path.
  Updated the assertion; the eval tool test suite now passes.
- **Measured pilot baseline committed**: ran Qwen3-ASR-1.7B, Parakeet TDT 0.6B v3
  int8, and Whisper large-v3 int8 through the real model services on the RTX 4090
  host against `pilot-3` and committed `eval/baselines/pilot-v3-measured.json`.
  Test-split ROVER is diagnostic only and did not beat the best single model on this
  pilot (1 better, 5 tied, 2 worse across 8 groups); a dev/tuning corpus is still
  needed to decide the default. The full `corpus-1` acquisition, extra languages,
  noisy/speakerphone items, speaker/timestamp/DER metadata, and clinical audio remain
  unmeasured.
