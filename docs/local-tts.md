# On-device and swappable speech synthesis (#190)

Status: **core and multilingual stacked units implemented.** The client SDK exposes a
neutral `SpeechSynthesizer`/`SpeechChunk`/`VoiceInfo` interface, a lazy TTS registry with
prefetch and custom engines, a verified Phonon 31M English engine, a verified
Moonshine/Kokoro engine for French, Spanish, Italian, and Portuguese, a gapless Web Audio
player, configurable text cleanup/sentence chunking, a SAP-server `/v1/tts` adapter, and a
last-resort browser `speechSynthesis` adapter.

This unit intentionally does **not** include:

- The voice-session state machine for conversational interruption (#189); this unit
  supplies the heard-text reporting and immediate stop it needs.
- Changes to the local transcription APIs being developed in #188.
- Moonshine English or Japanese/Mandarin/Hindi voices (see the licence audit below).

## Exports and `/local` boundary

`@sam-audio/client-sdk/local` contains only server-free on-device APIs and neutral
interfaces: local transcription, `SpeechSynthesizer`, `SpeechChunk`, `VoiceInfo`,
`SpeechRegistry`, `prefetchVoices`, `loadPhononSynthesizer`, `loadMoonshineSynthesizer`,
text cleanup/chunking, WAV decoding, and `SpeechPlayer`. It does not import the SDK
transport, recordings, upload, service-worker, or the server/browser adapters. A unit test
bundles `/local` and checks for the absence of those server pieces.

The root export (`@sam-audio/client-sdk`) additionally exports the server and browser
adapters and all local speech APIs:

```ts
import {
  SpeechRegistry,
  SpeechPlayer,
  createServerSynthesizer,
  createBrowserSpeechSynthesizer,
  BROWSER_SPEECH_PRIVACY_CAVEAT,
} from "@sam-audio/client-sdk";
```

```ts
// Server-free: only /local is needed for local speech.
import {
  SpeechRegistry,
  SpeechPlayer,
} from "@sam-audio/client-sdk/local";

const registry = new SpeechRegistry(); // English Phonon 31M; fr/es/it/pt Moonshine
await registry.prefetchVoices({ language: "fr" }); // caches verified files offline

const synth = await registry.load({ language: "fr" });
const player = new SpeechPlayer();
await player.play(synth, "Bonjour depuis votre appareil.");
```

### Registry selection and licences

- Selection is language-based; an explicit `model` always wins, then language support is
  still validated (no silent wrong-language fallback).
- An explicit voice must exist on the selected engine and match the requested language.
  Unknown languages, models, or voices throw `SpeechSynthesisError` with codes
  `unsupported_language`, `unknown_model`, or `unsupported_voice`.
- Engine and voice metadata include `license`, `attribution`, `licenseUrl` when present,
  and `provisional` where the default has not been listened to/approved yet.
- Non-commercial licences (for example `CC-BY-NC-4.0`) are never chosen by automatic
  language selection. Selecting one explicitly also requires `acceptNonCommercial: true`;
  otherwise `non_commercial_license` is thrown. Only the commercial-licensed Phonon 31M
  (Apache-2.0) English model and the audited Moonshine/Kokoro French, Spanish, Italian,
  and Portuguese models are in the built-in catalog; Phonon's CC BY-NC models are never
  selected.
- Automatic selection picks Phonon for English and Moonshine for French, Spanish, Italian,
  and Portuguese. Naming `model: "phonon-31m"` for French or `model: "moonshine"` for
  English fails with `unsupported_language`; unknown/mismatched voices fail with
  `unsupported_voice` (never a silent switch).
- A custom app engine can be registered lazily (`registry.register({ ..., load })`) or as
  an existing instance/factory (`registry.registerSynthesizer({ ... }, synth)`), with the
  same selection, licence gating, `load`, and `prefetchVoices` behavior.
- `prefetchVoices({ language, model, voice })` selects using the same rules as `load` and
  downloads into cache without starting the runtime.

### Pinned Phonon 31M model

`config/tts-models.json` is the source of truth; `bun run generate:models` writes
`src/model-catalog.generated.ts` (the drift test runs `--check`). The pin is
`gradium/phonon-31m-en@92741c5b07d085ff840e26fea8ce43110b87852f`:

| File | Size | SHA-256 |
|---|---:|---|
| `config.json` | 4,634 | `b5d0f88353638370d94035b7d73d7d6577c0554d78f8d7ecfd40490aae39ae85` |
| `tokenizer.json` | 277,967 | `691a00068fa7b989f2f3e5ae5daa2d1a5bb319f2d5360deafcfb19a8bb6e7936` |
| `default-voice.safetensors` | 256,136 | `dc537478eaadc1a5257fcda2e3501ab81e14c111a5d95a5838f350db2afd0f1a` |
| `model.q8.gguf` | 64,512,352 | `a7d9aad2cd6dc66473f24a08bc6d2939030ef4d751ef82349361fbef3272dbae` |

- Runtime: optional peer/dev dependency `phonon-tts@0.10.2` (MIT OR Apache-2.0), loaded
  via a non-bundled dynamic import like the ASR runtimes so its worker/WASM files stay
  beside the installed package (apps provide it through their bundler or an import map).
  It runs the model in its own Web Worker and streams 80 ms mono chunks at 24 kHz.
- Attribution/licence: Phonon 31M by Gradium (Apache-2.0); default voice is marked
  `provisional` pending human listening approval. `phononAssetLicenses()` and
  `speechModelMetadata()` expose the recorded metadata.
- The SDK downloads and verifies every pinned file with the #187 direct resolver (SHA-256,
  size, Cache Storage reuse, offline prefetch). Verified bytes are exposed to
  `phonon-tts` as blob URLs so the runtime never downloads unverified URLs; the resolver
  cache is the offline source of truth.
