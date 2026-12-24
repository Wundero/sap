# ASR evaluation corpus and test suite

## Intent

Provide a repeatable way to measure recognition of words by individual ASR models and by the
weighted consensus, across English, French, and Spanish audio from meetings, classrooms,
therapy sessions, and miscellaneous sources. The suite must make hidden regressions visible
without making normal development depend on restricted recordings or model hardware.

## Scope

The first version scores words only. Timestamp accuracy, diarization, and speaker
attribution are out of scope.

Results are reported by language and domain. Word error rate is not comparable across
languages, and one aggregate score would hide regressions in a smaller group. Consensus is
compared with each individual model and with the best individual model in every group.

The required corpus is openly licensed and obtainable by anyone. Restricted recordings may
be scored separately but never block normal development. Therapy audio is best-effort: a
sample is included only when its uploader grants suitable terms, not merely because it is
publicly viewable. Otherwise that group is omitted and reported as missing.

## Corpus

Audio stays outside git. A versioned manifest records source and checksum, license and
attribution, transcript provenance, language-labelled reference segments, recording and
session identity, split, and whether clips were naturally recorded together or composed.

Reference text is `human_verified` or `model_generated`. Model-generated text may be used to
check wiring, but is excluded from quality scores and regression comparisons. Changing an
item, its reference, or its split requires a new corpus version.

Splits are made by recording or person. A session is the unit for uncertainty estimates so
that many words from one long recording do not look like independent evidence.

Mixed-language tests contain separate language turns. Composed mixed recordings are labelled
as composed. Language attribution is derived from the word alignment, so no timestamps are
required: reference tokens carry their segment's language, and insertions are charged to the
nearest reference segment.

## Scoring

Each language has versioned text-normalization rules. They are independent of the voting
normalizer in `sap-processing`. Scoring aligns normalized tokens with a minimum-edit
alignment and counts substitutions, deletions, and insertions.

Reports show counts, word error rate, and a session-cluster bootstrap interval. Comparisons
use paired bootstrap samples over the same sessions. A manual run compares against an
explicit baseline and identifies clear improvements, clear regressions, and changes that are
too uncertain to classify. A run never modifies a baseline.

## Running the pipeline

The runner configures the production HTTP model clients, weights, `MultiModelTranscriber`,
and `ChunkedTranscriber`. Recording wrappers capture each model's result during the same run
that produces the real consensus output. Per-model scores and the consensus score therefore
describe identical audio and chunking. Model version, weights, and settings accompany the
saved run.

A failed model does not fail an item when consensus succeeds; its result is excluded and the
failure is recorded. A failed consensus fails that item. Model outputs are saved so changes
to voting weights can be scored without rerunning expensive model services.

## Extending

A new corpus is a manifest plus media; no scoring code changes. Domains and language tags
are open values. A new language uses the generic Unicode normalization profile immediately
and can opt into language-specific rules and tests later. The evaluator, reports, model
configuration, and split handling do not depend on the set of corpora or languages.

## Privacy

Restricted audio, transcripts, hypotheses, and item-level scores stay out of git and run
outputs shared by others. Reports intended for sharing contain only aggregate counts and
scores.

## Acceptance

The mechanism is not complete until an actual local Docker run succeeds. The acceptance
run starts the ASR profile, runs the pilot through individual models and consensus, and
checks natural single-language groups before considering a mixed composed recording.

- Qwen3, Whisper, and Parakeet must each run and produce usable results.
- Every human-referenced pilot item must have a usable consensus result.
- `meetings/en`, `misc/en`, `misc/es`, and `misc/fr` must meet the thresholds in
  `eval/acceptance.json`.
- Consensus must not trail the best individual model in those groups by more than the
  configured gap.
- The run must print consensus transcripts that are substantively the reference text.
- A composed mixed-language recording is reported separately; failure there is visible but
  does not replace the natural single-language accuracy check.

