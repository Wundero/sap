# ASR evaluation

`sap-asr-eval` scores recognized words from individual models and the production consensus.
It reports each domain and language separately; word error rate is not comparable across
languages. Timestamps, diarization, and speakers are not scored.

## Workflow

Build the command once:

```bash
cargo build -p sap-asr-eval
```

Validate and fetch a corpus. Media lives outside git, under the data directory:

```bash
target/debug/sap-asr-eval validate --corpus <manifest.json>
target/debug/sap-asr-eval fetch --corpus <manifest.json> --data-dir /srv/sap-eval
```

Point [models.example.json](models.example.json) at the running model services, then run and
report:

```bash
target/debug/sap-asr-eval run \
  --corpus <manifest.json> --data-dir /srv/sap-eval \
  --models eval/models.example.json --output /srv/sap-eval/runs/current.json

target/debug/sap-asr-eval report \
  --corpus <manifest.json> --run /srv/sap-eval/runs/current.json \
  --baseline /srv/sap-eval/runs/baseline.json
```

`--tolerance 0.005` sets the allowed regression band to half a percentage point. With no
baseline, the report still shows each model and compares consensus with the best individual
model in each group. `--json` emits the aggregate report as JSON.

A run uses the production HTTP transcribers, `MultiModelTranscriber`, and
`ChunkedTranscriber`. Recording wrappers save each model's output during the same run that
produces consensus, so all scores share the same audio and chunking. A model failure does
not fail an item when consensus succeeds. A failed consensus does fail the item.

Run files contain item-level hypotheses. Do not share them for restricted corpora. The text
and JSON reports contain only aggregate counts and scores.

## Manifest

A manifest is immutable once used as a baseline. Change the version whenever an item,
reference, split, or audio changes.

```json
{
  "schema": 1,
  "version": "pilot-1",
  "items": [
    {
      "id": "meeting-en-001",
      "domain": "meetings",
      "session": "EN2002a",
      "split": "test",
      "access": "public",
      "origin": "natural",
      "audio": {
        "path": "audio/meeting-en-001.wav",
        "url": "https://example.org/recording.wav",
        "sha256": "<64 lower-case hexadecimal characters>"
      },
      "license": {
        "spdx": "CC-BY-4.0",
        "url": "https://example.org/license",
        "attribution": "Required attribution text"
      },
      "reference": {
        "kind": "human_verified",
        "segments": [
          {"language": "en", "text": "Words from the first turn."}
        ]
      }
    }
  ]
}
```

- `domain` is an open label. Existing labels are `meetings`, `classrooms`, `therapy`, and
  `misc`; a new label needs no evaluator change.
- `session` groups clips from the same recording or person. Splits and uncertainty estimates
  use this value.
- `split` is `dev` for choosing settings and `test` for comparisons. Do not put material
  from one session in both.
- `access` is `public` or `restricted`. Public items need a reviewable license URL,
  attribution, and a source URL unless the media is delivered through another documented
  acquisition process.
- `origin` is `natural` or `composed`. Composed items are joined language turns and are
  scored per turn.
- `reference.kind` is `human_verified` or `model_generated`. Model-generated text is
  excluded from all quality scores and comparisons.
- Multiple language-labelled segments represent one recording with different languages in
  separate turns. Insertions are charged to the next reference language, or the previous one
  at the end.

The public manifest only documents accepted license terms. Verify the terms before adding
an item; the validator cannot decide whether a license is suitable.

## Languages

Scoring does not depend on the language list. Normalization composes Unicode, lowercases,
removes punctuation, and joins apostrophes. English additionally folds diacritics; French,
Spanish, and unknown tags keep them. Add a language tag to a reference segment and it works
with this generic profile immediately. Add language-specific rules only when the generic
profile changes the intended comparison, and bump `NORMALIZATION_VERSION` when rules change.

## Corpus sourcing status

Candidates checked while writing the first suite; availability and terms must be rechecked
at acquisition:

| Domain | Candidate | Terms | Notes |
|---|---|---|---|
| Meetings | AMI (`edinburghcstr/ami` on Hugging Face) | CC BY 4.0 | English, multi-speaker meeting segments. Media is packaged in parquet files and needs an extraction step before it can be placed in the data directory. |
| Misc | FLEURS (`google/fleurs`) | CC BY 4.0 | English, French, Spanish read speech. Audio is distributed in language archives; choose clips and record per-file checksums at intake. |
| Classrooms | Not selected | — | Prefer lectures with human-checked transcripts and explicit open terms. |
| Therapy | Not selected | — | Include a public sample only with explicit uploader permission. Otherwise omit the group. |

Do not add a recording merely because it is public on a video site. Uploader permission or
an explicit license is required. Automatic captions are never human-verified references.