- WebGPU is opt-in: generation defaults to `device: "cpu"`; pass `device: "webgpu"` or
  `"auto"` through `PhononLoaderOptions` only when wanted.

### Pinned Moonshine/Kokoro multilingual model

`config/tts-models.json` also defines the named `moonshine` model
(`@moonshine-ai/moonshine-wasm@0.1.6`, MIT, optional peer/dev dependency already used for
transcription). The runtime is loaded lazily through the same non-bundled dynamic-import
pattern, and only when `load()` runs — `prefetchVoices` imports no runtime. The five
Kokoro model files are shared; each language adds only its own pronunciation assets and
voice file.

**Licence/source audit (implementation gate).** A language/voice is offered only when
both the Kokoro voice (Apache-2.0) and its pronunciation data are confirmed Apache-2.0 or
MIT:

| Language | Voice (provisional) | Voice model | Pronunciation data and source | Included |
|---|---|---|---|---|
| French | `kokoro_ff_siwis` | Kokoro-82M, Apache-2.0; `ff_siwis` trained on SIWIS (CC BY 4.0, credit included) | `fr/dict.tsv` from open-dict-data/ipa-dict (MIT); `fr/*.csv` are byte-size-identical to hbenbel/French-Dictionary (MIT) | Yes |
| Spanish | `kokoro_ef_dora` | Kokoro-82M, Apache-2.0 | Moonshine's Spanish rule-based G2P is in MIT code; manifest has no dictionary | Yes |
| Italian | `kokoro_if_sara` | Kokoro-82M, Apache-2.0 | `it/dict.tsv` from CUNY-CL/wikipron `ita_latn_broad` (Apache-2.0) | Yes |
| Portuguese (Brazil) | `kokoro_pf_dora` | Kokoro-82M, Apache-2.0 | `pt_br/dict.tsv` from open-dict-data/ipa-dict (MIT) | Yes |
| English | — | Kokoro-82M Apache-2.0 | Moonshine's dictionary is CMUdict-derived (BSD-2-Clause, not Apache-2.0/MIT), and the English OOV model has no stated Apache-2.0/MIT licence in the TTS data README | No — Phonon remains the English default |
| Japanese, Mandarin | — | — | Moonshine lists MIT, but upstream ipa-dict is reported as CC BY-SA 3.0 (ja) / CC BY 3.0 (zh) | No — unresolved |
| Hindi | — | — | Wiktionary + frequency list (CC BY-SA) | No — disallowed |

Piper voices (per-voice licences) and ZipVoice (licence not stated) are not included.
The Kokoro voice credits are recorded in voice/licence text; notably the French voice
`ff_siwis` carries the SIWIS corpus (University of Edinburgh, CC BY 4.0) credit.

**Pins and offline cache.** Every asset has pinned URL and SHA-256/size metadata in the
generated catalog. Most files point at the archival Hugging Face mirror
`moonshine-ai/moonshine-voice-assets@e318117203f245fda2ca0142db6b8c057d86671c` under
`tts/`. `kokoro/voices/ff_siwis.kokorovoice` and
`kokoro/voices/if_sara.kokorovoice` are absent from that mirror snapshot, so those two
files use the official `download.moonshine.ai` URL and are instead content-pinned by
SHA-256 (any upstream change fails closed). The #187 direct resolver verifies every byte
into Cache Storage; `prefetchMoonshine` downloads only the shared model files plus the
selected language's pronunciation and voice files, and `prefetchVoices` reuses the same
selection. Verified bytes are passed to the runtime with `TextToSpeech.assets(Map)`, so
the runtime makes no network requests and offline loads work after prefetch. The browser
runtime's `load()` starts its worker and `close()` terminates it; when that worker host is
present the SDK runs per-sentence synthesis through it, falling back to the runtime's
main-thread `synthesize()` in Node/minimal hosts. Cancellation is checked between files
and sentences; `close()` stops further sentence synthesis and is idempotent.
`moonshineAssetLicenses()` and `speechModelMetadata("moonshine")` expose the recorded
licence/attribution/source metadata.

## Streaming text, cleanup, and playback

