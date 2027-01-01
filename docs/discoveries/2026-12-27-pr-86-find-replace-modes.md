# Find/replace and premade modes (issue #45, PR #86)

- **Mode resolution happens before ASR and post-processing**: `TranscribePolicy::resolved()`
  merges the selected `pharmaceutical`/`legal` bundle into the effective policy in both
  the worker and live session window paths, so mode prompting/keyterms reach primary ASR
  while merged find/replace rules reach final text post-processing. The merge keeps mode
  keyterms first with exact-equality deduplication, lets request find/replace entries
  override same-key mode entries in place, and lets a request prompt fully replace the mode
  prompt. Unknown modes are rejected with a generic error that lists only accepted modes,
  and the merged effective keyterms/find_replace are validated against the same limits as
  request fields.
- **Shared rewrite helper preserves word consistency**: `sap_processing::rewrite` applies
  char-based `TextEdit` spans to utterance text and words together. Single-word rewrites
  keep word timestamps; multi-word replacements merge covered words with the first word's
  start and last word's end; filler-style deletions remove covered words without retiming
  neighbors. If source words cannot be aligned to the utterance text, the rewrite updates
  text and clears `utterance.words` instead of publishing stale word text. The same
  `remap_offset` helper maps keyterm/find-replace matches into final post-rewrite
  coordinates, so published `keyterms[]` offsets always index final text.
- **Bounded find/replace validation**: `find_replace` is limited to 128 entries, 128
  characters per key or alternate spelling, 128 alternate spellings per entry, 512
  characters per value, and 2048 characters total. Validation errors never echo rule text,
  and the limits are reflected in the OpenAPI schema, generated Zod schema, SDK types, and
  API integration tests.
- **Standalone vs combined offsets**: `find_replace::apply_find_replace` retains the
  pre-redesign contract of reporting pre-rewrite offsets while still updating text/words;
  `postprocess::postprocess_with` is the published pipeline and remaps every match into
  final text coordinates, reporting annotate-only and rewritten matches together.
