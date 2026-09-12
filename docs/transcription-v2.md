# Transcription V2

This document covers the V2 delta over the asynchronous batch pipeline: the new
request fields, their merge semantics, multi-channel diarization, speaker-name
replacement, filler filtration, and the finalize post-processing order.

Everything here is the implemented behavior. The authoritative types live in
`crates/sap-core/src/types.rs`; the finalize passes live in
`services/finalize-worker/src/{postprocess,find_replace,modes,annotate,filler}.rs`;
name replacement lives in `services/speaker-label-worker/src/name_replace.rs`.

For the base pipeline (preprocess, diarize, transcribe, align/merge, escalate,
speaker label, finalize) see [docs/architecture.md](architecture.md).

---

## Request fields

`TranscriptionRequest` (`crates/sap-core/src/types.rs`) carries these V2
additions. All are optional and `#[serde(default)]`; a V1-minimal payload with
only `audio_path` and `webhook_url` still parses, and the V2 fields fall back to
their defaults.

| Field | Type | Default | Meaning |
|---|---|---|---|
| `num_speakers` | `{ "min": int|null, "max": int|null }` | absent | Speaker-count bounds (see below). |
| `keyterms` | array of `"TERM"` or `{ "keys": ["a","b"] }` | absent | Recognition biasing terms. |
| `prompt` | string | absent | Scene-setting context fed to `asr-primary`. |
| `find_replace` | array of entries | absent | Post-processing rewrite/annotation directives. |
| `mode` | string | absent | Premade bundle selector, one of `pharmaceutical` or `legal`. |
| `filter_filler_words` | bool | `false` | Remove filler words from the final transcript. |
| `speaker_labels` | map (string -> string) | absent | Speaker-id -> output-label overrides. |
| `replace_labels_in_transcript` | bool | `true` | Rewrite spoken candidate names to their resolved label. |
| `channel_speakers` | array of per-channel objects | absent | Per-channel speaker config; index equals channel number. |

### `num_speakers`: min/max bounds

The V1 plain-integer `num_speakers` is replaced by an object:

```json
{ "min": 2, "max": 4 }
```

`min` is an inclusive lower bound (`null`/absent means no constraint). `max` is
an inclusive upper bound (`null`/absent means auto-detect). The legacy V1
integer form is deliberately rejected: there is no alias or untagged tolerance.
Sending `"num_speakers": 3` fails deserialization.