- `streamSpeechSentences()` joins streamed agent chunks into sentences, emits the first
  sentence as soon as it is complete, and does not split common abbreviations
  (`Dr.`, `e.g.`, `St.`, months, initials) or decimals (`3.14`). Code fences are skipped
  before sentence extraction.
- `cleanSpeechText()` / `stream` options accept `cleanup: boolean | SpeechCleanupOptions`
  with independent `markdown`, `codeBlocks`, `links`, and `emoji` switches (all on by
  default). Markdown headings/emphasis/lists/inline-code markers are removed, fenced code
  blocks are skipped, link labels are kept while URLs are dropped, and emoji are removed.
- `SpeechPlayer` schedules `AudioBufferSourceNode`s gaplessly through a gain node. It
  supports `pause()`, `resume()`, `stop()` (immediate by default, clearing every queued
  source and aborting generation), `fadeOut(ms)` / `stop({ fadeMs })`, autoplay-blocked
  state (`state: "blocked"`, `autoplayBlocked: true`) with `resume()` unlocking after a
  user gesture, and sentence-accurate `heardText` reporting for later interruption and
  history correction. External chunks (browser `speechSynthesis`) are reported as heard
  without scheduling PCM and do not wait on an AudioContext unlock.
- Stop latency: the unit test asserts immediate stop clears 200 queued sources in under
  5 ms (measured median ≈ 0.02 ms, max ≈ 0.39 ms in Bun), and the Chromium browser test
  asserts under 25 ms (measured median ≈ 0.12 ms, max ≈ 0.41 ms in headless Chromium).

## Server and browser adapters

- `createServerSynthesizer({ baseUrl | transport, ... })` calls
  `POST /v1/tts/stream` through the normal `SdkTransport` (bearer auth, credential header
  provider, 401 refresh), sends `{ text, language?, voice? }` per sentence, decodes the
  WAV response per sentence into PCM chunks with covered text, surfaces `SdkRequestError`,
  and calls `POST /v1/tts/stream/{request_id}/cancel` on abort. It handles the SAP
  services' streaming WAV header (data size 0 / `0xFFFFFFFF`), and omits `voice` from the
  request when no voice is configured so the server's configured default voice is kept.
  Audio chunks are yielded per completed sentence (the adapter awaits that sentence's WAV
  response rather than parsing incremental PCM), so time-to-first-audio is one sentence of
  synthesis latency on this adapter.
- `createBrowserSpeechSynthesizer()` uses the device's `speechSynthesis` voices as a last
  resort. The Web Speech API exposes no PCM, so it yields external marker chunks after
  each utterance finishes. It exports `BROWSER_SPEECH_PRIVACY_CAVEAT` and exposes the same
  on the synthesizer: some browser voices are cloud-backed, so it is not reliably private
  or offline. Voices/languages are read dynamically (Chrome may populate voices after
  construction), language/voice mismatches fail fast once voices are available, closing
  cancels an active utterance/between-sentence stream, and `not-allowed` surfaces as
  `autoplay_blocked`.
- Direct local downloads from `huggingface.co` still expose the user's IP to the model
  host (see `model-loader-gaps.md`); use mirrors or the server proxy where that matters.

## Verification and remaining work

A manual headless-Chromium smoke test also loaded the real `phonon-tts@0.10.2` package
through `loadPhononSynthesizer` with the four pinned files served locally through the #187
resolver (~965 ms load, first 80 ms / 1,920-sample chunk after ~85 ms, real audio streamed
with covered sentence text). Automated checks cover registry rules, engine/voice licence gating, lazy loading, custom
engines, streaming-first-sentence behavior, cleanup/chunking (including emphasis spanning
streamed sentences), player pause/stop/fade/heard-text (including repeated identical
sentences)/autoplay-blocked-empty-stream state, WAV encoding/decoding (including streaming
data size 0/`0xFFFFFFFF`), server request/auth/refresh/cancel/default-voice omission
behavior, browser adapter behavior (including delayed voices and close), catalog drift,
checksum verification, offline prefetch/cache reuse in Bun and Chromium, and the `/local`
server-free bundle boundary.

Automated checks also cover the Moonshine catalogue licence/source gate, registry
selection for French/Spanish/Italian/Portuguese, explicit-model failures, pinned hashes,
per-language asset selection, lazy runtime loading and disposal, cancellation/error
cleanup, offline prefetch/cache reuse in Bun and Chromium, and a real `0.1.6` runtime
invocation for all four languages when assets are provisioned (local smoke produced
non-empty 24 kHz audio for Spanish, French, Italian, and Portuguese in ~4.2 s total).

Still tracked on #190 and not merge blockers for this unit:

- A person must listen to and approve the provisional default voices (English Phonon 31M
  and the four Moonshine/Kokoro defaults).
- Real-device time-to-first-sound, speed, download size, and memory measurements on a
  desktop, laptop, and phone while speech-to-text is loaded, plus real Phonon WebGPU and
  hardware playback validation.
- Moonshine English pronunciation/licence review and the unresolved Japanese/Mandarin/Hindi
  data licences; these are not offered until confirmed Apache-2.0 or MIT.
