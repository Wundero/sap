# Discoveries — issue #175 review fixes

- **Folded sounds-like targeting**: `keyterm_sounds_like` now folds keyterm vocabulary
  and trimmed `find_replace` key/value with the same Unicode lowercase folding used by
  transcript span matching (`sap_processing::text::fold`), and returns the actual
  vocabulary spelling as `term`. Previously exact `==` comparisons silently dropped
  casing/whitespace variants (for example a `" cbt "` rule against a `"CBT"` keyterm)
  or could pick the wrong target. Spellings are trimmed, folded against the target to
  skip case-only self-maps, and deduplicated.
- **Sounds-like capability and ambiguity**: when a model supports vocabulary but not
  the Parakeet PKVB extension, `plan_biasing` now appends a count-only warning instead
  of silently dropping `sounds_like` entries. If the same folded spelling maps to two
  different keyterms, all instances are refused (not arbitrarily ordered into one
  unconditional replacement) with a count-only ambiguous-spelling warning; duplicate
  mappings to the same keyterm are deduplicated silently.
- **Error payload redaction**: `engine_error` now passes native error messages through
  `sanitize_engine_error_message`, replacing configured keyterm, sounds-like term/
  spelling, prompt, and hint text with `[redacted]`. Native transcribe-cpp logging is
  also disabled in the GPU child. A unit test asserts policy text is absent from
  sanitized errors.
- **Remaining silent fork drops**: the fork's 12-SentencePiece-piece term limit and
  unwritable-character skips happen inside native code with no structured count API;
  because native logging is disabled they remain silent and are documented explicitly
  in `docs/asr-pipeline.md`. Worker-side count/byte/sounds-like limits warn as before.
- **Live behavior documentation**: stateful WebSocket live streaming ignores keyterms
  and prompts with warnings; windowed live sessions use the configured model path and
  apply keyterms/prompts (with the model's normal ignored warnings), now stated in
  `docs/asr-pipeline.md` and `docs/platform-configuration.md`.
