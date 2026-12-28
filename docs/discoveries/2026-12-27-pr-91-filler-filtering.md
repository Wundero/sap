# Optional filler-word filtering (issue #46, PR #91)

- **Runs last in shared post-processing**: `TranscribePolicy.filter_filler_words` defaults
  to `false` and flows through existing policy JSON into async jobs, live session windows,
  and retries. `sap_processing::postprocess` removes fillers from the post-rewrite utterance
  text, applies the same char-based deletion edits to the word list, and then remaps keyterm
  and find/replace matches through both rewrite and deletion edits so published offsets index
  the final text. Deletions that leave a whitespace-only span now attach that whitespace to
  the preceding word's suffix (or the following word at utterance start), keeping
  concatenated word texts equal to the final utterance text.
- **Conservative per-language lists**: Ported `filler_words`/`remove_fillers` cover English,
  Mandarin, Hindi, Korean, Spanish, and French with standalone alphabetic-token removal that
  keeps punctuation and one adjacent whitespace run. Unlisted languages and absent language
  are no-ops. Ambiguous entries with common non-filler senses (`er`, `mm`, `pues`, `hein`)
  and words such as "like" are intentionally absent so meaningful uses such as "ER" and
  "5 mm" are preserved.
- **Matches spanning removed fillers are dropped**: keyterm and find/replace matches whose
  post-rewrite span overlaps a filler deletion are omitted instead of being published with
  offsets that no longer match `value`.
