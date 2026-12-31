# On-device TTS findings (#190)

- **Pin and runtime shape**: `phonon-tts@0.10.2` (MIT OR Apache-2.0) exports
  `PhononTTS.load({ lang, model, voices, quant, device, ... })`; `model` must be URLs/
  `ModelSpec` (no raw bytes), and the runtime starts its own module Web Worker. The
  default `PhononTTS` model is `hf://gradium/phonon-31m-en@92741c5b07d085ff840e26fea8ce43110b87852f`.
  The four files used by that checkpoint were downloaded and SHA-256 verified
  (`config.json` 4,634 B, `tokenizer.json` 277,967 B, `default-voice.safetensors`
  256,136 B, `model.q8.gguf` 64,512,352 B) and recorded in `config/tts-models.json`.
  Only Phonon 31M is Apache-2.0; other Phonon sizes and 40M models are CC BY-NC 4.0 and are
  not in the catalog. `device` defaults to CPU in the SDK; WebGPU is explicit opt-in.
- **Verified bytes without a second downloader**: the runtime accepts URLs, so the SDK
  downloads and verifies every pin through the #187 direct resolver (Cache Storage keyed by
  canonical URL, SHA-256/size checked), then hands the verified bytes to `phonon-tts` as
  blob URLs and revokes them after `load()` finishes (all voices are preloaded). This keeps
  offline prefetch reuse in `sap-models-v1` and prevents the runtime from fetching
  unverified URLs. `phonon-tts`'s own `cache` is disabled for those blob URLs.
- **Catalog config**: `config/tts-models.json` is a separate TTS manifest merged by the
  catalog generator; `config/on-device-models.json` remains the server ASR proxy manifest
  and its Rust test expects exactly its four ASR model ids. The generator records
  `voices` (id/name/language/file/licence/attribution/provisional), `defaultVoice`,
  `provisional`, and model licence metadata.
- **SpeechSynthesis has no PCM**: the browser adapter yields external marker chunks after
  each utterance ends (`audio: Float32Array(0), sampleRate: 0, external: true`). The player
  treats external chunks as heard without scheduling Web Audio or waiting for an
  AudioContext autoplay unlock; the adapter itself reports `not-allowed` as
  `autoplay_blocked`, and carries a clear caveat that some browser voices are cloud-backed.
- **Player stop latency**: immediate `stop()` clears all scheduled `AudioBufferSourceNode`s
  synchronously and aborts the producer. Measured in the new tests: Bun unit median
  ≈ 0.02 ms (max ≈ 0.39 ms over 20 runs, 200 queued 1 s sources); headless Chromium median
  ≈ 0.12 ms (max ≈ 0.41 ms, 200 queued 100 ms sources). Tests assert <5 ms (unit) and
  <25 ms (browser).
- **Sentence/cleanup edge cases**: streaming extraction holds a trailing `.` while it could
  still become a decimal or abbreviation, but emits `!`/`?` and completed sentences early.
  Emoji removal can leave a space before punctuation, so cleanup collapses whitespace before
  punctuation. Configuring an object with all switches false returns the text unchanged.
- **Bundling gotcha**: a literal `import("phonon-tts")` caused `bun build` to inline the
  runtime and leave its `new Worker(new URL("./worker.js", import.meta.url))` pointing at
  the SDK bundle path, so the worker failed to start. Using the same non-bundled variable
  specifier pattern as the ASR loaders keeps `phonon-tts` (and its worker/WASM files)
  external; apps provide it via bundler or import map.
- **Real-runtime smoke**: a manual headless-Chromium smoke test loaded the real
  `phonon-tts@0.10.2` package through `loadPhononSynthesizer` with the four pinned model
  files (downloaded from the pinned Hugging Face commit and served locally through the
  #187 resolver). It loaded in ≈ 965 ms, produced the first 1,920-sample (80 ms, 24 kHz)
  chunk in ≈ 85 ms, and streamed real audio with the covered sentence text. This was a
  local smoke, not a committed full-size public-host test.
- **Independent review fixes**: review found and fixes landed for the real SAP TTS
  streaming WAV header (`data` size 0/`0xFFFFFFFF`, previously decoded as zero frames), the
  server adapter sending a placeholder `"default"` voice and overriding
  `SAP_TTS_DEFAULT_VOICE`, Chrome's delayed `speechSynthesis` voices needing dynamic
  language metadata, consecutive identical sentences collapsing in `heardText` (chunks now
  carry per-sentence `textId`), blocked playback with an empty stream never resolving after
  resume, unmatched Markdown emphasis across streamed sentence boundaries, non-commercial
  voice licences not gating an MIT engine, explicit voice without language defaulting to
  the wrong language, browser close not interrupting active/between-sentence streams, and
  string-input sentence streaming ignoring abort signals. A second review pass also caught
  the Phonon loader resetting an explicit non-default voice back to the catalog default in
  `stream()`, server adapter explicit-voice/language selection defaulting to a mismatched
  voice, spurious autoplay-blocked snapshots for contexts that resume normally, and
  downloading unused weight files when a catalog has multiple quants; all were fixed with
  regression tests. The server adapter still yields per completed sentence (it awaits each
  sentence's WAV response rather than incremental PCM parsing), which is documented as its
  latency limitation.
- **Automated validation completed locally**: Bun unit tests cover registry selection,
  explicit-model priority, custom engines, lazy loading/caching, non-commercial gating,
  pinned catalog/voice metadata, Phonon loader options/cleanup/streaming/checksum
  verification, offline prefetch/cache through a fake Cache Storage, `/local` server-free
  bundle boundary, server adapter request/auth/401-refresh/error/cancel/WAV decoding,
  browser adapter voices/caveat/lang/voice/abort/autoplay-block, WAV helpers, and player
  gapless/pause/fade/immediate-stop/autoplay/heard-text/error paths. Playwright Chromium
  covers real Cache Storage offline prefetch/load with the pinned catalog fixture and real
  Web Audio scheduling/stop.
- **Remaining limitations / follow-ups**: real `phonon-tts` weight inference and
  full-size public-host downloads were not run in this unit (loader tests inject a fake
  runtime; browser tests use a fixture catalog through the direct resolver); hardware
  listening, time-to-first-sound/speed/memory on desktop/laptop/phone while STT is loaded,
  WebGPU on real devices, and approval of the provisional default voice remain tracked on
  #190. Multilingual Moonshine/Kokoro French/Spanish and the full pronunciation/licence
  audit are the stacked follow-up; #189 voice-session state machine is not implemented;
  #188 ASR/local transcription APIs were left untouched.
