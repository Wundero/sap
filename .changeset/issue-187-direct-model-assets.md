---
"@sam-audio/client-sdk": minor
sap-server: patch
---

Add a catalog-driven direct model asset resolver for pinned public hosts (with gzip verification, custom mirrors/fallback, Cache Storage/offline reuse, opt-in persistence, 429 retry, clear errors, and licence/attribution metadata), generate the SDK catalog from the JSON configs with drift tests, and pin tinyasr model downloads to Hugging Face commit 0b8ad96 including tinylid.
