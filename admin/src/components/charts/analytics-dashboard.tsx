"use client";

import { useState } from "react";

import { Button } from "@sap-admin/ui/components/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@sap-admin/ui/components/card";
import { Skeleton } from "@sap-admin/ui/components/skeleton";
import { cn } from "@sap-admin/ui/lib/utils";
import { useQuery } from "@tanstack/react-query";

import { formatDuration } from "@/lib/format";
import { trpc } from "@/utils/trpc";

import { ErrorPie } from "./error-pie";
import { EscalationChart } from "./escalation-chart";
import { LatencyHistogram } from "./latency-histogram";
import { ThroughputChart } from "./throughput-chart";

const DAY_MS = 24 * 60 * 60 * 1000;

type Granularity = "hour" | "day";

interface Range {
  from: Date;
  to: Date;
  granularity: Granularity;
}

const PRESETS = [
  { key: "24h", label: "24h", spanMs: DAY_MS, granularity: "hour" },
  { key: "7d", label: "7d", spanMs: 7 * DAY_MS, granularity: "day" },
  { key: "30d", label: "30d", spanMs: 30 * DAY_MS, granularity: "day" },
] as const;

const dateInputClass =
  "h-8 w-auto min-w-0 rounded-none border border-input bg-transparent px-2.5 py-1 text-xs outline-none [color-scheme:light] placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-1 focus-visible:ring-ring/50 dark:bg-input/30 dark:[color-scheme:dark]";

function defaultRange(): Range {
  const to = new Date();
  return { from: new Date(to.getTime() - 7 * DAY_MS), to, granularity: "day" };
}

function toDateInput(date: Date): string {
  const year = date.getFullYear();
  const month = String(date.getMonth() + 1).padStart(2, "0");
  const day = String(date.getDate()).padStart(2, "0");
  return `${year}-${month}-${day}`;
}

function fromDateInput(value: string, endOfDay: boolean): Date {
  const [year, month, day] = value.split("-").map(Number);
  const date = new Date(year, month - 1, day);
  if (endOfDay) date.setHours(23, 59, 59, 999);
  return date;
}

function granularityForSpan(from: Date, to: Date): Granularity {
  return to.getTime() - from.getTime() <= 2 * DAY_MS ? "hour" : "day";
}

function StatCard({
  label,
  value,
  hint,
  loading,
}: {
  label: string;
  value: string;
  hint?: string;
  loading?: boolean;
}) {
  return (
    <Card>
      <CardHeader>
        <CardDescription>{label}</CardDescription>
        {loading ? (
          <Skeleton className="h-7 w-24" />
        ) : (
          <CardTitle className="text-2xl font-semibold tracking-tight">
            {value}
          </CardTitle>
        )}
      </CardHeader>
      {hint ? (
        <CardContent>
          <span className="text-xs text-muted-foreground">{hint}</span>
        </CardContent>
      ) : null}
    </Card>
  );
}

function ChartCard({
  title,
  description,
  loading,
  className,
  children,
}: {
  title: string;
  description: string;
  loading?: boolean;
  className?: string;
  children: React.ReactNode;
}) {
  return (
    <Card className={className}>
      <CardHeader>
        <CardTitle>{title}</CardTitle>
        <CardDescription>{description}</CardDescription>
      </CardHeader>
      <CardContent>
        {loading ? (
          <Skeleton className="h-72 w-full" />
        ) : (
          <div className="h-72">{children}</div>
        )}
      </CardContent>
    </Card>
  );
}

