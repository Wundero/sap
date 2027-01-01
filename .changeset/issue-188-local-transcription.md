---
"@sam-audio/client-sdk": minor
"@sam-audio/client-sdk-react": minor
---

Add the client-only `@sam-audio/client-sdk/local` export with
`createLocalTranscriber`, `prefetchModels`, and shared registry/loader APIs
backed by a tinyasr Web Worker (relaxed-SIMD and single-thread builds plus
optional isolated threading). tinyasr is now the default local model where it
covers the language, with `language: "auto"` via tinylid, `expectedLanguages`,
validated explicit model/language selection, word times, end-of-turn events,
full/live/live-then-full modes, opt-in audio retention, and cleanup. Add a
matching `useLocalTranscriber` React hook, ship the tinyasr WebAssembly assets,
and add `/local` import/bundle guards with a checked size budget.
