# Client SDK capabilities

Status: **implemented foundation.** `@sam-audio/client-sdk` now exposes recordings as the primary resource, with durable checksummed uploads over WebSocket and HTTP, transcript/draft events, audio retrieval, delete/retry, async job and speaker snippet clients, and an opt-in on-device transcription registry. `@sam-audio/client-sdk-react` provides thin React bindings over the same controllers.

## Live session and event client

- Recording creation bootstraps the underlying live session. Callers no longer assemble `session_id`, gateway URLs, and upload endpoints themselves.
- `RecordingObserver` follows `/v1/recordings/{id}/events/stream` with reconnect and durable `after` cursors; `GET /events?after=` is available for polling clients.
- Session endpoints remain for conversation internals but delegate to the same recording upload/stream implementation.

- `LiveRecordingController` and `RecordingObserver` apply durable rolling `correction` events to the provisional transcript using stable utterance/word IDs; final transcripts ignore late corrections. `applyCorrection` is exported for custom clients.

## Async upload, job, and result client

- `RecordingsClient` supports complete file uploads with resumable, checksummed chunks and progress.
- `AsyncJobsClient` covers low-level audio upload, job creation, and job inspection.
- Transcripts distinguish current provisional display from retained final revision history. No client-side transcript editing is exposed.

## Speaker snippets

- `SpeakersClient` creates/lists speakers, adds audio samples, and deletes speakers or samples. Consent and tenancy remain caller responsibilities.

## On-device drafts

- Local transcription is per-recording opt-in and models load lazily through a registry containing tinyasr (default where supported), Cactus Whistle, Moonshine Tiny/Small Streaming, and Parakeet v3. The client-only `@sam-audio/client-sdk/local` export adds `createLocalTranscriber`, `prefetchModels`, a tinyasr Web Worker loader, and the `useLocalTranscriber` React hook; see [local-transcription.md](local-transcription.md).
- `LiveRecordingController` (`client.startLive`) captures microphone PCM through `PcmAudioCapture`, feeds local providers, submits drafts over the recording WebSocket only after the corresponding audio chunks are acknowledged by the server, and automatically sends `server_transcription` when a provider errors or falls behind.
- Unknown/auto languages use tinyasr tinylid (or a detecting model when tinyasr is excluded). Explicit model choices validate language support and fail rather than switching; server-backed live sessions still fall back to server transcription on failure.
- Custom providers may accept PCM segments, PCM streams, or streaming update iterators. Drafts are gated on committed audio.
- Drafts remain untrusted annotations. Final processing may use them as best-effort hints when the recording policy sets `draft_hints: true`.
- Built-in runtime adapters are pinned to `cactus-needle@0.3.0`, `@moonshine-ai/moonshine-wasm@0.1.6`, and `parakeet.js@1.4.4`, with pinned manifests in `config/on-device-models.json`, windowing/memory release, and download progress/cancel/cache. The SDK catalog (`MODEL_CATALOG`) is generated from the JSON configs (including `config/tinyasr-models.json`) with drift tests, licence/attribution metadata, and both compressed/unpacked checksums for tinyasr gzip assets. Real Chromium inference is covered for Cactus Whistle, Moonshine Tiny/Small, and Parakeet v3 when their pinned model paths are provided; desktop browser measurements and remaining physical-phone/WebGPU validation are tracked in [model-loader-gaps.md](model-loader-gaps.md).

## On-device and swappable speech synthesis

- The root client SDK and the server-free `/local` export now define neutral `SpeechSynthesizer`/`SpeechChunk`/`VoiceInfo` contracts, a lazy `SpeechRegistry` with language selection, explicit-model priority, `prefetchVoices`, custom app engines, and fail-fast unsupported language/voice errors. See [local-tts.md](local-tts.md).
- Phonon 31M (English) is the provisional default local engine, pinned from `config/tts-models.json` with SHA-256 verification through the #187 direct resolver and offline Cache Storage reuse. It runs in the `phonon-tts@0.10.2` Web Worker, streams audio with covered sentence text, defaults to CPU (WebGPU opt-in), and is Apache-2.0; Phonon's non-commercial models are never selected and any non-commercial engine requires `acceptNonCommercial: true`.
- The named `moonshine` engine adds Moonshine/Kokoro French, Spanish, Italian, and Brazilian Portuguese voices using pinned `@moonshine-ai/moonshine-wasm@0.1.6` with the same resolver/cache/prefetch/cancellation/lifecycle contracts. Every offered language has confirmed Apache-2.0/MIT Kokoro voice and pronunciation data (licence/source audit in [local-tts.md](local-tts.md)); French `ff_siwis` carries its SIWIS CC BY 4.0 credit. English, Japanese, Mandarin, and Hindi remain excluded from Moonshine pending licence confirmation, and all five candidate defaults are provisional.
- Streamed agent text is joined into sentences (first sentence starts early; abbreviations/decimals are not split) and cleaned with configurable Markdown, code-block, link, and emoji rules. `SpeechPlayer` schedules gapless Web Audio output and supports pause, fade, immediate queued-audio-clearing stop, autoplay-blocked state, and sentence-accurate `heardText`.
- Root-only adapters cover the SAP server `/v1/tts/stream` API with normal SDK auth/cancel and browser `speechSynthesis` as a clearly caveated last resort (some browser voices use the network). `/local` remains free of server code. Default voice listening approval and hardware/listening/timing measurements remain tracked on #190.

## Model hosting

- `createDirectAssetResolver(modelId, options)` downloads pinned catalog files directly from Hugging Face and `download.moonshine.ai` (or custom base URLs/mirrors) without a sap server, sends no sap credentials or custom headers, verifies the compressed download and `DecompressionStream` unpacked tinyasr hashes, reuses Cache Storage offline, handles 429 retry/404/checksum/offline/cancellation errors, supports opt-in `navigator.storage.persist()`, and keeps cache quota failures non-fatal. Browser tests cover Chromium, Firefox, and WebKit with and without COOP/COEP; see [model-loader-gaps.md](model-loader-gaps.md) for host IP visibility and CSP `connect-src` allowlists.
- The server can still proxy models: configure `SAP_MODEL_MANIFEST` and `SAP_MODEL_CACHE_DIR`. The server downloads upstream files once, verifies SHA-256, caches them, and serves range-capable model URLs so client CSP does not need upstream hosts. `createProxyAssetResolver` retains authenticated server-proxy behavior for deployments that need it or that do not want to expose user IP addresses to public model hosts.

## Offline and queued behavior

- Client chunks remain in the durable store until server acknowledgement; WebSocket reconnect resumes from server progress, and HTTP uses the same acknowledgement state. Both transports validate SHA-256 per chunk.
- Successful upload finalization and successful live sync remove the corresponding local durable session; deleting a recording also clears its local durable session when the storage handle is available. Unsynced live uploads retain local data for recovery instead of finalizing a partial recording.
- Model downloads are verified by the server proxy before caching. Client queued work stays separate from untrusted local drafts.

Authentication enforcement is implemented server-side (API keys, OIDC, delegated grants, and short-lived recording capability tickets). The SDK's credential-provider seam (`getAccessToken`, `getHeaders`, `refresh`) supplies HTTP auth, capability ticket minting for uploads and event observation, and authenticated model-proxy reads. Browser WebSockets authenticate with a first-message single-use ticket and reuse/rotate a reconnect token; non-browser WebSocket clients may send the bearer header directly, while query-string, cookie, and subprotocol credentials are rejected.