The bounds flow to the diarizer as `min`/`max` arguments. In multi-channel mode,
`channel_speakers[i].num_speakers` overrides the top-level `num_speakers` for
channel `i` (see [Multi-channel diarization](#multi-channel-diarization)).

### `keyterms`: plain and grouped

Each entry is one of two shapes, discriminated by `#[serde(untagged)]`:

```json
"keyterms": [
  "CBT",
  { "keys": ["ADME", "absorption distribution metabolism excretion"] }
]
```

- **Plain** `"CBT"` parses to `KeytermEntry::Plain`. It recognizes and reports
  itself.
- **Group** `{ "keys": [...] }` parses to `KeytermEntry::Group`. Every key is a
  matching variant, and all bias toward a single canonical output spelling.

The **canonical** form is the longest variant; ties keep the later of the
longest. For the group above, the canonical output is
`"absorption distribution metabolism excretion"`, while `"ADME"` is still a
matching input. A plain entry is its own canonical.

Any value that is neither a string nor a `{ "keys": [...] }` object is a
deserialization error.

### `prompt`

Free-form context (e.g. `"A medical review meeting."`) fed to the primary ASR
model at transcription time. When a premade `mode` is also present, the user
`prompt` fully replaces the mode's prompt (never concatenated). See the merge
table below.

### `find_replace`

An array of entries applied as a post-processing pass:

```json
{ "key": "CBT", "value": "cognitive behavioural therapy", "replace": true, "keys": ["see BT"] }
```

| Field | Type | Default | Meaning |
|---|---|---|---|
| `key` | string | required | Canonical term to detect. |
| `value` | string | required | Replacement (or display) text. |
| `replace` | bool | `false` | `true` rewrites matched spans to `value`; `false` annotates only. |
| `keys` | array of string | `null` | Alternate spellings that also match. |

When `replace` is `false` the transcript text is left untouched but the match is
still recorded in the segment's `keyterms` with `value` as the display text.

### `mode`

A plain string, one of `pharmaceutical` or `legal`. It is **not** a Rust enum:
the accepted set is the `PREMADE_MODES` constant in `types.rs`, validated at the
gateway at request-accept time. An unknown mode is rejected with `400` before
the job is created.

### `filter_filler_words`

Boolean, default `false`. When set, filler words are removed from the final
transcript as the last post-processing step. See
[Filler filtration](#filler-filtration).

### `speaker_labels`

A map keyed by the enrollment **`user_id`** (not a UUID speaker id), mapping to
the desired output label:

```json
"speaker_labels": {
  "alice": "Clinician",
  "bob": "Patient"
}
```

These overrides apply after speaker matching: when a cluster matches an enrolled
speaker, the override label replaces the resolved label (which would otherwise
be the speaker's `display_name`). The map key is the `user_id` of the enrolled
speaker.

### `replace_labels_in_transcript`

Boolean, default `true`. Only meaningful with an `in_cluster` speaker source.
When true, spoken candidate names are rewritten to the resolved label. See
[Name replacement](#name-replacement).

### `channel_speakers`

An array where index equals the zero-based channel number:

```json
"channel_speakers": [
  { "speaker_source": { "type": "in_cluster", "ids": ["spk-1"] },
    "num_speakers": { "min": 1, "max": 3 },
    "speaker_labels": { "alice": "Clinician" } }
]
```

Each element mirrors the top-level speaker knobs (`speaker_source`,
`num_speakers`, `speaker_labels`) and, when present, takes precedence over the
top-level config for that channel.

---

## Merge semantics (premade modes)

A `mode` selects a static bundle of prompt, keyterms, and find/replace entries
assembled in the finalize worker. Bundles are in-code static data in
`services/finalize-worker/src/modes.rs` (not TOML files). The merge rules are:

| Field | Mode value | User value | Merged result |
|---|---|---|---|
| `prompt` | mode prompt | user prompt | User value **fully replaces** the mode prompt. Never concatenated. If the user sends none, the mode prompt is used. |
| `keyterms` | mode entries | user entries | Union, **mode entries first**, then user entries not already present. Dedup is by **exact equality only**: a plain string equals only itself; a `keys` group equals another only when their `Vec<String>` are equal element-wise in order. Near-duplicates (same keys, different order) are kept. |
| `find_replace` | mode entries | user entries | Merged as a map keyed by `key`. A user entry with the same `key` **completely overrides** the mode entry in place (value, replace, and keys win wholesale), preserving the mode entry's position. Mode-only keys pass through. User-only keys are appended after the mode entries. |

When several mode entries share a `key`, only the first is overridden. Mode
bundles do not contain duplicate keys, so this is a documented edge rather than
an observed case.

The merged inputs come back as `MergedRequest` with each field `None` when its
merged list is empty, so the finalize pipeline skips the corresponding pass
outright.

---

## Finalize post-processing order

`services/finalize-worker/src/postprocess.rs` runs one coherent pipeline over the
finalized segments, before dominant-language/duration/assembly. Per segment, in
order:

1. **Keyterm detection** (`annotate::detect_keyterm_matches`) on the
   **pre-rewrite** segment text. Annotation only, never rewrites. Reports
   `key = canonical`, `value = canonical`, `confidence = 1.0`,
   `replaced = false`.
2. **Find/replace rewrite** (`find_replace::process_segment`) rewrites the
   segment text and returns matches whose offsets index the original,
   pre-rewrite text.
3. **Filler removal LAST** (`filler::remove_fillers`), only when
   `filter_filler_words` is true.
4. **Offset remap** (`annotate::assemble_matches`) merges keyterm matches and
   find/replace matches and remaps every offset into the **final published
   text**, applying the rewrite edits first, then the filler deletions.

The result is written to `segment.keyterms`: `Some` of the merged matches when
any exist, `None` otherwise (a V1-safe output shape).

### Matching model

Matching is **literal**, case-insensitive via Unicode lowercase folding
(`char::to_lowercase`, scalar by scalar). At each scan position the longest
matching rule wins; ties break by rule order. Spans never overlap. Offsets are
Unicode scalar (char) indices, `end` exclusive.

There is **no fuzzy matching**: every match reports `confidence = 1.0`.

---

## Filler filtration

`services/finalize-worker/src/filler.rs` removes disfluencies from the final
text. Matching is case-insensitive (same Unicode fold as the detect engine);
list entries are stored lowercase.

A filler is removed only as a **standalone word**: a maximal run of alphabetic
characters delimited by whitespace, text boundaries, or punctuation. It is never
stripped as a substring of a longer word, so `"umbrella"` and `"humble"` survive
while `"um"` does not.

Removal drops the filler token plus one adjacent whitespace run (the trailing
run when present, otherwise the leading run), so no double spacing results.
Punctuation is preserved.

Per-language lists:

| Language | Filler words |
|---|---|
| `en` / `eng` | um, uh, erm, er, hmm, mm, uhh, umm |
| `zh` / `cmn` | 呃, 嗯 |
| `hi` | um, अम् |
| `ko` | 음, 어 |
| `es` / `spa` | eh, mmm, pues |
| `fr` / `fra` | euh, hein |

Any language without an explicit list uses `CROSS_LINGUAL_DEFAULT`, which is an
**empty** list. Unlisted languages are left untouched, never over-filtered.

---

## Multi-channel diarization

Multi-channel support is triggered only by genuinely multi-channel audio.

- **Preprocess** (`services/preprocess-worker/src/handler.rs`) reads the channel
  count via `read_channels`. Only when the audio has more than one channel does
  it split the recording into one mono WAV per channel under
  `{shared_volume}/{job_id}/channels/ch_{i}.wav` and populate a per-channel
  diarization target list. Mono audio with a `channel_speakers` list is
  **ignored**; `channel_speakers` is never forced.
- **Diarize** (`services/diarize-worker/src/handler.rs`) diarizes each channel's
  WAV independently and namespaces the turns as `ch{i}_{speaker}`, tagging each
  turn `channel = Some(i)`. Single-channel audio keeps the original
  `speaker` naming with `channel = None`.
- **Align/merge** (`services/align-merge-worker/src/merge.rs`) sorts turns
  channel-then-start, and merged `Segment`s carry the turn's `channel`.
- **Speaker label** (`services/speaker-label-worker/src/handler.rs`) partitions
  segments by channel when `channel_speakers` is present and segments carry a
  channel. Each channel resolves its effective config as
  `channel_speakers[i]` fields when present, else the top-level message fields,
  else the "none" tier. Segments missing a channel (mixed input) are treated as
  the "none" tier.

Per-channel speaker counts come from `channel_speakers[i].num_speakers`,
falling back to the top-level `num_speakers`.

---

## Name replacement

`services/speaker-label-worker/src/name_replace.rs` rewrites in-transcript
mentions of matched speakers' candidate names to their resolved labels. It runs
only in the speaker-label worker, and only when `replace_labels_in_transcript`
is `true` (the caller gates invocation).

- Each candidate name of a matched enrolled speaker becomes one rewrite rule:
  detect the name (case-insensitive) and replace it with the speaker's resolved
  label (the `speaker_labels` override when present, otherwise the enrolled
  `display_name`).
- **Ambiguity**: when the same fold-equivalent candidate name is owned by two
  resolved speakers whose labels differ, that name is dropped entirely and is
  not rewritten. A name shared by equally-labeled speakers is kept (the
  replacement is a no-op).
- Identity replacements (replacement equals the candidate name,
  fold-equivalent) are skipped.
- This pass is **text-only**: it touches `segment.text` and never modifies
  `segment.keyterms`. It does not add keyterm annotations.

---

## Response changes

Two fields were added to `Segment` (`types.rs`):

- `channel`: zero-based channel the segment came from; `null`/absent for
  single-channel audio.
- `keyterms`: array of `KeytermMatch` for keyterm and find/replace hits in the
  segment; absent when there are none.

`KeytermMatch`:

```json
{
  "key": "CBT",
  "value": "cognitive behavioural therapy",
  "start_index": 0,
  "end_index": 11,
  "confidence": 1.0,
  "replaced": true
}
```

`start_index`/`end_index` are char offsets into the final published segment
text, `end_index` exclusive. `replaced` is true when the match was rewritten to
`value`. `confidence` is always `1.0` for these literal matches.

---

## Deviations from the plan/PRD

The implementation diverges from the Phase 18 plan and the transcription V2 PRD
in these documented ways:

- **`mode` is a validated string, not an enum.** The accepted set is the
  `PREMADE_MODES` const array (`["pharmaceutical", "legal"]`), checked at the
  gateway. There is no Rust enum over modes.
- **No fuzzy matching.** The detect engine is literal and case-insensitive; every
  match reports `confidence = 1.0`. There is no scoring or fuzzy threshold.
- **Name replacement does not emit keyterms.** It is text-only and leaves
  `segment.keyterms` untouched.
- **`channel_speakers` is not forced.** It is honored only for genuinely
  multi-channel audio; a mono recording with a `channel_speakers` list is
  ignored, and no per-channel split happens.
- **`speaker_labels` is keyed by `user_id`**, not by a UUID speaker id. The
  override map is consulted using the enrolled speaker's `user_id`.
- **Mode bundles are embedded static data**, not TOML files. `modes.rs` holds the
  bundles in code; no file parsing is involved.

## Related specifications

- [prds/transcription-pipeline-v2.md](../prds/transcription-pipeline-v2.md): async transcription V2 PRD.
- [plans/18-transcription-v2.md](../plans/18-transcription-v2.md): transcription V2 implementation plan.
