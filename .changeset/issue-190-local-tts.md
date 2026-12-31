---
"@sam-audio/client-sdk": minor
---

Add on-device and swappable speech synthesis: neutral `SpeechSynthesizer`/`SpeechChunk`/`VoiceInfo` contracts, a lazy `SpeechRegistry` with language selection, explicit-model priority, licence gating, custom engines, `prefetchVoices`, and a server-free `/local` export; pinned Phonon 31M English as the provisional default via `phonon-tts@0.10.2` in a Web Worker with SHA-256-verified #187 assets, Cache Storage offline prefetch, opt-in WebGPU, and streamed sentence text; configurable Markdown/code/link/emoji cleanup and abbreviation/decimal-safe sentence chunking; a gapless Web Audio `SpeechPlayer` with pause/fade/immediate stop, autoplay-blocked state, and sentence-accurate heard text; plus root-only SAP server `/v1/tts` and clearly caveated browser `speechSynthesis` adapters. Extend the generated model catalog from `config/tts-models.json` with per-voice licence/attribution metadata. Multilingual voices remain a stacked follow-up.
