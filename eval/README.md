# ASR evaluation

`sap-asr-eval` scores recognized words (or characters for languages written without
spaces) from individual models and the production consensus. It reports each domain and
language separately; error rates are not comparable across languages. The manifest can also carry optional speaker turns, timings, speaker counts, and
word times. Missing optional metadata is allowed; checks that need it report `skipped`, not
`passed`.

## Workflow

Build the command once:

```bash
cargo build -p sap-asr-eval
```

Acquire the pilot and verify its checksums. Media lives outside git, under the data
directory (the acquisition tool refuses a data directory inside the repository):

```bash
python3 eval/tools/acquire_pilot.py \
  --spec eval/acquisition/pilot-v3.json --data-dir /srv/sap-eval

target/debug/sap-asr-eval validate --corpus eval/corpus/pilot-v3.json
target/debug/sap-asr-eval fetch --corpus eval/corpus/pilot-v3.json --data-dir /srv/sap-eval
```

The same command acquires the expanded 39-language corpus (FLEURS read speech plus
English/French/Spanish conversations and Mandarin AISHELL-4 meetings), verifies every
downloaded file against the manifest checksums, writes `eval/corpus/coverage-v1.json`,
and is idempotent: rerunning it reuses and verifies files already present instead of
downloading them again. Transient HTTP 408/425/429/5xx and connection errors are
retried with backoff, and completed items are checkpointed under the data directory so
an interrupted acquisition resumes from the last completed item. AMI Mix-Headset audio
uses a pinned Hugging Face mirror with the Edinburgh mirror as fallback, and Array1-01
audio is streamed from OpenSLR archive mirrors. `--verify-only` checks an existing data
directory without downloading:

```bash
python3 eval/tools/acquire_pilot.py \
  --spec eval/acquisition/corpus-v1.json --data-dir /srv/sap-eval
python3 eval/tools/acquire_pilot.py \
  --spec eval/acquisition/corpus-v1.json --data-dir /srv/sap-eval --verify-only
```

