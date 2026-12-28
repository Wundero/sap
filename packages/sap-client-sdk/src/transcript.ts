/** Transcript values and application of durable rolling correction spans. */

import type { ModelProvenance } from "./recordings";

export interface TranscriptSpeaker {
  id: string;
  external_id: string | null;
  name: string | null;
}

export interface TranscriptWord {
  id?: string | null;
  start_ms: number;
  end_ms: number;
  text: string;
  confidence?: number | null;
  estimated?: boolean;
}

export interface TranscriptUtterance {
  id: string;
  start_ms: number;
  end_ms: number;
  text: string;
  speaker?: TranscriptSpeaker | null;
  words?: TranscriptWord[];
  agreement_score?: number | null;
  flagged_for_review?: boolean;
  contested_spans?: unknown[];
  keyterms?: unknown[];
}

export interface Transcript {
  status: "provisional" | "final" | "superseded" | string;
  language?: string | null;
  utterances: TranscriptUtterance[];
  model_provenance?: ModelProvenance[];
  warnings?: string[];
  skipped_speaker_ids?: string[];
}

export type CorrectionKind = "replace" | "insert" | "delete";

export interface CorrectionSpan {
  utterance_id: string;
  from_word_id?: string | null;
  to_word_id?: string | null;
  from_word_index: number;
  to_word_index: number;
  from_ms?: number;
  to_ms?: number;
  old_text?: string;
  text: string;
  kind: CorrectionKind;
}

export interface CorrectionEvent {
  window_id?: string;
  session_id?: string;
  window?: { start_ms: number; end_ms: number };
  spans: CorrectionSpan[];
}

function newWordId(): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `${Date.now()}-${Math.random().toString(16).slice(2)}`;
}

function tokenize(text: string): TranscriptWord[] {
  const tokens = text.trim().split(/\s+/).filter((token) => token.length > 0);
  return tokens.map((token, index) => ({
    id: newWordId(),
    start_ms: index,
    end_ms: index + 1,
    text: token,
    confidence: null,
  }));
}

function wordsOf(utterance: TranscriptUtterance): TranscriptWord[] {
  if (Array.isArray(utterance.words) && utterance.words.length > 0) {
    return utterance.words.map((word) => ({ ...word }));
  }
  return tokenize(utterance.text);
}

function joinText(words: TranscriptWord[]): string {
  return words
    .map((word) => word.text.trim())
    .filter((word) => word.length > 0)
    .join(" ");
}

function replacementWords(span: CorrectionSpan, original: TranscriptWord[]): TranscriptWord[] {
  const tokens = span.text.trim().split(/\s+/).filter((token) => token.length > 0);
  const fromMs = span.from_ms ?? original[span.from_word_index]?.start_ms ?? 0;
  const toMs = span.to_ms ?? fromMs;
  return tokens.map((token, index) => ({
    id: newWordId(),
    start_ms: fromMs,
    end_ms: Math.max(fromMs, toMs),
    text: token,
    confidence: null,
  }));
}

/**
 * Applies one correction event to a provisional transcript.
 *
 * Final or superseded transcripts are never modified, so a late correction cannot
 * overwrite the final result. The input transcript is not mutated.
 */
export function applyCorrection(transcript: Transcript, event: CorrectionEvent): Transcript {
  if (transcript.status === "final" || transcript.status === "superseded") {
    return transcript;
  }
  const utterances = transcript.utterances.map((utterance) => ({
    ...utterance,
    words: Array.isArray(utterance.words) ? utterance.words.map((word) => ({ ...word })) : undefined,
  }));
  for (const span of event.spans ?? []) {
    const utterance = utterances.find((entry) => entry.id === span.utterance_id);
    if (utterance === undefined) continue;
    const hasRealWords = Array.isArray(utterance.words) && utterance.words.length > 0;
    const words = wordsOf(utterance);
    let from = span.from_word_index;
    let to = span.to_word_index;
    if (!Number.isInteger(from) || !Number.isInteger(to)) continue;
    if (from < 0 || to < from || to > words.length) {
      if (span.from_word_id) {
        const foundFrom = words.findIndex((word) => word.id === span.from_word_id);
        if (foundFrom >= 0) from = foundFrom;
      }
      if (span.to_word_id) {
        const foundTo = words.findIndex((word) => word.id === span.to_word_id);
        if (foundTo >= 0) to = foundTo + 1;
      }
    }
    if (from < 0 || to < from || to > words.length) continue;
    if (span.kind === "delete") {
      words.splice(from, Math.max(0, to - from));
    } else if (span.kind === "insert") {
      words.splice(from, 0, ...replacementWords(span, words));
    } else {
      const replacement = replacementWords(span, words);
      words.splice(from, Math.max(0, to - from), ...replacement);
    }
    utterance.text = joinText(words);
    if (hasRealWords) utterance.words = words;
  }
  return { ...transcript, utterances };
}

/** Returns whether a value looks like a transcript value. */
export function isTranscript(value: unknown): value is Transcript {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  return typeof record.status === "string" && Array.isArray(record.utterances);
}

/** Returns whether a value looks like a correction event payload. */
export function isCorrectionEvent(value: unknown): value is CorrectionEvent {
  if (typeof value !== "object" || value === null) return false;
  const record = value as Record<string, unknown>;
  return Array.isArray(record.spans);
}
