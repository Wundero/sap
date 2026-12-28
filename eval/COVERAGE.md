# Corpus coverage targets and gaps

This file records the target counts for `eval/acquisition/corpus-v1.json` and the gaps
that remain after the configured sources are acquired. The acquisition tool writes actual
counts and gaps to `eval/corpus/coverage-v1.json` when it builds or verifies the manifest;
run it to replace the planned counts below.

Audio is not checked into git. The full corpus includes multi-hour composed recordings, so
the checked-in repository documents and configures acquisition rather than committing
media or generated manifests. Run `python3 eval/tools/acquire_pilot.py --spec
eval/acquisition/corpus-v1.json --data-dir /srv/sap-eval` once on the evaluation machine,
then rerun it to verify existing files without downloading them again.

## Targets

`P` is the planned count from the pinned acquisition spec. `Gap` is a configured gap that
needs a new source or review.

| Language | Category | Target | Planned (P) | Gap | Main source |
|---|---|---:|---:|---:|---|
| en | `read_speech` | 20 | 20 | — | FLEURS dev/test |
| fr | `read_speech` | 20 | 20 | — | FLEURS dev/test |
| es | `read_speech` | 20 | 20 | — | FLEURS dev/test |
| en | `conversation_2` | 2 | 4 | — | PriMock57 doctor/patient |
| fr | `conversation_2` | 1 | 0 | 1 | — |
| es | `conversation_2` | 1 | 0 | 1 | — |
| en | `conversation_3plus` | 4 | 8 | — | AMI full meetings |
| fr | `conversation_3plus` | 1 | 1 | — | SUMM-RE example conversation |
| es | `conversation_3plus` | 1 | 0 | 1 | Known Spanish-only conversation gap |
| en | `short` | 20 | 25 | — | FLEURS, PriMock57, composed mixed |
| fr | `short` | 20 | 22 | — | FLEURS, SUMM-RE, composed mixed |
| es | `short` | 20 | 21 | — | FLEURS, composed mixed |
| en | `medium` | 4 | 8 | — | AMI full meetings |
| fr | `medium` | 1 | 0 | 1 | SUMM-RE example is ~5 min (short) |
| es | `medium` | 1 | 0 | 1 | — |
| en | `long` | 2 | 2 | — | Composed AMI meetings |
| fr | `long` | 0 | 0 | — | Not targeted |
| es | `long` | 0 | 0 | — | Not targeted |
| en | `long_over_1h` | 1 | 2 | — | Composed AMI meetings |
| fr | `long_over_1h` | 0 | 0 | — | Not targeted |
| es | `long_over_1h` | 0 | 0 | — | Not targeted |
| en | `long_over_2h` | 1 | 1 | — | Composed AMI meetings |
| fr | `long_over_2h` | 0 | 0 | — | Not targeted |
| es | `long_over_2h` | 0 | 0 | — | Not targeted |
| en | `clean` | 20 | 31 | — | FLEURS, AMI headset, PriMock57, composed mixed |
| fr | `clean` | 20 | 22 | — | FLEURS, SUMM-RE, composed |
| es | `clean` | 20 | 21 | — | FLEURS, composed |
| en | `noisy` | 1 | 0 | 1 | No noisy-room source verified yet |
| fr | `noisy` | 1 | 0 | 1 | No noisy-room source verified yet |
| es | `noisy` | 1 | 0 | 1 | No noisy-room source verified yet |
| en | `distant` | 2 | 2 | — | AMI Array1-01 distant microphone |
| fr | `distant` | 1 | 0 | 1 | — |
| es | `distant` | 1 | 0 | 1 | — |
| en | `code_switching` | 1 | 1 | — | Composed English/French/Spanish turns |
| fr | `code_switching` | 1 | 1 | — | Composed English/French/Spanish turns |
| es | `code_switching` | 1 | 1 | — | Composed English/French/Spanish turns |
| en | `clinical` | 2 | 4 | — | PriMock57 mock consultations |
| fr | `clinical` | 1 | 0 | 1 | No verified source |
| es | `clinical` | 1 | 0 | 1 | No verified source |

## Gaps and limitations

- **Spanish-only conversations:** no openly licensed Spanish-only corpus with speaker labels
  and human-checked words was found. LDC CALLHOME/Fisher require paid or member licences.
  The two Spanish conversation targets are therefore gaps.
- **Code-switching:** the target is met only by a composed turn-level English/French/Spanish
  recording. Bangor Miami is GPL-3.0 and asks researchers to follow its consent and privacy
  notes; it is not used until that review is recorded.
- **French SUMM-RE breadth:** the configured conversation is the small Hugging Face `example`
  subset because the full dev/test parquet row groups exceed the dataset viewer's scan limit.
  It is about five minutes long, so it counts as `fr / short` and `fr / medium` remains a gap
  until a 10–30 minute French conversation is configured. The full `dev`/`test` splits need a
  Parquet-based or Ortolang acquisition path.
- **Noisy rooms and distant microphones:** AMI Array1-01 covers distant microphones in English.
  No verified noisy-room source is configured.
- **Accents and regions:** FLEURS uses `en_us`, `fr_fr`, and `es_419`; Spanish regional
  variants from Spain and French regional accents are not separately targeted. AMI speakers
  are mostly non-native English speakers.
- **Long silences, overlapping speech, and very short replies:** AMI, SUMM-RE, and PriMock57
  contain these naturally, but they are not separately annotated or targeted.
- **Long recordings:** the over-one-hour and over-two-hour recordings are composed by
  repeating a full AMI meeting (2x and 4x, checked against minimum durations). They are
  `origin: composed`, not natural continuous recordings.
- **Clinical audio:** PriMock57 consists of mock consultations performed by Babylon employees
  acting as patients, so it contains no real patient audio.

## Licence review

| Source | Licence | Status | Evidence and notes |
|---|---|---|---|
| FLEURS | CC BY 4.0 | Used | Dataset card declares CC BY 4.0. Column 0 of the TSV is a shared sentence id, not a speaker id. |
| AMI | CC BY 4.0 | Used | AMI licence page states corpus and annotations are CC BY 4.0; manual word annotations. |
| SUMM-RE | CC BY-SA 4.0 | Used | Dataset card and LPL README declare CC BY-SA 4.0; reference text is stored under `data_dir/references/`, not committed. |
| PriMock57 | CC BY 4.0 | Used | `LICENSE.md` is CC BY 4.0; mock consultations, manual TextGrid transcripts. |
| Bangor Miami | GPL-3.0 (or later) | Not used | Privacy/consent notes not yet reviewed; GPL obligations for derived audio need review. |
| CALLHOME / Fisher | LDC | Not used | Paid/member licence required. |
