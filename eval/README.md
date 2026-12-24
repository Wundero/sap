# ASR evaluation

`sap-asr-eval` scores recognized words from individual models and the production consensus.
It reports each domain and language separately; word error rate is not comparable across
languages. Timestamps, diarization, and speakers are not scored.

## Workflow

Build the command once:

```bash
cargo build -p sap-asr-eval
```

Acquire the pilot and verify its checksums. Media lives outside git, under the data
directory:

```bash
python3 eval/tools/acquire_pilot.py \
  --spec eval/acquisition/pilot-v1.json --data-dir /srv/sap-eval

target/debug/sap-asr-eval validate --corpus eval/corpus/pilot-v1.json
target/debug/sap-asr-eval fetch --corpus eval/corpus/pilot-v1.json --data-dir /srv/sap-eval
```

Point [models.example.json](models.example.json) at the running model services, then run and
report:

```bash
target/debug/sap-asr-eval run \
  --corpus eval/corpus/pilot-v1.json --data-dir /srv/sap-eval \
  --models eval/models.example.json --output /srv/sap-eval/runs/current.json

target/debug/sap-asr-eval report \
  --corpus eval/corpus/pilot-v1.json --run /srv/sap-eval/runs/current.json \
  --baseline /srv/sap-eval/runs/baseline.json
```

Reports use the `test` split by default; use `--split dev` while choosing settings or
`--split all` for a combined view. `--tolerance 0.005` sets the allowed regression band to
half a percentage point. With no baseline, the report still shows each model and compares
consensus with the best individual model in each group. `--json` emits the aggregate report
as JSON.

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
      "source": {
        "description": "Dataset, archive member, row, or composition description",
        "url": "https://example.org/source"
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
  attribution, and either a direct audio URL or a `source` record for archived or derived
  media. The acquisition specification records the exact pinned source and selection.
- `origin` is `natural` or `composed`. Composed items are joined language turns and are
  scored per turn.
- `reference.kind` is `human_verified` or `model_generated`. Model-generated text is
  excluded from all quality scores and comparisons.
- Optional top-level `coverage` lists expected domains and languages. Reports list every
  expected group with no human-verified item in the selected split.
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

The checked-in `pilot-v1` corpus has 14 short items and exists to exercise acquisition,
scoring, and model wiring. It is too small to decide whether one model is better.

| Domain | Acquired pilot | Terms | Notes |
|---|---|---|---|
| Meetings | 4 AMI segments from two English meetings | CC BY 4.0 | Short speaker turns, two sessions. |
| Misc | 3 FLEURS speakers each for English, French, and Spanish | CC BY 4.0 | Read speech. A composed English/French/Spanish turn recording is included separately. |
| Classrooms | None | — | Prefer lectures with human-checked transcripts and explicit open terms. |
| Therapy | None | — | Include a public sample only with explicit uploader permission. Otherwise omit the group. |

Do not add a recording merely because it is public on a video site. Uploader permission or
an explicit license is required. Automatic captions are never human-verified references.
The AMI rows are fetched through the Hugging Face dataset viewer; FLEURS clips are streamed
from a pinned development archive and converted from float WAV to mono PCM16. Each item's
`source` records those details.