Targets, licence reviews, and known gaps are in [COVERAGE.md](COVERAGE.md). In
particular, no Spanish-only open conversation corpus is used, Bangor Miami is held out
pending consent/privacy review, and French and Spanish long-form targets are reported
gaps. The spec adds dedicated test-only FLEURS recordings for the composed
code-switching item and deterministic synthetic `noisy`/`speakerphone` derived items
(tagged `derivation` and kept in the source item's session and split). Therapy-style
items require an `acted`, `synthetic`, or explicitly permitted source; PriMock57 is a
mock consultation corpus with `recording_source: acted_mock` and contains no real
patient audio. Acquisition rejects composed or derived items that cross dev and test
splits, and keeps a single-source composed/derived item in the source session so
uncertainty estimates stay independent.

Point [models.example.json](models.example.json) at the running model services, then run and
report:

```bash
mkdir -p /srv/sap-eval/runs
target/debug/sap-asr-eval run \
  --corpus eval/corpus/pilot-v3.json --data-dir /srv/sap-eval \
  --models eval/models.example.json --output /srv/sap-eval/runs/current.json

target/debug/sap-asr-eval report \
  --corpus eval/corpus/pilot-v3.json --run /srv/sap-eval/runs/current.json \
  --baseline /srv/sap-eval/runs/baseline.json
```

### Single-model runs

To evaluate one model alone, pass `--model <name>` with a models file (or set
`"mode": "single"` in a one-model file). Single-model runs do not create a consensus
system, and their saved run contains only the selected model:

```bash
target/debug/sap-asr-eval run \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --models eval/models.example.json --model parakeet \
  --output /srv/sap-eval/runs/parakeet.json
```

`--language-mode auto` omits the reference language hint so model detection is exercised;
the default `given` passes the single reference language for single-language items. Reports
print language detection accuracy for auto-detected runs; given-language runs omit it
because clients echo the requested hint. `--task diarization` runs a diarization model
alone over the same corpus and filters, saving speaker turns under `diarization` in the
run file.

Each run records per-item latency and audio duration plus peak GPU memory sampled from
`nvidia-smi` (the field is omitted when no probe is available). Reports show WER by domain
and language together with real-time factor, mean/median/p95 latency, peak GPU memory, and
language detection accuracy.

A models file's `kind` names the wire protocol rather than one model family:
`qwen_chat`, `onnx_asr`, `onnx_asr_source`, and `onnx_diarization` (the old
`primary`/`secondary`/`tertiary`/`diarization` values remain accepted). Unknown protocol
strings deserialize as custom kinds and can be served through the public `ModelProvider`
extension point without editing the runner. Each model also accepts a `manifest` field as
the selection hook for the model registry (#34); the built-in HTTP provider rejects it with
a clear error until a manifest-backed provider is supplied.

Runs write the output after every item. Rerunning the same command with an existing output
file resumes and skips items already present in all systems; use `--overwrite` to start
fresh. A resume is refused when the corpus version, selected item set/filters, settings,
mode, language mode, stage, window, or models differ from the saved run.

### Review flag comparison

Saved runs include per-utterance `confidence_score`, `flag_reasons`, and agreement
metadata. `review-report` compares today's agreement flags with single-model confidence
flags by language and overall (catch rate, false-positive rate, and error-word capture):

```bash
target/debug/sap-asr-eval review-report \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --run /srv/sap-eval/runs/dev.json --split dev --thresholds 0.5,0.6,0.7,0.8
```

`review-report` defaults to `--split dev`. Passing `--thresholds` enforces the shared
allowed-use check for `tuning`, requires the `dev` split, excludes disallowed items (fails
instead with `--strict`, and always fails if no items remain), and reports the exclusions.
Without `--thresholds` the report filters for `evaluation` allowed use and compares saved
flags. See
[qa-calibration.md](../docs/qa-calibration.md) for the manual calibration workflow.

Compare two or more saved runs side by side (filters and split match `report`):

```bash
target/debug/sap-asr-eval compare \
  --corpus eval/corpus/corpus-v1.json \
  --run /srv/sap-eval/runs/parakeet.json \
  --run /srv/sap-eval/runs/whisper.json \
  --split test
```

`compare` selects each run's `consensus` system when present, otherwise its sole model;
use `--system <name>` to select another system. `--json` emits the same table as structured
data. End-to-end run files use the same record, command, filter, and report structures.

Reports use the `test` split by default; use `--split dev` for corpora that define
development items, or `--split all` for a combined view. The checked-in `pilot-v3` manifest
has no dev split and is acceptance-only: do not tune settings on it. `--tolerance 0.005`
sets the allowed regression band to half a percentage point. With no baseline, the report
still shows each model and compares consensus with every individual model and with the best
individual model in each group. `--json` emits the aggregate report as JSON.

`run` and `report` accept the same filters to select part of a manifest:
`--language <tag>`, `--length <label>`, `--speaker-count <n>`, `--noise <label>`,
`--format <label>`, `--subset <name>`, and `--quick` (the named `quick` subset). Format
matches the primary file and any generated variants. For example:

```bash
target/debug/sap-asr-eval run \
  --corpus eval/corpus/pilot-v3.json --data-dir /srv/sap-eval \
  --models eval/models.example.json --output /srv/sap-eval/runs/quick.json \
  --quick --language en --length short
```

The filter selects items from the same manifest as the full run, so quick checks and full
corpus runs stay aligned. Reports resolve fetched reference files with `--data-dir`.
Every command that uses corpus items also applies the manifest's allowed uses: disallowed
items are left out and summarized by source, `--strict` fails when any are left out, and an
empty selection fails. Reports made from filtered data say so and compare the same items on
both sides.

A run uses the production HTTP transcribers, `MultiModelTranscriber`, and
`ChunkedTranscriber`. Recording wrappers save each model's output during the same run that
produces consensus, so all scores share the same audio and chunking. A model failure does
not fail an item when consensus succeeds. A failed consensus does fail the item. Models
may declare `languages` in the model configuration; a model that does not support an
item's language is skipped for that item and reported as `unsupported` rather than scored
or treated as a failed/missing result. Omitting `languages` means unrestricted/unknown.

Run files include word-level hypotheses for every model chunk, so voting weights can be
changed without rerunning model services. The replacement models file must name the same
models as the saved run; only its weights are used:

```bash
target/debug/sap-asr-eval rescore \
  --run /srv/sap-eval/runs/current.json \
  --models eval/models.example.json --output /srv/sap-eval/runs/reweighted.json

target/debug/sap-asr-eval report \
  --corpus eval/corpus/pilot-v3.json --run /srv/sap-eval/runs/current.json \
  --models eval/models.example.json
```

Saved runs record each item's allowed uses. `rescore` and `report --models` include only
items whose recorded uses allow `tuning`; older run files with no recorded uses are refused
for tuning. By default disallowed items are left out and the command prints how many and
from which sources; pass `--strict` to fail instead. If no item remains, the command fails.
There is no flag to override the check: change the manifest to change permission. `run`,
`e2e`, `report`, and `compare` likewise include only items allowed for `evaluation`.
Reports made from filtered data include `excluded_by_allowed_uses` in JSON and a
`Filtered data:` line in text, and comparisons use the same filtered items on both sides.

Run files contain item-level hypotheses. Do not share them for restricted corpora. The text
and JSON reports contain only aggregate counts and scores.

### End-to-end runs through sap-server

The `e2e` command exercises the whole platform through the public API. It checks
readiness of `sap-server`, Postgres (both a TCP check and an authenticated API request),
and every configured model service `/health` endpoint before creating any test data,
then uploads and streams the selected corpus recordings and reads the final transcripts,
audio, speaker labels, and turns back through the API. This is a local RTX 4090 workflow,
not a CI test.

Start Postgres, the model services, and `sap-server` with matching model configuration.
For local loopback-only development the server may run with
`SAP_AUTH_MODE=disabled SAP_ALLOW_INSECURE_LOCAL=1`; for an authenticated server pass
`--api-key <key>` (or set `SAP_API_KEY`). `--server-url` defaults to
`http://127.0.0.1:8080` and `--database-url` defaults to `DATABASE_URL`. Pass
`--diarization-url` and `--embedding-url` (or set `SAP_DIARIZATION_URL` and
`SAP_EMBEDDING_URL`) so readiness also checks those services when the server uses them.

A quick run selects the named `quick` subset and uses the same filters as `run` and
`report` (`--language`, `--length`, `--speaker-count`, `--noise`, `--format`,
`--subset`, `--quick`):

```bash
target/debug/sap-asr-eval e2e \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --models eval/models.docker.json --model parakeet \
  --server-url http://127.0.0.1:8080 \
  --database-url postgres://sap:sap@localhost:5432/sap \
  --diarization-url http://127.0.0.1:8082 \
  --embedding-url http://127.0.0.1:8082 \
  --output /srv/sap-eval/runs/e2e.json \
  --report-output /srv/sap-eval/runs/e2e-report.json \
  --quick
```

Every selected item is uploaded as a file in bounded chunks with streaming checksum
verification, so long recordings do not need to fit in one request. `e2e` applies the same
evaluation allowed-use filter and `--strict` behavior as `run`. Items with a reference
`speaker_count` pass that bound to processing policy as `min_speakers`/`max_speakers`.
Live sessions are also covered over the session WebSocket for the selected quick subset
(or the first selected item when no quick subset applies). A WebM/Opus variant is tested
from the manifest when present, otherwise the first short item is transcoded to WebM/Opus
with `ffmpeg`; long corpus specs request generated `webm_opus` variants as well. When a
selected item has timed multi-speaker reference turns, the run enrolls each reference
speaker through `/v1/speakers` and a reference-turn audio sample, transcribes the
recording with matching restricted to those enrolled speakers, and checks the resolved
`external_id` labels. If no selected item has that metadata, the speaker-matching scenario
is reported as skipped.

Results are compared with the reference using allowed margins: word error rate
(`--max-wer`, default 25%), language, speaker count (`--speaker-count-margin`, default 0),
speaker turns (`--turn-overlap`, default 0.5) and reference timing (`--timing-margin-ms`,
default 2000 ms). Speaker-turn and enrolled-speaker coverage are evaluated per reference
speaker so naturally short turns do not need to align individually. Reference timing
checks that output utterances overlap reference timing within margin; omitted reference
segments are word errors rather than timing failures. Structural problems always fail:
failed jobs or parts, missing audio, empty transcripts, and output times that are out of
order or past the audio end. The report names every failed recording and the stage that
failed; `--json` prints the structured report and `--report-output` saves it. The saved
`--output` is a standard run record, so `report`, `compare`, `rescore`, and
`check_local_acceptance.py` work with it exactly as with single-model runs (#57). Runs save
progress after each item and resume by default; pass `--overwrite` to start fresh. Each run
uses a unique title, speaker id and policy marker, writes temporary variants outside the
repository, and deletes every created recording, speaker, and temporary file when done.

Expect these runs to fail on long audio or WebM/Opus until #20 and #21 are fixed. The
full corpus includes the composed long recordings; the #29 long-session scenario runs
through this mode when its WebM/Opus recording is present in the corpus.

## Accuracy metrics, hardware, and baselines

Reports record the models and versions from the run and any `--hardware` description
passed to `run` or `e2e`. Text reports print both; `--json` includes `models`,
`hardware`, `rover`, and `diarization`. Record model versions and the RTX 4090 hardware
description when producing a baseline:

```bash
target/debug/sap-asr-eval run \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --models eval/models.docker.json --output /srv/sap-eval/runs/baseline.json \
  --hardware "NVIDIA RTX 4090 24GB, driver <version>, CUDA <version>"
```

`report --split test` and `report --split dev` report accuracy for each split. Metrics
that need optional metadata are omitted (`skipped` by `checks`) when the corpus lacks
it:

- **Diarization error rate (DER):** runs saved with `run --task diarization`
  report frame-based DER (10 ms frames) with optimal speaker mapping, plus miss, false
  alarm, and confusion time in milliseconds. Turn-onset/offset accuracy is reported when
  timed reference and hypothesis turns overlap. Multi-language items are partitioned by
  language time spans so each language group counts only its own portion of the audio.
- **Speaker-attributed WER:** computed for items whose reference segments all carry
  speakers and turn times. Hypothesis words are attributed with diarization turns when
  the run has a diarization result (speaker mapping by maximum temporal overlap), or by
  reference-turn timing otherwise. WER is summed per reference speaker. Multi-language
  items normalize each hypothesis word with the language of the reference turn at its
  middle and report per-language speaker-attributed WER instead of omitting it.
- **Timestamp accuracy:** word start/end and boundary MAE/p95 over aligned reference
  word timings, and turn onset/offset MAE/p95 over matched reference turn boundaries.
  Timings that are entirely zero are treated as unavailable rather than exact. For
  multi-language items each timing error is assigned to one language group so aggregate
  reports do not count it multiple times.
- **ROVER comparison:** consensus reports include per-group comparisons against every
  single model and an aggregate `rover` summary (`beats_best_single` and
  `tuning_eligible`). Only dev reports whose items allow tuning carry a
  `keep_rover_default` or `reconsider_rover_default` recommendation; test-split and
  other reports use `diagnostic_only` and must not be treated as a tuning decision.

### Merge-ceiling study (#142)

The pre-registered decision rule is in
[`docs/merge-ceiling-preregistration.md`](../docs/merge-ceiling-preregistration.md):
build a merge (#143) for a language only if the best-possible oracle merge has at
least 20% fewer errors than the best single model. The oracle tool scores saved
run hypotheses against the human-verified reference (normalization v3, so
punctuation and number formatting differences are not errors), reports
substitutions/deletions/insertions separately, model disagreement and which model
is right, and applies the shared allowed-use checks. Only `dev` items whose
corpus and saved-run uses allow `tuning` can choose a decision; `test` and legacy
run files without recorded uses are labelled `diagnostic_only`.

```bash
target/debug/sap-asr-eval merge-ceiling \
  --corpus eval/corpus/pilot-v3.json \
  --run /srv/sap-eval/runs/local.json \
  --split test --json
```

Only run the full Cohere (#141) and `corpus-v1` study on the RTX 4090 with the
acquired corpus and model services; it is asset-blocked otherwise. The local
pilot diagnostic is recorded in
[`docs/discoveries/2026-12-30-issue-142-merge-ceiling.md`](../docs/discoveries/2026-12-30-issue-142-merge-ceiling.md).

Aggregate baseline artifacts are built with `eval/tools/aggregate_baseline.py`, which
requires model versions and non-synthetic hardware provenance for measured baselines.
See [baselines/README.md](baselines/README.md). The checked-in
`eval/baselines/synthetic-fixture.json` is a clearly labelled hand-written fixture that
exercises every metric; it is not a real model measurement. `eval/baselines/pilot-v3-measured.json`
is a measured RTX 4090 pilot baseline for Qwen3-ASR, Parakeet v3, Whisper large-v3, and
their consensus (15 `pilot-3` test items). The full measured `corpus-1` baseline
remains pending until the expanded corpus is acquired and run.

## Golden evaluation gate and shadow mode

`eval/golden/golden-v1.json` is the governed promotion gate set, built from
permissively licensed FLEURS/AMI audio and acted-mock PriMock57 clinical
consultations with sources and attribution on every item
([`eval/golden/README.md`](golden/README.md)). Acquire its external audio with
`python3 eval/tools/acquire_pilot.py --spec eval/acquisition/golden-v1.json
--data-dir /srv/sap-eval`. Saved runs record the manifest SHA-256 as
`corpus_commit`; `sap eval --golden ... --candidate ... --current ...
--thresholds eval/golden/thresholds.json --data-dir /srv/sap-eval` compares both
models on the same commit and enforces WER, clinical entity recall, diarization
error and latency thresholds. See
[`docs/model-evaluation.md`](../docs/model-evaluation.md) for the gate,
`[pipeline].shadow` session shares, and `sap models promote|rollback` with
retired-weight retention.

### Diarization comparison

To compare the current sherpa-onnx diarization service with the speakrs backend on the
same labelled audio, start both services (legacy on 8082, speakrs on 8083 with
`DIARIZATION_BACKEND=speakrs`) and run:

```bash
target/debug/sap-asr-eval run \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --models eval/models.diarization.json --task diarization \
  --output /srv/sap-eval/runs/diarization-comparison.json \
  --hardware "NVIDIA RTX 4090 24GB, driver <version>, CUDA <version>"

target/debug/sap-asr-eval report \
  --corpus eval/corpus/corpus-v1.json --data-dir /srv/sap-eval \
  --run /srv/sap-eval/runs/diarization-comparison.json --split test --json \
  > /srv/sap-eval/runs/diarization-comparison-report.json

python3 eval/tools/compare_diarization.py \
  --report /srv/sap-eval/runs/diarization-comparison-report.json \
  --baseline sherpa-onnx --candidate speakrs --max-regression 0.0
```

`compare_diarization.py` prints per-group DER deltas and exits non-zero on missing items or
a regression over `--max-regression`; `switch_recommended` records the decision. This
comparison is pending a real run with acquired audio and model weights; no diarization
results are fabricated here. See [../docs/diarization-backends.md](../docs/diarization-backends.md).

## Local Docker acceptance

The ASR profile builds ONNX Whisper and ONNX Parakeet and mounts weights from
`docker/models`. Qwen3-ASR runs inside the shared Rust GPU worker with a `transcribe_cpp`
pipeline config; that worker does not expose the removed `qwen_chat` HTTP service, so
`models.docker.json` covers Whisper and Parakeet only. Use `sap-asr-eval e2e` against a
server configured with the GPU pipeline for end-to-end Qwen3 evaluation, or supply your own
compatible HTTP bridge for direct `run` comparisons. Fetch the ONNX weights with
`scripts/fetch-models.sh`, then:

```bash
docker compose -f docker/platform-compose.yml --profile asr up -d --build \
  onnx-whisper onnx-parakeet

mkdir -p /srv/sap-eval/runs
cargo run -q -p sap-asr-eval -- run \
  --corpus eval/corpus/pilot-v3.json --data-dir /srv/sap-eval \
  --models eval/models.docker.json --output /srv/sap-eval/runs/local.json

cargo run -q -p sap-asr-eval -- report \
  --corpus eval/corpus/pilot-v3.json --run /srv/sap-eval/runs/local.json \
  --json > /srv/sap-eval/runs/local-report.json

python3 eval/tools/check_local_acceptance.py \
  --corpus eval/corpus/pilot-v3.json \
  --run /srv/sap-eval/runs/local.json \
  --report /srv/sap-eval/runs/local-report.json \
  --model parakeet --model whisper
```

The check uses [acceptance.json](acceptance.json): by default in consensus mode Qwen3,
Whisper, and Parakeet must all produce results (the Docker run above passes
`--model parakeet --model whisper` because Qwen3 is not exposed as an HTTP sidecar), every natural pilot item must have a consensus result,
the long English recording and English/French/Spanish misc and English meeting groups must
stay under their WER thresholds, and consensus must not trail the best individual model by
more than two percentage points. A single-model run has no consensus system, so the check
accepts the sole model automatically (or models named with `--model`) and applies the WER
thresholds directly to it. It also prints consensus or model transcripts beside their
references. The ASR profile publishes its endpoints on `127.0.0.1` only.

The composed mixed-language recording is excluded from that threshold and reported
separately. In the current services a request is effectively assigned one language: Qwen3
transcribes the French and Spanish turns but drops the English turn, Parakeet returns only
the first turn, and Whisper picks one language.

## Key-term evaluation

Key-term evaluation measures what key-term hints help and what they break: spoken terms
written correctly, terms added when nobody said them, and other word errors. Use
`eval/corpus/keyterms-v1.json` (or a manifest using the same item schema) with
term-containing items (`"kind": "term"`) and distractors (`"kind": "distractor"`, no
spoken term). Each item carries optional metadata:

```json
"keyterms": {
  "kind": "term",
  "terms": [
    {"term": "metformin", "alternates": ["metformine"]},
    {"term": "CBT", "alternates": ["see BT"]}
  ]
}
```

`terms` are spoken for `term` items and are hinted targets that must not appear for
`distractor` items. `alternates` only count as correct (and are only included in hint
groups) when the evaluation policy enables alternate spellings: pass
`--accept-alternate-spellings` to `run`/`e2e`, or set
`"keyterms": {"accept_alternate_spellings": true}` in the models file. The default is
false. `--keyterm-long-list-size <n>` / `"long_list_size"` defaults to the shared
128-entry keyterm limit and must stay in `1..=128`.

For every item with `keyterms` metadata, `run` and `e2e` execute three conditions:
`none` (no hints), `own` (only the item's terms), and `long` (the item's terms plus
deterministic filler terms to the configured limit). Reports show, by system and
language, each condition's terms found share, wrongly added term count and affected clip
share, other word errors (non-key-term words compared after masking expected/hinted
terms), and the mean latency added by the long list. Saved runs store `own`/`long`
hypotheses in `keyterm_results` and the policy in `keyterm_policy`; allowed-use filtering
applies to key-term results exactly like regular results (`run`, `e2e`, `report`,
`compare` require `evaluation`; `rescore`/`report --models` require `tuning`).

The checked-in `eval/acquisition/keyterms-v1.json` spec and
`eval/corpus/keyterms-v1.json` manifest cover English, French, and Spanish term and
distractor scripts, including clean, noisy, and silence placeholders. Generate the
external media directory with no bulk downloads:

```bash
python3 eval/tools/acquire_pilot.py \
  --spec eval/acquisition/keyterms-v1.json --data-dir /srv/sap-eval
```

The spec uses original synthetic scripts and terms (medicines, therapy abbreviations
and expansions, and fictional names), with no real patient names or recordings. The
generated audio is small deterministic placeholder tone/noise/silence for pipeline
wiring, not speech; placeholder items are tagged `placeholder_audio` and use
`reference.kind: model_generated`, so reports and gates treat them as unmeasured rather
than as human-verified clips. To measure real synthetic or recorded speech, generate
clips manually (for example with a local TTS or recorded actor), review each transcript
and term list, place 16 kHz mono PCM16 WAV clips under `<data-dir>/clips/<item-id>.wav`,
bump `corpus_version`, and rerun the acquisition command to publish a new immutable
manifest. Do not download bulk data or
use real patient names. Alternatively, edit the spec's `text`/`keyterms` and add
`audio: "noise"` or `"silence"` for noise/silence distractors as needed. All corpus
sources record `allowed_uses`; the synthetic source allows `evaluation`, `tuning`, and
`training`.

Qwen is the baseline hook in `eval/models.keyterms-qwen.json`:

```bash
target/debug/sap-asr-eval run \
  --corpus eval/corpus/keyterms-v1.json --data-dir /srv/sap-eval \
  --models eval/models.keyterms-qwen.json --output /srv/sap-eval/runs/qwen3-keyterms.json \
  --hardware "NVIDIA RTX 4090 24GB, driver <version>, CUDA <version>"

target/debug/sap-asr-eval report \
  --corpus eval/corpus/keyterms-v1.json --run /srv/sap-eval/runs/qwen3-keyterms.json \
  --split all --json > /srv/sap-eval/runs/qwen3-keyterms-report.json
```

Use that measured run as `--baseline` for other models. The checked-in key-term Qwen
baseline artifact is pending the RTX 4090 measurement; no synthetic result is presented
as measured. The evaluation gate accepts optional `keyterm_added_terms` and
`keyterm_added_clip_share` slots in its thresholds JSON; a configured slot fails a model
whose long-list wrong additions exceed `max`/`max_regression`, and also fails when the
metric was not measured on the golden set. Key-term reports and the gate count expected
key-term clips with missing or failed long-list results as missing/unmeasured; partial
results never shrink the denominator silently. Alternate-spelling hints and scoring
ignore candidate spellings that are already spoken in the reference or are accepted
spellings of the clip's own expected terms.

## Manifest

A manifest is immutable once used as a baseline. Change the version whenever an item,
reference, split, or audio changes.

Schema 2 is current. Schema 1 manifests without sources still load as legacy evaluation-only
manifests, but new corpora and sources must use schema 2.

```json
{
  "schema": 2,
  "version": "pilot-3",
  "sources": {
    "example": {
      "allowed_uses": ["evaluation", "tuning", "training", "speaker_identification"]
    }
  },
  "items": [
    {
      "id": "meeting-en-001",
      "domain": "meetings",
      "session": "EN2002a",
      "split": "test",
      "access": "public",
      "origin": "natural",
      "source_id": "example",
      "speaker_count": 2,
      "tags": {"length": "short", "noise": "clean"},
      "audio": {
        "path": "audio/meeting-en-001.wav",
        "url": "https://example.org/recording.wav",
        "sha256": "<64 lower-case hexadecimal characters>",
        "variants": {
          "webm_opus": {
            "path": "audio/meeting-en-001.webm",
            "url": "https://example.org/recording.webm",
            "sha256": "<64 lower-case hexadecimal characters>",
            "format": "webm_opus"
          }
        }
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
          {
            "language": "en",
            "text": "Words from the first turn.",
            "speaker": "A",
            "start_ms": 0,
            "end_ms": 1200,
            "words": [
              {"text": "Words", "start_ms": 0, "end_ms": 300}
            ]
          }
        ]
      }
    }
  ],
  "subsets": {
    "quick": ["meeting-en-001"]
  }
}
```

- `domain` is an open label. Existing labels are `meetings`, `classrooms`, `therapy`,
  `misc`, `mixed`, and `long`; a new label needs no evaluator change.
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
- Each `sources` entry has a non-empty `allowed_uses` list drawn from `evaluation`,
  `tuning` (weights, thresholds, and other settings), `training` (including fine-tuning and
  validation during training), and `speaker_identification`. Every schema 2 item names a
  `source_id`; an item may set its own `allowed_uses` to narrow the source list, never to
  widen it. All tools enforce this through the shared check in `Corpus::item_allows` /
  `RunRecord::item_allows`: `run`, `e2e`, `report`, and `compare` require `evaluation`;
  `rescore` and `report --models` require `tuning`. Missing recorded uses are refused for
  tuning and training. There is no override flag; editing the manifest changes permission.
  Data must also be in the `dev` split before it may choose tuning settings. Existing
  FLEURS and AMI items are CC BY 4.0 and allow all four uses.
- Optional `speaker_count`, segment `speaker`/`start_ms`/`end_ms`, and segment `words` with
  start and end times hold speaker turns and timing for checks that need them. They may be
  omitted; `ItemFilter` and `checks::item_checks` show which information is available.
- Optional `tags` hold `language`, `length`, `noise`, `format`, and other open labels for
  filtering. Reference languages and the primary/variant file formats are always included
  in the effective language and format tags. `subsets` names item lists such as `quick`;
  validation rejects unknown or repeated item IDs.
- `audio.variants` records derived files generated from the primary recording, such as
  WebM/Opus, MP3, and 48 kHz WAV.
- A reference may put its segments in `reference.file` instead of the manifest, for example
  `{"kind": "human_verified", "file": {"path": "references/item.json", "url": "https://example.org/references/item.json", "sha256": "<digest>"}}`
  where the file contains `{"segments": [...]}`. `fetch` downloads and verifies that file
  with the audio, and `Corpus::resolve_references` loads it for scoring. Use this for
  licences whose reference text should not be mixed into the repository (for example
  share-alike text).

The public manifest only documents accepted license terms. Verify the terms before adding
an item; the validator cannot decide whether a license is suitable. A source without an
`allowed_uses` list fails validation.

Future tools that change a model or setting must call the same allowed-use check. This
includes choosing ROVER weights or the review threshold, the evaluation gate and shadow
mode, exporting fine-tuning data (including validation data), and enrolled-speaker tests.
Do not add an override flag to bypass a permission; edit the corpus manifest instead.

## Languages

Scoring does not depend on the language list; model support checks use the optional
`languages` field on each model in a models file:

```json
{
  "name": "parakeet",
  "kind": "onnx_asr_source",
  "version": "parakeet-tdt-0.6b-v3",
  "url": "http://localhost:8082",
  "weight": 1.0,
  "languages": ["en", "fr", "es", "de", "it", "pt", "nl", "pl", "ru", "sv", "da", "fi", "cs", "el", "hu", "ro", "bg", "hr", "et", "lv", "lt", "mt", "sk", "sl", "uk"]
}
```

A model without `languages` is treated as unrestricted, so existing model files still
load. For a language outside a model's list, the report prints
`domain/language: unsupported (N item(s))` instead of a score; consensus still uses the
supporting models. The checked-in `models.*.json` files declare Parakeet v3's 25
European languages; Whisper is left unrestricted. Qwen3's language list remains available
for manifests and a compatible HTTP bridge, but the removed Python sidecar is no longer
configured in the checked-in Docker models file.

`NORMALIZATION_VERSION` is `3`. Normalization composes Unicode, lowercases, removes
punctuation, joins apostrophes, and collapses dotted initialisms such as `U.N.` to `un`.
Language-specific profiles are tested for every language in the 39-language corpus:

| Languages | Normalization and scoring |
|---|---|
| `zh`, `cmn`, `yue`, `ja`, `th` (and `lo`, `km`, `my`, `bo`) | Scored by character; whitespace and punctuation are ignored, combining marks stay with their base character. |
| `en` | Folds diacritics and joins apostrophes. |
| `de` | `ß` to `ss`; `ä`, `ö`, `ü` to `ae`, `oe`, `ue`. |
| `fr`, `es` | Keep diacritics; apostrophes join elisions; inverted punctuation is ignored. |
| `el` | Folds tonos/combining accents and maps final sigma `ς` to `σ`. |
| `ru` | Folds `ё` to `е`. |
| `ar` | Removes diacritics and normalizes alef/ta-marbuta/yeh variants. |
| `fa` | Removes diacritics and zero-width non-joiner, and normalizes Persian yeh/kaf variants. |
| `tr` | Lowercases dotted `İ` without leaving a combining dot; keeps Turkish letters. |
| `hi`, `ko`, and other spaced languages | Word tokens with combining marks retained; generic punctuation and apostrophe rules. |

Add a language tag to a reference segment and it works with the generic Unicode profile
immediately; language-specific rules are only needed when the generic profile changes the
intended comparison, and changing rules bumps `NORMALIZATION_VERSION`. For example, adding
Swahili needs no code change: add a FLEURS entry to the acquisition spec with
`"language": "sw", "config": "sw_ke"`, a target if wanted, and a model `languages` list if
your models declare support, then acquire a manifest with
`{"language": "sw", "text": "Habari yako"}`. Scoring uses word tokens by default; a new
space-less language can opt into character tokens in `normalize::scoring_unit` with tests.
The acquisition tests exercise this no-code-change `sw`/`sw_ke` path.

## Corpus sourcing status

The checked-in `pilot-v3` corpus has 15 items: 14 short items plus one composed 33-second
long English item. It exists only for acceptance checks of acquisition, scoring, and model
wiring; it has no dev split and is too small and correlated to decide whether one model is
better. The composed mixed-language and long items reuse FLEURS clips from `fleurs-en-01`,
`fleurs-fr-01`, and `fleurs-es-01` under new session IDs, so they are not independent
sessions for uncertainty estimates. Keep them for acceptance/wiring checks; a corpus for
quality comparison needs separate recordings, a dev split, and linked source-session
provenance in a new manifest version.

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
`source` records those details. The pilot manifest includes a named `quick` subset of one
English FLEURS, one French FLEURS, one Spanish FLEURS, and one AMI item.

### Expanded corpus (`corpus-v1`)

`eval/acquisition/corpus-v1.json` configures 348 FLEURS read-speech clips across 39
languages: 20 each for English, French, and Spanish (8 dev / 12 test) and 8 each for the
other 36 languages (3 dev / 5 test), including Mandarin (`zh`), Hindi (`hi`), and Korean
(`ko`) first. The extra languages cover every language Qwen3-ASR or Parakeet v3 supports:
16 shared, 14 Qwen-only, and 9 Parakeet-only. FLEURS attribution is "Google FLEURS speech
corpus, CC BY 4.0". The same spec also configures six full AMI headset meetings plus two
distant-array meetings with manual speaker turns (CC BY 4.0), six AISHELL-4 Mandarin test
meetings with manual speaker turns and words (CC BY-SA 4.0), four PriMock57 mock clinical
consultations (doctor/patient mixed, no real patients, CC BY 4.0), one SUMM-RE French
conversation from the example subset (CC BY-SA 4.0, share-alike reference text
externalized), a composed English/French/Spanish turn recording, and composed English
recordings over one hour and over two hours. Targets and gaps for each language and
category are listed in [COVERAGE.md](COVERAGE.md).

The spec also adds dedicated test-only FLEURS clips for the composed code-switching
item, deterministic derived `noisy`/`speakerphone` items for English, French, and
Spanish, and `recording_source: acted_mock` tags on PriMock57. Derived items keep the
source session and split, and acquisition rejects composed/derived items that cross
dev and test splits or therapy-style items without an acted, synthetic, or permitted
source.

AISHELL-4 attribution is "AISHELL-4 Mandarin meeting corpus (Beijing Shell Shell
Technology Co., Ltd. / AISHELL), CC BY-SA 4.0". Acquisition streams only the 4.9 GiB
`test.tar.gz` archive from OpenSLR, decodes channel 0 (one channel, not a multi-channel
mix) of each 8-channel meeting FLAC to mono PCM16, and parses the manual `<speaker>.TextGrid`
tiers into speaker turns. The archive and converted audio stay under the external data
directory; AISHELL-4 reference text is externalized under `references/` through
`reference_external: true`, so neither the share-alike transcripts nor adapted audio are
committed to this repository. Sources that remain usable only with restrictions are listed
in [COVERAGE.md](COVERAGE.md); no AISHELL-4 training archives are downloaded.

FLEURS does not publish a speaker ID column. Its TSV column 0 is the sentence ID shared
across languages (for example `1620` appears in both English and French); the expanded
adapter records it as `sentence id`, uses the archive member as the session, and sets
`speaker_count: 1`. Two clips from the same FLEURS sentence prompt are not assumed to be
the same speaker. New manifests must keep dev and test sessions disjoint and are rejected
if a natural multi-speaker item lacks speaker turns, a reference is not `human_verified`,
or a source licence was not marked reviewed.

Each source in the spec may carry a `license_review` record with the check date, evidence
URL, and notes. `require_reviewed_licenses: true` makes acquisition refuse any source
without one, and placeholder licences such as `NOASSERTION` or `UNKNOWN` are rejected.
Downloaded audio and externalized reference files stay under the external data directory
and are covered by `.gitignore` patterns for repository-local paths.

## Adding a source

The acquisition specification is data-driven. Add an entry under `sources` with an `id`,
`adapter`, `license`, non-empty `allowed_uses`, and adapter parameters. Add at most one small
Python adapter function to `ADAPTERS` in `eval/tools/acquire_pilot.py`; a source can also be
composed or derived from an existing adapter. Optional `variants` request derived files from
the single source recording, for example `["webm_opus", "mp3", "wav_48k"]`, and
`reference_external: true` (with an optional `reference_url` template containing `{id}`)
writes reference JSON under `references/` and records its path, checksum, and URL in the
manifest instead of committing the text. Run `python3 eval/tools/acquire_pilot.py --spec
<spec> --data-dir <dir>` to fetch, convert, generate variants, verify checksums, write the
manifest and coverage report, and skip files that are already present and valid. Adapters
should check `cached_item` before network work so reruns are offline for completed items.

## Bulk training acquisition (#129)

`eval/acquisition/training-v1.json` is the separate spec for bulk openly licensed speech
training sources (YODAS v3, Granary, Loquacious, MLS, ICSI, AMI, FLEURS train, Simsamu,
Fareez, People's Speech CC-BY-SA). It records pinned revisions, per-source/per-language
hours/bytes and caps, licence metadata, transcript types, and import policy. Other
languages can be enabled by adding per-language rows to the spec. Prefix languages are
English, French, and Spanish.

The licence policy auto-approves `CC-BY-3.0`, `CC-BY-4.0`, `CC-BY-SA-4.0`, `MIT`, and
`Apache-2.0`; anything else is `needs_review` and is excluded from training exports. This
is an update from issue #129's older share-alike exclusion: CC-BY-SA 4.0 sources such as
the People's Speech share-alike subset are allowed where otherwise appropriate, with
attribution and share-alike notices kept. See
[`DROPPED_SOURCES.md`](DROPPED_SOURCES.md) for dropped sources and reinstatements.

Dry run (offline; no download, no network) checks per-source/language hours, bytes, caps,
licence status, and disk totals; pass `--data-dir /srv/sap-eval/training-v1` on the target
host to also check free space:

```bash
python3 eval/tools/acquire_bulk.py \
  --spec eval/acquisition/training-v1.json --dry-run
python3 eval/tools/acquire_bulk.py \
  --spec eval/acquisition/training-v1.json --dry-run --data-dir /srv/sap-eval/training-v1
```

The checked-in dry-run report with concrete paths and numbers is
[`../docs/training-acquisition-dry-run.md`](../docs/training-acquisition-dry-run.md).
Bulk downloads are manual/outside CI: adapters must resume interrupted shards, verify
SHA-256 checksums, skip finished shards, and stop at `cap_hours`/`cap_bytes`. Audio,
transcripts, and shards stay under the external data directory and out of git.

Training export consumes manifest items and/or bulk index rows and writes sharded JSONL
index parts (`index/part-00000.jsonl`), `index-manifest.json` with per-shard SHA-256,
`ATTRIBUTION.md`, and `export-report.json` with drop counts by reason/source:

```bash
python3 eval/tools/acquire_bulk.py \
  --spec eval/acquisition/training-v1.json --export \
  --manifest eval/corpus/corpus-v1.json \
  --golden eval/golden/golden-v1.json \
  --input-index /srv/sap-eval/training-v1/index/part-00000.jsonl \
  --blocklist eval/acquisition/training-blocklist.json \
  --output-dir /srv/sap-eval/training-v1/export \
  --language en --language fr --language es \
  --transcript-type human
```

All export artifacts (`index/`, `index-manifest.json`, `ATTRIBUTION.md`,
`export-report.json`) are written under the output directory; `--output-dir` defaults to
the spec's explicit `output_dir` under the external data directory. The acquisition input
index stays under the distinct `input_index_dir` (`/srv/sap-eval/training-v1/index`), and
the exporter rejects `--input-index` paths inside `--output-dir` so an export cannot
delete or overwrite its own input shards. Exports fail when selected rows are empty, and
require a golden manifest (default `eval/golden/golden-v1.json`) and the configured
blocklist; both are errors if missing. `--language` is limited to `enabled_languages` in
the spec.

Exports apply the shared allowed-use rule (`training` required, no override flag; items
may narrow source uses and never widen them), require approved licence review status, and
exclude any `test` split or golden item plus every clip from its session. They also drop
blocklisted video/session/item IDs (so removal requests take effect on later exports),
invalid/empty transcripts, wrong-language clips, music, silence, YouTube rows without
`youtube_screen: passed` or with real therapy/medical content, and duplicates by
video ID, LibriVox work ID, or audio SHA-256. `--transcript-type` filters on
human/automatic/machine_made. No flag bypasses these checks; edit the spec/manifest or
review record instead.

Remaining manual steps: implement/run the per-source download adapters outside CI; inspect
YODAS v3 French/Spanish shard sizes before enabling; review Granary VoxPopuli, Loquacious,
and Fareez `needs_review` licences; screen YouTube-derived rows for real therapy/medical
sessions; populate bulk index rows; keep generated audio/transcripts/indexes outside git.

## QA threshold calibration

Runs from a consensus build that records per-utterance agreement scores can be used to
check the consensus review threshold against real errors. See
[`docs/qa-calibration.md`](../docs/qa-calibration.md) and
`eval/tools/calibrate_qa_threshold.py`.
