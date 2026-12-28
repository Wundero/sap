## Speaker labels, candidate names, and channel settings (issue #52)

- **Candidate names live on the speaker row**: migration `0034_speaker_candidate_names.sql`
  (renumbered after main added 0029-0032) adds
  `speakers.candidate_names text[] NOT NULL DEFAULT '{}'`. Speaker creation accepts an
  optional `candidate_names` list, `GET /v1/speakers/{id}` and `POST /v1/speakers` return
  it, and both SDKs expose it. Matching carries the list on `SpeakerCandidate` and returns
  matched `ResolvedSpeaker` records from `match_speakers`. Candidate names and policy
  speaker settings are bounded (`sap_domain::speakers`): up to 128 names of 128 chars
  (2048 total, no empty or case-folded duplicates), 64 channel entries, 128 label entries
  per map, 100 speaker ids per list, 512 bytes per id or label key, and 128 chars per
  label value.
- **Labels override display names at match time**: `TranscribePolicy.speaker_labels` is
  keyed by the matched speaker's `external_id`; when present it replaces the candidate's
  `display_name` in `Speaker.name` and supplies the resolved label for replacement.
- **Name replacement reuses #45 rewriting**: `sap_processing::name_replace` builds literal
  rules from matched candidate names and runs them before post-processing through
  `text::process` + `apply_utterance_edits`, so text and word timestamps stay aligned and
  later keyterm/find-replace offsets index the final text. Fold-equivalent names shared by
  speakers with different labels are dropped; identity replacements are skipped; keyterm
  annotations are not modified by the pass. `replace_labels_in_transcript` defaults to
  `true` (manual `Default` impl matches serde default).
- **Per-channel settings resolve per field**: session channel jobs carry `channel_index` in
  their policy; `TranscribePolicy::for_channel()` overlays the matching
  `channel_speakers[index]` fields and falls back field-by-field to top-level settings. The
  worker resolves channel settings before ASR, speaker matching, and post-processing. Live
  provisional windows use the top-level session policy only because live windows do not
  match speaker snippets or track a single channel yet.
- **Existing speakers are create-only**: there is no speaker update endpoint, so
  `candidate_names` are set when the speaker is created; changing them on an existing
  enrollment requires delete/recreate or a future PATCH endpoint.
- **SDK generation**: `openapi/public.json` was dumped from the server example and the Zod
  schemas/client regenerated with Bun scripts; `api-types.ts` was updated to match the new
  OpenAPI schemas because `openapi-typescript` is still incompatible with TypeScript 7.1.2.
