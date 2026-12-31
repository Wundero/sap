# Moonshine/Kokoro multilingual TTS findings (#190)

- **Licence/source audit was the gate**: Moonshine's code/runtime is MIT
  (`@moonshine-ai/moonshine-wasm@0.1.6`) and Kokoro-82M model/voices are Apache-2.0,
  but Moonshine's top-level `LICENSE` explicitly excludes TTS models and G2P data from
  its MIT default. Per-language Moonshine data READMEs and upstream repos were checked:
  - French `fr/dict.tsv` is open-dict-data/ipa-dict `fr_FR.txt` (MIT); the eight
    `fr/*.csv` files are byte-size-identical to hbenbel/French-Dictionary CSVs (MIT), whose
    `adj/adv/conj/det/noun/prep/pron/verb` sizes match exactly.
  - Italian `it/dict.tsv` is CUNY-CL/wikipron `ita_latn_broad` (Apache-2.0).
  - Brazilian Portuguese `pt_br/dict.tsv` is open-dict-data/ipa-dict (MIT).
  - Spanish has no pronunciation assets in the runtime manifest; its rule-based G2P is
    Moonshine MIT code.
  - English was **excluded**: the English dictionary is CMUdict-derived and CMUdict's
    licence is BSD-2-Clause (not Apache-2.0/MIT), and the English OOV ONNX model has no
    stated Apache-2.0/MIT licence in the TTS data README. Phonon remains the English
    default.
  - Japanese/Mandarin were excluded because Moonshine's data README claims MIT while the
    upstream ipa-dict status reported by the issue is CC BY-SA 3.0 / CC BY 3.0; Hindi is
    Wiktionary + FrequencyWords CC BY-SA. Piper (per-voice licences) and ZipVoice
    (unstated) were not included.
  - Kokoro VOICES.md marks French `ff_siwis` as trained on `<11 h` of the SIWIS corpus
    (University of Edinburgh, CC BY 4.0); the credit is in the voice attribution/licence
    text and model attribution. The other offered Kokoro voices are Apache-2.0.

- **Pins and mirror gap**: `moonshine-ai/moonshine-voice-assets` at commit
  `e318117203f245fda2ca0142db6b8c057d86671c` mirrors the CDN tree under `tts/` with
  `TRANSFER_REPORT.tsv` SHA-256s; all shared Kokoro ORT stages are LFS with known SHA-256
  and size. That mirror snapshot is missing `kokoro/voices/ff_siwis.kokorovoice` and
  `if_sara.kokorovoice` even though the 0.1.6 manifest requests them. They were downloaded
  from the official `download.moonshine.ai/tts/` URLs, verified (522,252 bytes each;
  SHA-256 `4f41b36f02dff8d08368cece329f125c23749af0cf4ea9bac1d9b05bc09d13e1` and
  `726a8cef25b713d114f373f2bf275128728326e4b679d3ce3f5df39c37cd0171`), and are content-pinned
  by SHA-256 in the catalog so any CDN change fails closed. All selected mirrored files
  were downloaded and verified against the pinned SHA-256s/sizes.

- **Runtime asset supply and manifests**: `TextToSpeech.assets(Map<string, Uint8Array>)`
  bypasses Moonshine's CDN downloader completely. Canonical keys come from the wasm
  package's own `ttsDependencies(language, voice)` helper (for example
  `kokoro/prosody.model.ort`, `kokoro/prosody.weights.ort`, `kokoro/decoder.model.ort`,
  `kokoro/decoder.weights.ort`, `kokoro/config.json`, `fr/dict.tsv`, `fr/*.csv`,
  `kokoro/voices/ff_siwis.kokorovoice`). The catalog records asset `role`
  (`model`/`voice`/`pronunciation`), language, licence, attribution, and source so the
  loader downloads only shared files + the selected language's pronunciation + the selected
  voice. The generator and a catalog test fail on any TTS entry/voice/asset missing
  licence/attribution/source or any Moonshine entry not Apache-2.0/MIT.

- **Worker/API shape**: the pinned 0.1.6 `TextToSpeech.load()` starts its module worker in
  browsers and `close()` terminates it; the worker host exposes `synthesize(text)` (used by
  the runtime's `say()` path), while the public main-thread `synthesize()`/`stream()`
  return PCM directly. The SDK loads the runtime lazily only on `load()` (prefetch never
  imports it), streams cleaned sentences through `streamSpeechSentences`, prefers the
  loaded runtime's browser worker host for off-main-thread `synthesize()` (falling back to
  main-thread `synthesize()` in Node), and disposes the handle on close/load failure. Abort
  signals cancel between files and sentences; a single native `synthesize()` call cannot
  be interrupted mid-sentence. `close()` is idempotent and stops further sentence
  synthesis.

- **Real-runtime smoke**: using all 20 pinned assets downloaded to a local directory,
  `loadMoonshineSynthesizer` through the public API produced non-empty 24 kHz audio for
  Spanish (`Hola.`), French (`Bonjour.`), Italian (`Ciao.`), and Brazilian Portuguese
  (`Olá.`) in ~4.2 s total in Bun. This is an opt-in test gated by
  `SAP_MOONSHINE_TTS_ASSETS` (skipped in normal CI without assets); unit and Chromium
  browser tests use an injectable fake runtime with real resolver/Cache Storage.

- **Independent review fixes**: `stream()` now rejects language/voice overrides that
  differ from the loaded selection (instead of validating then ignoring them); every
  Moonshine asset records/inherits the matching licence URL so `moonshineAssetLicenses()`
  exposes it; and in-flight worker synthesis is raced against `close()` so a pending
  worker promise rejects promptly with `closed` instead of hanging.

- **Remaining limitations**: default voice listening approval and real-device
  time-to-first-sound/speed/memory while STT is loaded remain tracked on #190; full-size
  real-runtime browser tests are not committed; Moonshine English/Japanese/Mandarin/Hindi
  remain unoffered pending licence confirmation; #189 voice-session state machine and #188
  transcription changes are untouched.
