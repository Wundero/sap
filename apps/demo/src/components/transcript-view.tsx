"use client";

import { Badge } from "@/components/ui/badge";
import type {
  RichTranscript as Transcript,
  RichUtterance as TranscriptUtterance,
} from "@/lib/client/transcript";
import { cn } from "@/lib/utils";

function formatTimestamp(ms: number): string {
  const totalTenths = Math.round(ms / 100);
  const tenths = totalTenths % 10;
  const totalSeconds = Math.floor(totalTenths / 10);
  const seconds = totalSeconds % 60;
  const minutes = Math.floor(totalSeconds / 60);
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}.${tenths}`;
}

const SPEAKER_CLASSES = [
  "bg-sky-100 text-sky-900 dark:bg-sky-950 dark:text-sky-200",
  "bg-emerald-100 text-emerald-900 dark:bg-emerald-950 dark:text-emerald-200",
  "bg-amber-100 text-amber-900 dark:bg-amber-950 dark:text-amber-200",
  "bg-violet-100 text-violet-900 dark:bg-violet-950 dark:text-violet-200",
  "bg-rose-100 text-rose-900 dark:bg-rose-950 dark:text-rose-200",
];

function speakerClass(key: string): string {
  let hash = 0;
  for (const char of key) hash = (hash * 31 + char.charCodeAt(0)) | 0;
  return SPEAKER_CLASSES[Math.abs(hash) % SPEAKER_CLASSES.length]!;
}

export function speakerLabel(utterance: TranscriptUtterance): string {
  if (!utterance.speaker) return "Speaker unknown";
  return (
    utterance.speaker.name ||
    utterance.speaker.external_id ||
    (utterance.speaker.id.startsWith("SPEAKER_")
      ? utterance.speaker.id
      : `Speaker ${utterance.speaker.id}`)
  );
}

export function TranscriptView({
  transcript,
  empty = "No transcript yet.",
  className,
}: {
  transcript: Transcript | null | undefined;
  empty?: string;
  className?: string;
}) {
  if (!transcript || transcript.utterances.length === 0) {
    return (
      <p className={cn("text-sm text-muted-foreground", className)}>{empty}</p>
    );
  }

  const provenance = transcript.model_provenance ?? [];
  return (
    <div className={cn("space-y-5", className)}>
      <div className="flex flex-wrap items-center gap-2">
        <Badge variant="outline">{transcript.status}</Badge>
        {transcript.language ? (
          <Badge variant="secondary">{transcript.language}</Badge>
        ) : null}
        {provenance.map((model, index) => (
          <Badge
            key={`${model.purpose}-${model.model}-${index}`}
            variant={model.status === "failed" ? "destructive" : "outline"}
            title={`${model.purpose}: ${model.model} ${model.version} (${model.status})${model.error ? ` — ${model.error}` : ""}`}
          >
            {model.purpose} · {model.model} · {model.status}
          </Badge>
        ))}
      </div>

      {transcript.warnings?.length ? (
        <ul className="space-y-1 rounded-lg border border-amber-300/60 bg-amber-50 px-3 py-2 text-xs text-amber-900 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
          {transcript.warnings.map((warning) => (
            <li key={warning}>{warning}</li>
          ))}
        </ul>
      ) : null}

      <ol className="space-y-3">
        {transcript.utterances.map((utterance) => {
          const key = utterance.speaker?.id ?? "unknown";
          const words = utterance.words ?? [];
          return (
            <li
              key={utterance.id}
              className="rounded-xl border bg-card px-4 py-3 shadow-xs"
            >
              <div className="mb-2 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                <span
                  className={cn(
                    "inline-flex items-center rounded-full px-2 py-0.5 font-medium",
                    speakerClass(key),
                  )}
                >
                  {speakerLabel(utterance)}
                </span>
                <span className="font-mono tabular-nums">
                  {formatTimestamp(utterance.start_ms)} →{" "}
                  {formatTimestamp(utterance.end_ms)}
                </span>
                {utterance.flagged_for_review ? (
                  <Badge variant="destructive">Review</Badge>
                ) : null}
                {utterance.agreement_score !== null &&
                utterance.agreement_score !== undefined ? (
                  <span>
                    agreement {Math.round(utterance.agreement_score * 100)}%
                  </span>
                ) : null}
              </div>
              <p className="text-sm leading-7">
                {words.length > 0
                  ? words.map((word, index) => (
                      <span
                        key={word.id ?? index}
                        title={`${formatTimestamp(word.start_ms)} → ${formatTimestamp(word.end_ms)}${
                          word.confidence !== null &&
                          word.confidence !== undefined
                            ? ` · confidence ${Math.round(word.confidence * 100)}%`
                            : ""
                        }`}
                      >
                        {word.text}
                      </span>
                    ))
                  : utterance.text}
              </p>
            </li>
          );
        })}
      </ol>
    </div>
  );
}

export function TranscriptBundle({ bundle }: { bundle: unknown }) {
  const typed = bundle as {
    parts?: {
      channel_index: number | null;
      transcript: Transcript | null;
      status?: string;
    }[];
    provisional?: Transcript | null;
  } | null;
  const transcripts = (typed?.parts ?? [])
    .map((part) => part.transcript)
    .filter((transcript): transcript is Transcript =>
      Boolean(transcript?.utterances?.length),
    );
  if (transcripts.length === 0) {
    return (
      <p className="text-sm text-muted-foreground">
        No final transcript is stored yet.
      </p>
    );
  }
  return (
    <div className="space-y-6">
      {transcripts.map((transcript, index) => (
        <TranscriptView key={index} transcript={transcript} />
      ))}
    </div>
  );
}
