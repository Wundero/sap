# On-device model loaders (issue #31)

- **Cactus browser distribution**: the browser runtime is the independent Apache-2.0
  `cactus-needle@0.3.0` package (`cactus-needle/browser`), not `@cactus-compute/cactus`
  (which is Python-only). Its browser API is `createWhistle({model, modelSha256, cache,
  abortSignal})`, `Whistle.transcribe(...)`/`stream(...)`, and `Whistle.close()`. Because
  the package is loaded with a dynamic import, browser harnesses and apps must provide the
  packaged worker/wasm assets and an import map or bundler resolution for
  `cactus-needle/browser`.
- **Moonshine 0.1.6 is English-only for streaming**: `sttDependencies` in
  `@moonshine-ai/moonshine-wasm@0.1.6` returns streaming manifests only for
  `tiny_streaming`/`small_streaming` English (`tiny-streaming-en`,
  `small-streaming-en`); `es` is unknown for those architectures. The model enum is numeric
  (`TinyStreaming=2`, `SmallStreaming=4`), streaming uses
  `Transcriber.load({files, modelArch})` + `createStream()`/`addAudio`/`transcribe`, and the
  default WASM build needs COOP/COEP for `SharedArrayBuffer` unless rebuilt single-threaded.
- **Parakeet artifact names and memory**: `parakeet.js@1.4.4` loads URLs (not raw bytes), so
  the SDK downloads verified bytes into blob URLs. The pinned Parakeet v3 int4/int8 hybrid
  repo is `efederici/parakeet-tdt-0.6b-v3-onnx-int4@9828da00...` (`encoder-model.int4.onnx`,
  `decoder_joint-model.int8.onnx`, `vocab.txt`); the older `encoder-model.int4.onnx` name
  does not exist in `ysdede/parakeet-tdt-0.6b-v3-onnx`. `ParakeetModel` has no public
  `close()`, so cleanup releases `encoderSession`/`joinerSession`/`decoderSession` when
  present, clears caches, and revokes blob URLs. WebGPU session compile failures are retried
  with `backend: "wasm"`.
- **Moonshine manifest hashes**: the CDN `quantized_26_07_30` `.ort` files are not
  byte-identical to `moonshine-ai/moonshine-streaming`'s Hugging Face files (different sizes
  and missing `tokenizer.bin`), so the pinned manifest uses SHA-256 digests of the exact
  pinned CDN files. Manifest/schema fields `license` and `attribution` are optional in the
  server model descriptor and default to `null` for older manifests.
- **Tooling**: `openapi-typescript@7.13.0` crashes on the TypeScript 7 runtime API
  (`ts.factory` is gone) when regenerating `api-types.ts`; `openapi/public.json`,
  `zod.ts`, and `generated.ts` were regenerated normally, and the two new fields were added
  to `api-types.ts` manually. `bun install` does not install optional peer dependencies;
  `cactus-needle` is a dev dependency for the browser test, while Moonshine/Parakeet remain
  optional peers for consumers.
- **Streaming finalization**: windowed (Cactus/Parakeet) and Moonshine loaders expose
  `flush()` and accept `finalizeOnEnd: false` for one-frame live calls; batch `transcribe()`
  calls still finalize trailing audio at iterator end. `LocalTranscriptionSession.close()`
  flushes before closing the runtime, and the live controller keeps that session referenced
  through delivery drain so trailing drafts are emitted once their audio is acknowledged.
  The browser fallback test injects an immediately failing WebSocket instead of relying on a
  loopback connection timeout, which was flaky in Firefox CI.
