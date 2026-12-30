"use client";

import { Calculator, Clock3, Gauge } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  calculateCost,
  computeRunTimings,
  formatBytes,
  formatCurrency,
  formatDuration,
  type CostRates,
} from "@/lib/analytics";
import type { RunDto, RunEventDto } from "@/lib/client/types";
import { cn } from "@/lib/utils";

function Stat({
  label,
  value,
  hint,
}: {
  label: string;
  value: string;
  hint?: string;
}) {
  return (
    <div className="rounded-lg border bg-muted/20 px-3 py-2.5">
      <dt className="text-[11px] font-medium uppercase tracking-wide text-muted-foreground">
        {label}
      </dt>
      <dd
        className="mt-0.5 truncate text-sm font-medium tabular-nums"
        title={value}
      >
        {value}
      </dd>
      {hint ? (
        <dd className="truncate text-[11px] text-muted-foreground">{hint}</dd>
      ) : null}
    </div>
  );
}

export function AnalyticsPanel({
  run,
  events,
  rates,
  className,
}: {
  run: RunDto;
  events: RunEventDto[];
  rates: CostRates;
  className?: string;
}) {
  const metrics = run.metrics;
  const timings = computeRunTimings(run, events);
  const cost = calculateCost(metrics, rates);
  const local = metrics.localDraft;

  return (
    <div className={cn("grid gap-4 xl:grid-cols-2", className)}>
      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2 text-base">
            <Gauge className="size-4" /> Observed measurements
          </CardTitle>
          <CardDescription>
            Collected by the app and SAP responses. No hardware counters.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-5">
          <dl className="grid grid-cols-2 gap-2 sm:grid-cols-3">
            <Stat
              label="Audio"
              value={formatDuration(metrics.audio?.durationMs)}
            />
            <Stat label="Bytes" value={formatBytes(metrics.audio?.bytes)} />
            <Stat
              label="Format"
              value={metrics.audio?.mediaType ?? "—"}
              hint={
                metrics.audio?.channels
                  ? `${metrics.audio.channels} channel(s)`
                  : undefined
              }
            />
            <Stat
              label="Final audio"
              value={formatDuration(metrics.handling?.finalAudioMs)}
            />
            <Stat
              label="Server live audio"
              value={formatDuration(metrics.handling?.serverLiveAudioMs)}
            />
            <Stat
              label="On-device audio"
              value={formatDuration(metrics.handling?.localDraftAudioMs)}
            />
          </dl>

          {local ? (
            <div className="space-y-2 rounded-xl border bg-muted/20 p-3">
              <p className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
                On-device drafts
              </p>
              <dl className="grid grid-cols-2 gap-2 sm:grid-cols-4">
                <Stat label="Model" value={local.modelId ?? "—"} />
                <Stat label="Load time" value={formatDuration(local.loadMs)} />
                <Stat
                  label="Drafts"
                  value={
                    local.draftCount === undefined
                      ? "—"
                      : String(local.draftCount)
                  }
                />
                <Stat
                  label="Fallback"
                  value={
                    (metrics.handling?.localDraftAudioMs ?? 0) > 0 &&
                    local.fallbackAt
                      ? "Mid-run"
                      : local.fallbackReason
                        ? "At load"
                        : "No"
                  }
                />
              </dl>
              {local.fallbackReason ? (
                <p className="text-xs text-muted-foreground">
                  Fallback reason: {local.fallbackReason}
                </p>
              ) : null}
            </div>
          ) : null}
        </CardContent>
      </Card>

      <div className="space-y-4">
        <Card>
          <CardHeader>
            <CardTitle className="flex items-center gap-2 text-base">
              <Clock3 className="size-4" /> Observed timings
            </CardTitle>
            <CardDescription>
              Browser stamps are precise; final readiness is a polling
              observation. Treat completion latency as coarse.
            </CardDescription>
          </CardHeader>
          <CardContent>
            {timings.length === 0 ? (
              <p className="text-sm text-muted-foreground">
                No timing checkpoints have been recorded yet.
              </p>
            ) : (
              <dl className="divide-y">
                {timings.map((timing) => (
                  <div
                    key={timing.key}
                    className="flex items-center justify-between gap-4 py-2 text-sm"
                  >
                    <dt className="text-muted-foreground">{timing.label}</dt>
                    <dd className="font-mono tabular-nums">
                      {formatDuration(timing.ms)}
                    </dd>
                  </div>
                ))}
              </dl>
            )}
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle className="flex items-center gap-2 text-base">
              <Calculator className="size-4" /> Coarse cost estimate
            </CardTitle>
            <CardDescription>
              Captured-audio minutes × current Settings rates. It is not SAP
              compute usage or a bill.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-3">
            <div className="overflow-x-auto">
              <table className="w-full text-sm">
                <thead>
                  <tr className="border-b text-left text-xs text-muted-foreground">
                    <th className="pb-2 font-medium">Driver</th>
                    <th className="pb-2 text-right font-medium">Audio</th>
                    <th className="pb-2 text-right font-medium">Rate / min</th>
                    <th className="pb-2 text-right font-medium">Estimate</th>
                  </tr>
                </thead>
                <tbody>
                  {cost.items.map((item) => (
                    <tr key={item.key} className="border-b last:border-0">
                      <td className="py-2">{item.label}</td>
                      <td className="py-2 text-right font-mono tabular-nums">
                        {formatDuration(item.audioMs ?? undefined)}
                      </td>
                      <td className="py-2 text-right font-mono tabular-nums">
                        {item.ratePerMinute === null ? (
                          <span className="text-muted-foreground">
                            unpriced
                          </span>
                        ) : (
                          formatCurrency(item.ratePerMinute, rates.currency)
                        )}
                      </td>
                      <td className="py-2 text-right font-mono tabular-nums">
                        {item.cost === null ? (
                          <Badge variant="outline">gap</Badge>
                        ) : (
                          formatCurrency(item.cost, rates.currency)
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
            <div className="flex items-center justify-between rounded-lg bg-muted/40 px-3 py-2">
              <span className="text-sm text-muted-foreground">
                {cost.total === null
                  ? "Set every rate with a positive quantity to get a total."
                  : "Estimated total"}
              </span>
              <span className="font-mono text-sm font-semibold tabular-nums">
                {cost.total === null
                  ? "Incomplete"
                  : formatCurrency(cost.total, rates.currency)}
              </span>
            </div>
          </CardContent>
        </Card>
      </div>
    </div>
  );
}
