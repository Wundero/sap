/**
 * Shapes matching the Rust `sap_core::types` serde serialization (snake_case),
 * surfaced in `jobs.result_json`.
 */
export interface Hypothesis {
  model: string;
  text: string;
  confidence: number;
}

export interface ContestedSpan {
  start_word: number;
  end_word: number;
  text: string;
  margin: number;
}

export interface SpeakerCluster {
  cluster_id: string;
  label: string | null;
  confidence: number | null;
}

export interface Segment {
  start: number;
  end: number;
  speaker: SpeakerCluster;
  language: string;
  text: string;
  confidence: number;
  snr: number | null;
  escalated: boolean;
  escalation_failed: boolean;
  agreement_score: number | null;
  flagged_for_review: boolean;
  hypotheses: Hypothesis[] | null;
  contested_spans: ContestedSpan[] | null;
}

export interface TranscriptResult {
  job_id: string;
  segments: Segment[];
  dominant_language: string | null;
  duration_seconds: number;
  completed_at: string;
}
