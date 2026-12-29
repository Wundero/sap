export interface RunMetrics {
  audio?: {
    durationMs?: number;
    bytes?: number;
    channels?: number;
    mediaType?: string;
  };
  handling?: {
    finalAudioMs?: number;
    serverLiveAudioMs?: number;
    localDraftAudioMs?: number;
  };
  localDraft?: {
    modelId?: string;
    loadMs?: number;
    fallbackAt?: string;
    fallbackReason?: string;
    draftCount?: number;
    lastDraftAt?: string;
  };
}

export type MetricsPatch = {
  [K in keyof RunMetrics]?: Partial<NonNullable<RunMetrics[K]>>;
};

export function mergeMetrics(
  current: RunMetrics,
  patch: MetricsPatch,
): RunMetrics {
  const next: RunMetrics = { ...current };
  for (const key of Object.keys(patch) as (keyof RunMetrics)[]) {
    const group = patch[key];
    if (!group) continue;
    next[key] = Object.assign({}, current[key], group) as never;
  }
  return next;
}

export function splitLiveAudio(
  draftSource: "server" | "local",
  startedAtMs: number,
  stoppedAtMs: number,
  fallbackAtMs?: number,
): { localDraftAudioMs: number; serverLiveAudioMs: number } {
  const total = Math.max(0, stoppedAtMs - startedAtMs);
  if (draftSource === "server") {
    return { localDraftAudioMs: 0, serverLiveAudioMs: total };
  }
  if (fallbackAtMs === undefined) {
    return { localDraftAudioMs: total, serverLiveAudioMs: 0 };
  }
  const elapsed = Math.min(total, Math.max(0, fallbackAtMs - startedAtMs));
  return { localDraftAudioMs: elapsed, serverLiveAudioMs: total - elapsed };
}

export interface CostRates {
  currency: string;
  finalAudioMinute: number | null;
  liveAudioMinute: number | null;
  localDraftMinute: number | null;
}

export interface CostItem {
  key: "final" | "live" | "local";
  label: string;
  audioMs: number | null;
  minutes: number | null;
  ratePerMinute: number | null;
  cost: number | null;
}

export function calculateCost(
  metrics: RunMetrics,
  rates: CostRates,
): { items: CostItem[]; total: number | null } {
  const handling = metrics.handling ?? {};
  const definitions = [
    {
      key: "final",
      label: "Final processing",
      audioMs: handling.finalAudioMs,
      rate: rates.finalAudioMinute,
    },
    {
      key: "live",
      label: "Server live transcription",
      audioMs: handling.serverLiveAudioMs,
      rate: rates.liveAudioMinute,
    },
    {
      key: "local",
      label: "On-device drafting",
      audioMs: handling.localDraftAudioMs,
      rate: rates.localDraftMinute,
    },
  ] as const;

  const items: CostItem[] = definitions.map((definition) => {
    const audioMs = definition.audioMs ?? null;
    const minutes = audioMs === null ? null : audioMs / 60_000;
    const cost =
      audioMs === null
        ? null
        : audioMs === 0
          ? 0
          : definition.rate === null || minutes === null
            ? null
            : minutes * definition.rate;
    return {
      key: definition.key,
      label: definition.label,
      audioMs,
      minutes,
      ratePerMinute: definition.rate,
      cost,
    };
  });

  const total = items.some((item) => item.cost === null)
    ? null
    : items.reduce((sum, item) => sum + (item.cost ?? 0), 0);
  return { items, total };
}

export interface RunTiming {
  key:
    | "prepare"
    | "first_draft"
    | "stop_to_ready"
    | "submit_to_ready"
    | "total";
  label: string;
  ms: number;
}

export function computeRunTimings(
  run: {
    createdAt: Date | string;
    submittedAt?: Date | string | null;
    completedAt?: Date | string | null;
  },
  events: readonly { type: string; at: Date | string }[],
): RunTiming[] {
  const parse = (value: Date | string | null | undefined): number | null => {
    if (value === null || value === undefined) return null;
    const ms = value instanceof Date ? value.getTime() : Date.parse(value);
    return Number.isFinite(ms) ? ms : null;
  };
  const eventAt = (type: string): number | null => {
    const matches = events
      .filter((event) => event.type === type)
      .map((event) => parse(event.at))
      .filter((value): value is number => value !== null)
      .sort((a, b) => a - b);
    return matches[0] ?? null;
  };

  const created = parse(run.createdAt);
  const completed = parse(run.completedAt);
  const submitted = parse(run.submittedAt);
  const captureStarted = eventAt("capture_started");
  const captureStopped = eventAt("capture_stopped");
  const firstDrafts = [
    eventAt("first_local_draft"),
    eventAt("first_server_draft"),
  ]
    .filter(
      (value): value is number =>
        value !== null && captureStarted !== null && value >= captureStarted,
    )
    .sort((a, b) => a - b);
  const firstDraft = firstDrafts[0];

  const timings: RunTiming[] = [];
  if (
    created !== null &&
    captureStarted !== null &&
    captureStarted >= created
  ) {
    timings.push({
      key: "prepare",
      label: "Create → capture",
      ms: captureStarted - created,
    });
  }
  if (captureStarted !== null && firstDraft !== undefined) {
    timings.push({
      key: "first_draft",
      label: "Capture → first draft",
      ms: firstDraft - captureStarted,
    });
  }
  if (
    completed !== null &&
    captureStopped !== null &&
    completed >= captureStopped
  ) {
    timings.push({
      key: "stop_to_ready",
      label: "Stop → final ready",
      ms: completed - captureStopped,
    });
  }
  if (completed !== null && submitted !== null && completed >= submitted) {
    timings.push({
      key: "submit_to_ready",
      label: "Submit → final ready",
      ms: completed - submitted,
    });
  }
  if (completed !== null && created !== null && completed >= created) {
    timings.push({
      key: "total",
      label: "Create → final ready",
      ms: completed - created,
    });
  }
  return timings;
}

export function formatCurrency(amount: number, currency: string): string {
  try {
    return new Intl.NumberFormat("en-US", {
      style: "currency",
      currency,
      maximumFractionDigits: 4,
    }).format(amount);
  } catch {
    return `${amount.toFixed(4)} ${currency}`;
  }
}

export function formatDuration(ms: number | undefined): string {
  if (ms === undefined || !Number.isFinite(ms)) return "—";
  if (ms < 1000) return `${Math.round(ms)} ms`;
  const seconds = ms / 1000;
  if (seconds < 60) return `${seconds.toFixed(seconds < 10 ? 2 : 1)} s`;
  return `${Math.floor(seconds / 60)}m ${Math.round(seconds % 60)}s`;
}

export function formatBytes(bytes: number | undefined): string {
  if (bytes === undefined || !Number.isFinite(bytes)) return "—";
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
}
