/** Transcript values and application of durable rolling correction spans. */

export type ModelPurpose = "asr" | "diarization" | "embedding" | "alignment";
export type ModelStatus = "succeeded" | "failed" | "skipped";

export interface ModelProvenance {
  model: string;
  version: string;
  purpose: ModelPurpose;
  status: ModelStatus;
  error: string | null;
  manifest_id: string | null;
}

export interface TranscriptWord {
  id?: string;
  start_ms: number;
  end_ms: number;
  text: string;
  confidence?: number | null;
}

export interface TranscriptEchoInfo {
  reason: string;
  delay_ms: number;
  level_db: number;
  residual_ratio: number;
  text_similarity: number;
}

export type LanguageSource = "detected" | "inherited" | "caller";

export type FlagReason =
  | "low_agreement"
  | "low_word_confidence"
  | "uncertain_language"
  | "repetition"
  | "implausible_text_length"
  | "unknown_word_confidence"
  | "truncated_output"
  | "uncertain_speech_detection"
  | "prompt_echo"
  | "subtitle_credit";

export interface TranscriptUtterance {
  id: string;
  start_ms: number;
  end_ms: number;
  text: string;
  speaker?: Record<string, unknown> | null;
  words?: TranscriptWord[];
  echo?: TranscriptEchoInfo | null;
  agreement_score?: number | null;
  confidence_score?: number | null;
  flagged_for_review?: boolean;
  flag_reasons?: FlagReason[];
  contested_spans?: Record<string, unknown>[];
  language?: string | null;
  language_confidence?: number | null;
  language_source?: LanguageSource | null;
}

export interface TranscriptSpeechDisagreement {
  start_ms: number;
  end_ms: number;
}

export interface InventedTextRemovals {
  prompt_echo?: number;
  subtitle_credit?: number;
}

export interface LanguageEvidence {
  allowed_mass: number | null;
  fallback_used: boolean;
  low_score: boolean;
}

export interface Transcript {
  invented_text_removed?: InventedTextRemovals;
  status: "provisional" | "final" | "superseded" | string;
  language?: string | null;
  language_evidence?: LanguageEvidence | null;
  languages?: string[];
  utterances: TranscriptUtterance[];
  model_provenance?: ModelProvenance[];
  skipped_audio_ms?: number;
  speech_disagreements?: TranscriptSpeechDisagreement[];
  second_check_model_ms?: number | null;
  warnings?: string[];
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

function replacementWords(
  span: CorrectionSpan,
  original: TranscriptWord[],
  fromIndex: number,
): TranscriptWord[] {
  const tokens = span.text.trim().split(/\s+/).filter((token) => token.length > 0);
  const fromMs = span.from_ms ?? original[fromIndex]?.start_ms ?? 0;
  const toMs = span.to_ms ?? fromMs;
  return tokens.map((token) => ({
    id: newWordId(),
    start_ms: fromMs,
    end_ms: Math.max(fromMs, toMs),
    text: token,
    confidence: null,
  }));
}

interface ResolvedSpan {
  span: CorrectionSpan;
  from: number;
  to: number;
  order: number;
}

/**
 * Resolves a span against the pre-correction word snapshot.
 *
 * Stable word IDs win when they match; indices are only a fallback so all spans in
 * one event can be interpreted against the same original transcript.
 */
function resolveSpan(span: CorrectionSpan, original: TranscriptWord[], order: number): ResolvedSpan | null {
  if (span.kind === "insert") {
    const index = span.from_word_index;
    if (!Number.isInteger(index) || index < 0 || index > original.length) return null;
    return { span, from: index, to: index, order };
  }
  let from = span.from_word_index;
  let to = span.to_word_index;
  if (span.from_word_id) {
    const found = original.findIndex((word) => word.id === span.from_word_id);
    if (found >= 0) from = found;
  }
  if (span.to_word_id) {
    const found = original.findIndex((word) => word.id === span.to_word_id);
    if (found >= 0) to = found + 1;
  }
  if (
    !Number.isInteger(from) ||
    !Number.isInteger(to) ||
    from < 0 ||
    to < from ||
    to > original.length
  ) {
    return null;
  }
  return { span, from, to, order };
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
  const spans = event.spans ?? [];
  for (const utterance of utterances) {
    const matching = spans.filter((span) => span.utterance_id === utterance.id);
    if (matching.length === 0) continue;
    const hasRealWords = Array.isArray(utterance.words) && utterance.words.length > 0;
    const original = wordsOf(utterance);
    const resolved = matching
      .map((span, order) => resolveSpan(span, original, order))
      .filter((resolved): resolved is ResolvedSpan => resolved !== null)
      .sort((left, right) => {
        if (left.from !== right.from) return left.from - right.from;
        if (left.span.kind === "insert" && right.span.kind !== "insert") return -1;
        if (right.span.kind === "insert" && left.span.kind !== "insert") return 1;
        return left.order - right.order;
      });
    if (resolved.length === 0) continue;
    const nextWords: TranscriptWord[] = [];
    let cursor = 0;
    for (const entry of resolved) {
      if (entry.from < cursor) continue;
      while (cursor < entry.from) {
        nextWords.push(original[cursor]);
        cursor += 1;
      }
      if (entry.span.kind !== "delete") {
        nextWords.push(...replacementWords(entry.span, original, entry.from));
      }
      if (entry.span.kind !== "insert") cursor = entry.to;
    }
    while (cursor < original.length) {
      nextWords.push(original[cursor]);
      cursor += 1;
    }
    utterance.text = joinText(nextWords);
    if (hasRealWords) utterance.words = nextWords;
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
