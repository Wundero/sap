# Discoveries — corpus-v1 end-to-end validation fixes

- **PriMock reference markup**: PriMock TextGrid files contain `<INAUDIBLE_SPEECH/>`
  placeholders alongside `<UNSURE>` and `<UNIN/>`. The acquisition parser previously only
  stripped the latter two, leaving placeholders scored as words and timing failures.
  `parse_textgrid` now strips every `<...>` tag; generated local reference files were
  regenerated for validation.
- **Speaker bounds for known-count selection**: `sap-asr-eval e2e` now sends
  `min_speakers`/`max_speakers` from an item's reference `speaker_count` in the upload,
  session and speaker-match policies. On the real long AMI/PriMock recordings this avoids
  degenerate automatic clustering counts (132 and 26 speakers instead of 4 and 2).
- **Aggregate speaker coverage**: e2e speaker-turn and enrolled-speaker checks compare
  total overlap per mapped reference speaker instead of requiring every short reference
  turn to be individually covered. Optimal one-to-one speaker mapping replaces independent
  max-overlap picks, avoiding spurious duplicate mappings on 4-speaker AMI meetings.
- **Timing check and deletions**: missing output for a reference segment is covered by
  WER, not reported as a timestamp failure; output utterances must still overlap reference
  timing within margin, and long turns tolerate omitted trailing words. Small word-boundary
  jitter (35ms observed on PriMock) is accepted.
