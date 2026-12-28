# Transcript agreement scores and review flags (issue #51)

- **Agreement is per consensus utterance**: `Utterance` carries `agreement_score:
  Option<f64>`, `flagged_for_review: bool`, and `contested_spans: Vec<ContestedSpan>`
  (`{start_word, end_word, start_ms, end_ms, text, margin}`), all serde-defaulted so
  legacy stored transcripts load unscored. `ChunkedTranscriber` offsets contested-span
  times with the window (including when reusing saved stage results), and diarization
  splits clip contested spans to each split group, reindexing `start_word`/`end_word`
  and recomputing span text and times for the split utterance's own words.
- **Two models use WER, three or more use ROVER margins**: two contributing hypotheses are
  scored by normalized token WER (`quality = 1 - WER`); three or more use
  `compute_three_way_from_margins` over per-word margins. A slot's margin is the winning
  vote weight divided by the total weight of all participating models in the consensus
  language, not just votes present in that slot. This is what makes a word proposed by one
  model lower the score; the old slot-local denominator gave such words margin `1.0`.
  Single-hypothesis results (single configured model, one surviving success, or one model
  after language filtering) are unscored rather than perfect agreement. `sap-processing`
  exposes `qa` (ported WER/margin/flag tests) and `rover_vote_hypotheses_with_threshold`;
  existing ROVER wrappers use the `0.7` default. ROVER margin scoring composes with the
  token `glue_to_previous` spacing rules from #25.
- **Threshold plumbing**: `TranscribePolicy` accepts per-request `qa_flag_threshold` and
  `MultiModelTranscriber` stores the global default via `with_qa_flag_threshold` (wired
  from `SAP_QA_FLAG_THRESHOLD` / `[worker].qa_flag_threshold` in `services/sap`). The API
  rejects invalid per-request threshold values at job, session, conversation, recording,
  and transcribe-again creation time (400), the worker still validates as defense, and
  multi-model/ROVER reject out-of-range values. The scoring threshold is strict
  (`score < threshold`).
- **API/SDK/OpenAPI**: transcript utterance fields and `TranscriptContestedSpan` are
  required in the OpenAPI schema, regenerated `packages/sap-server-sdk/openapi/public.json`
  and zod output, and updated `types.ts`/`api-types.ts` manually because
  `openapi-typescript` was unavailable without installed Node dependencies.
- **Eval test audio**: the base `sap-asr-eval` runner tests wrote silence, which
  `ChunkedTranscriber`'s post-#22 VAD skips, so their stub transcribers were never called;
  the fixture now writes speech-like signal.
- **Calibration hook**: `sap-asr-eval` captures per-utterance QA metadata in
  `CapturedTranscript.qa_utterances` (only when scored) for both runs and rescoring.
  `eval/tools/calibrate_qa_threshold.py` aligns scored consensus utterances to
  human-verified references and reports precision/recall/F1 by threshold; reference
  deletions are charged to the nearest preceding hypothesis utterance.
- **Remaining calibration limitation**: the default `0.7` has **not** been checked against
  real model errors on the #43 corpus; the workspace has neither the corpus audio nor
  model runs, so the script and docs implement the hook/tooling and its unit test uses
  synthetic data only. Calibrate on the `dev` split before changing the default.