export function AnalyticsDashboard() {
  const [range, setRange] = useState<Range>(defaultRange);
  const [activePreset, setActivePreset] = useState<string | null>("7d");

  const fromIso = range.from.toISOString();
  const toIso = range.to.toISOString();

  const summary = useQuery(trpc.analytics.summary.queryOptions());
  const throughput = useQuery(
    trpc.analytics.throughput.queryOptions({
      from: fromIso,
      to: toIso,
      granularity: range.granularity,
    }),
  );
  const errors = useQuery(trpc.analytics.errors.queryOptions());
  const escalations = useQuery(
    trpc.analytics.escalations.queryOptions({
      from: fromIso,
      to: toIso,
    }),
  );

  function applyPreset(spanMs: number, granularity: Granularity, key: string) {
    const to = new Date();
    setRange({ from: new Date(to.getTime() - spanMs), to, granularity });
    setActivePreset(key);
  }

  function handleFromChange(value: string) {
    if (!value) return;
    const from = fromDateInput(value, false);
    setActivePreset(null);
    setRange((prev) => {
      const to = from > prev.to ? from : prev.to;
      return { from, to, granularity: granularityForSpan(from, to) };
    });
  }

  function handleToChange(value: string) {
    if (!value) return;
    const to = fromDateInput(value, true);
    setActivePreset(null);
    setRange((prev) => {
      const from = to < prev.from ? to : prev.from;
      return { from, to, granularity: granularityForSpan(from, to) };
    });
  }

  const s = summary.data;
  const stats = [
    {
      label: "Jobs today",
      value: s ? String(s.totalJobsToday) : "—",
      hint: `${s?.totalJobs ?? 0} total`,
    },
    {
      label: "Completion rate",
      value: s ? `${s.completionRate.toFixed(1)}%` : "—",
    },
    {
      label: "Avg processing time",
      value: s ? formatDuration(s.avgProcessingSeconds) : "—",
    },
    {
      label: "Escalation rate",
      value: s ? `${s.escalationRate.toFixed(1)}%` : "—",
    },
    {
      label: "QA flag rate",
      value: s ? `${s.qaFlagRate.toFixed(1)}%` : "—",
    },
  ];

  return (
    <div className="flex flex-col gap-4">
      <div className="flex flex-wrap items-end gap-3">
        <div className="flex items-center gap-1">
          {PRESETS.map((preset) => (
            <Button
              key={preset.key}
              size="sm"
              variant={activePreset === preset.key ? "secondary" : "outline"}
              className={cn(activePreset === preset.key && "font-semibold")}
              onClick={() =>
                applyPreset(preset.spanMs, preset.granularity, preset.key)
              }
            >
              {preset.label}
            </Button>
          ))}
        </div>

        <div className="ml-auto flex items-center gap-2">
          <label
            htmlFor="analytics-from"
            className="text-xs text-muted-foreground"
          >
            From
          </label>
          <input
            id="analytics-from"
            type="date"
            className={dateInputClass}
            value={toDateInput(range.from)}
            onChange={(event) => handleFromChange(event.target.value)}
          />
          <label
            htmlFor="analytics-to"
            className="text-xs text-muted-foreground"
          >
            To
          </label>
          <input
            id="analytics-to"
            type="date"
            className={dateInputClass}
            value={toDateInput(range.to)}
            onChange={(event) => handleToChange(event.target.value)}
          />
        </div>
      </div>

      <div className="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-5">
        {stats.map((stat) => (
          <StatCard
            key={stat.label}
            label={stat.label}
            value={stat.value}
            hint={stat.hint}
            loading={summary.isLoading}
          />
        ))}
      </div>

      <div className="grid grid-cols-1 gap-4 lg:grid-cols-2">
        <ChartCard
          title="Throughput"
          description="Jobs submitted vs completed over time"
          loading={throughput.isLoading}
          className="lg:col-span-2"
        >
          <ThroughputChart
            data={throughput.data ?? []}
            granularity={range.granularity}
          />
        </ChartCard>

        <ChartCard
          title="Escalation rate"
          description="Share of completed jobs with escalated segments"
          loading={escalations.isLoading}
        >
          <EscalationChart data={escalations.data ?? []} />
        </ChartCard>

        <ChartCard
          title="Processing time"
          description="Distribution of average latency per bucket"
          loading={throughput.isLoading}
        >
          <LatencyHistogram data={throughput.data ?? []} />
        </ChartCard>

        <ChartCard
          title="Errors by stage"
          description="Where jobs fail in the pipeline"
          loading={errors.isLoading}
          className="lg:col-span-2"
        >
          <ErrorPie
            byStage={errors.data?.byStage ?? []}
            topMessages={errors.data?.topMessages ?? []}
          />
        </ChartCard>
      </div>
    </div>
  );
}
