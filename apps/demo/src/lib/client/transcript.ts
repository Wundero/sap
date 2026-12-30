import type { ModelProvenance, TranscriptWord } from "@sam-audio/client-sdk";

/** The API returns richer utterances than the SDK's draft-minimal transcript type. */
export interface RichSpeaker {
  id: string;
  name?: string | null;
  external_id?: string | null;
}

export interface RichUtterance {
  id: string;
  start_ms: number;
  end_ms: number;
  text: string;
  speaker?: RichSpeaker | null;
  words?: TranscriptWord[];
  flagged_for_review?: boolean;
  agreement_score?: number | null;
  contested_spans?: unknown[];
}

export interface RichTranscript {
  status: string;
  language?: string | null;
  utterances: RichUtterance[];
  model_provenance?: ModelProvenance[];
  warnings?: string[];
  skipped_speaker_ids?: string[];
}
