/**
 * Canonical async pipeline stage order. Matches `ALL_STAGE_QUEUES` in
 * `crates/sap-queue/src/streams.rs` (7 stages).
 */
export const PIPELINE_STAGES = [
  { name: "preprocess", label: "Preprocess" },
  { name: "diarize", label: "Diarize" },
  { name: "transcribe-primary", label: "Transcribe" },
  { name: "align-merge", label: "Align-Merge" },
  { name: "escalate-reconcile", label: "Escalate" },
  { name: "speaker-label", label: "Speaker Label" },
  { name: "finalize", label: "Finalize" },
] as const;

export type PipelineStageName = (typeof PIPELINE_STAGES)[number]["name"];

export const PIPELINE_STAGE_NAMES: readonly string[] = PIPELINE_STAGES.map(
  (s) => s.name,
);
