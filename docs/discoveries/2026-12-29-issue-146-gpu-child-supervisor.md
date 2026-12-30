# Discoveries — issue #146: GPU child supervisor (`sap-gpu-worker`)

- **Transcribe.cpp 0.6.0 scoring gap (#143)**: the crate exposes model/session
  loading, one-shot/batch/streaming inference, tokenization (`Model::tokenize`), and
  per-token confidence hints in results, but no API to score a supplied text against
  audio (no token log-probability pass or `score`/`rescore` entry point). Adding it
  needs an upstream C API/extension that runs a given token sequence through the
  model and returns token log-probs (including constrained/forced prefix handling for
  Qwen and Cohere), plus Rust binding/types support and parity tests. Estimate roughly
  1–2 weeks for the upstream pass and wrapper, plus a short chain-of-thought/scoring
  API integration in `sap-processing`; this is not verified against a GPU or real
  weights here.
- **One compute per model**: `transcribe-cpp` 0.6.0 serializes compute per loaded
  model via a per-model mutex (one `run`/stream at a time), so the child engine keeps
  one session per model and the parent serializes requests per child slot. Cohere's
  encoder still runs one clip at a time in the library; measuring that cost is a
  hardware follow-up.
- **Crash boundary**: internal checks and CUDA failures abort the native process, so
  the parent never calls the C++ library and instead launches the same binary as
  `sap gpu-child` over a JSON-lines protocol. Transport/EOF/timeout/every process exit
  is treated as a crash; the parent kills and reaps the child, reloads its models,
  records restart duration, and retries batch clips one at a time. A clip that crashes
  twice is failed without a third attempt, and a consecutive-crash circuit breaker
  stops spawning children.
- **No orphan children**: the child exits on stdin EOF and the parent uses
  `kill_on_drop` plus explicit kill/wait on crash, timeout, and shutdown. Tests spawn
  a real fake child (`sap-gpu-test-child`) that exits, calls `abort()`, hangs, and
  crashes on selected clips, and assert the old PID is gone after recovery.
- **No real GPU evidence**: default and `--features engine` tests compile/execute the
  CPU `transcribe-cpp` crate without model weights. Real-model accuracy, Cohere
  encoder timing, VRAM at full load, and CUDA driver behaviour remain manual checks.
