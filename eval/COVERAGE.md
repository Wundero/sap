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
| en | `noisy` | 1 | 1 | — | Derived FLEURS (synthetic noise overlay) |
| fr | `noisy` | 1 | 1 | — | Derived FLEURS (synthetic noise overlay) |
| es | `noisy` | 1 | 1 | — | Derived FLEURS (synthetic noise overlay) |
| en | `speakerphone` | 1 | 1 | — | Derived FLEURS (simulated speakerphone) |
| fr | `speakerphone` | 1 | 1 | — | Derived FLEURS (simulated speakerphone) |
| es | `speakerphone` | 1 | 1 | — | Derived FLEURS (simulated speakerphone) |
| en | `distant` | 2 | 2 | — | AMI Array1-01 distant microphone |
| fr | `distant` | 1 | 0 | 1 | — |
| es | `distant` | 1 | 0 | 1 | — |
| en | `code_switching` | 1 | 1 | — | Composed English/French/Spanish turns |
| fr | `code_switching` | 1 | 1 | — | Composed English/French/Spanish turns |
| es | `code_switching` | 1 | 1 | — | Composed English/French/Spanish turns |
| en | `clinical` | 2 | 4 | — | PriMock57 mock consultations |
| fr | `clinical` | 1 | 0 | 1 | No verified source |
| es | `clinical` | 1 | 0 | 1 | No verified source |

## Additional languages (corpus-v1)

The expanded spec adds FLEURS read speech for every language Qwen3-ASR or Parakeet v3
supports. Priority languages (`zh` Mandarin, `hi` Hindi, `ko` Korean) are listed first,
followed by the remaining shared, Qwen-only, and Parakeet-only languages. FLEURS is
attributed as "Google FLEURS speech corpus, CC BY 4.0".

| Language(s) | `read_speech` target | Planned (P) | `short`/`clean` target | `conversation_3plus` target | Planned (P) | Multi-speaker gap | Main source |
|---|---:|---:|---:|---:|---:|---|---|
| zh (Mandarin) | 8 | 8 | 8 | 1 | 6 | — | FLEURS; AISHELL-4 test meetings |
| hi (Hindi) | 8 | 8 | 8 | 1 | 0 | 1 | FLEURS only |
| ko (Korean) | 8 | 8 | 8 | 1 | 0 | 1 | FLEURS only |
| de, it, pt, nl, pl, ru, sv, da, fi, cs, el, hu, ro | 8 each | 8 each | 8 each | 0 | 0 | Not targeted; read speech only | FLEURS dev/test |
| yue, ja, ar, tr, vi, th, id, ms, fil, fa, mk | 8 each | 8 each | 8 each | 0 | 0 | Not targeted; read speech only | FLEURS dev/test |
| bg, hr, et, lv, lt, mt, sk, sl, uk | 8 each | 8 each | 8 each | 0 | 0 | Not targeted; read speech only | FLEURS dev/test |

Mandarin additionally has `medium` target 1 (planned 6) and `distant` target 1 (planned
6) met by the six AISHELL-4 test meetings, which have 4-8 speakers each, manual TextGrid
turns and words, and `speaker_count` recorded per item. AISHELL-4 is attributed as
"AISHELL-4 Mandarin meeting corpus (Beijing Shell Shell Technology Co., Ltd. / AISHELL),
CC BY-SA 4.0". The source is CC BY-SA 4.0; its audio and externalized reference files stay
under the external data directory and are never committed to this repository.

### Additional gaps

- **Multi-speaker languages:** only Mandarin has a configured open multi-speaker source
  (AISHELL-4 test meetings, test split only because the training archives are huge).
  Hindi and Korean conversation targets are gaps, and the other 33 additional languages
  have read speech only. FLEURS publishes single-speaker clips and no speaker IDs, so it
  cannot fill conversation targets.
- **AISHELL-4 archive scope:** only `test.tar.gz` is downloaded (about 4.9 GiB); all six
  included meetings are in the `test` split, so Mandarin conversations have no separate
  `dev` sessions from AISHELL-4. Each meeting is decoded from channel 0 of the 8-channel
  array recording to mono, not from a beamformed or multi-channel reference mix.
- **Space-less languages:** Mandarin, Cantonese, Japanese, and Thai are scored by
  character; Hindi and Korean are scored by word. Spaced and unspaced languages are
  reported separately and never averaged together.
- **Model coverage:** Parakeet v3 does not support Mandarin, Cantonese, Hindi, Korean, or
  the other Qwen-only languages; Qwen3-ASR does not support the nine Parakeet-only
  languages. Reports mark those model/language groups `unsupported` instead of scoring
  them. Whisper's language list is not restricted in the checked-in model files.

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
- **Noisy rooms, speakerphones and distant microphones:** AMI Array1-01 covers distant
  microphones in English. No natural noisy-room or speakerphone source is verified, so
  English/French/Spanish `noisy` and `speakerphone` targets use deterministic derived
  transforms of FLEURS recordings (`origin: composed`, tags record
  `derivation: synthetic_noise` / `speakerphone_simulated`). They stay in the source
  item's session and split and keep its human-verified reference text.
- **Accents and regions:** FLEURS uses `en_us`, `fr_fr`, and `es_419`; Spanish regional
  variants from Spain and French regional accents are not separately targeted. AMI speakers
  are mostly non-native English speakers.
- **Long silences, overlapping speech, and very short replies:** AMI, SUMM-RE, and PriMock57
  contain these naturally, but they are not separately annotated or targeted.
- **Long recordings:** the over-one-hour and over-two-hour recordings are composed by
  repeating a full AMI meeting (2x and 4x, checked against minimum durations). They are
  `origin: composed`, not natural continuous recordings.
- **Clinical/therapy-style audio:** PriMock57 consists of mock consultations performed by
  Babylon employees acting as patients, so it contains no real patient audio. Each item
  records `recording_source: acted_mock`; acquisition rejects therapy/clinical/medical
  items unless they declare a synthetic, acted, or explicitly permitted source.

## Licence review

| Source | Licence | Status | Evidence and notes |
|---|---|---|---|
| FLEURS | CC BY 4.0 | Used | Dataset card declares CC BY 4.0; attribution "Google FLEURS speech corpus, CC BY 4.0". Column 0 of the TSV is a shared sentence id, not a speaker id. |
| AISHELL-4 | CC BY-SA 4.0 | Used | OpenSLR SLR111 declares CC BY-SA 4.0; attribution "AISHELL-4 Mandarin meeting corpus (Beijing Shell Shell Technology Co., Ltd. / AISHELL), CC BY-SA 4.0". Only `test.tar.gz` is downloaded; audio and TextGrid reference text stay outside git (reference text externalized), so no adapted AISHELL-4 data is distributed in the repository. |
| AMI | CC BY 4.0 | Used | AMI licence page states corpus and annotations are CC BY 4.0; manual word annotations. |
| SUMM-RE | CC BY-SA 4.0 | Used | Dataset card and LPL README declare CC BY-SA 4.0; reference text is stored under `data_dir/references/`, not committed. |
| PriMock57 | CC BY 4.0 | Used | `LICENSE.md` is CC BY 4.0; mock consultations, manual TextGrid transcripts. |
| Bangor Miami | GPL-3.0 (or later) | Not used | Privacy/consent notes not yet reviewed; GPL obligations for derived audio need review. |
| CALLHOME / Fisher | LDC | Not used | Paid/member licence required. |
