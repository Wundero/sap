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

export function mergeMetrics(current: RunMetrics, patch: MetricsPatch): RunMetrics {
  const next: RunMetrics = { ...current };
  for (const key of Object.keys(patch) as (keyof RunMetrics)[]) {
    next[key] = { ...(current[key] ?? {}), ...(patch[key] ?? {}) } as never;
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
  audioMs: number;
  minutes: number;
  ratePerMinute: number | null;
  cost: number | null;
}

export function calculateCost(
  metrics: RunMetrics,
  rates: CostRates,
): { items: CostItem[]; total: number | null } {
  const handling = metrics.handling ?? {};
  const definitions = [
    { key: "final", label: "Final processing", audioMs: handling.finalAudioMs ?? 0, rate: rates.finalAudioMinute },
    { key: "live", label: "Server live transcription", audioMs: handling.serverLiveAudioMs ?? 0, rate: rates.liveAudioMinute },
    { key: "local", label: "On-device drafting", audioMs: handling.localDraftAudioMs ?? 0, rate: rates.localDraftMinute },
  ] as const;

  const items: CostItem[] = definitions.map((definition) => {
    const minutes = definition.audioMs / 60_000;
    const cost =
      definition.audioMs === 0
        ? 0
        : definition.rate === null
          ? null
          : minutes * definition.rate;
    return {
      key: definition.key,
      label: definition.label,
      audioMs: definition.audioMs,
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
