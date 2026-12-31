---
"@sam-audio/client-sdk": minor
---

Add the named `moonshine` multilingual local TTS model (`@moonshine-ai/moonshine-wasm@0.1.6`) with Moonshine/Kokoro French, Spanish, Italian, and Brazilian Portuguese voices, selected automatically for those languages while Phonon stays the English default. Pin every Kokoro model/voice/pronunciation asset (including the audited MIT/Apache-2.0 pronunciation dictionaries and SIWIS CC BY 4.0 credit for the French `ff_siwis` voice) in the generated catalog with licence/attribution/source metadata, SHA-256 verification, offline prefetch/cache, lazy runtime loading, cancellation, and cleanup. Extend catalog configs with asset roles/languages/sources and fail generation on missing TTS licence metadata; document that English (CMUdict BSD-2-Clause + unclear OOV model licence), Japanese, Mandarin, and Hindi are not offered. All Moonshine candidate defaults are provisional pending listening approval.
