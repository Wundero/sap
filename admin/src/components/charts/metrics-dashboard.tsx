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
import { Input } from "@sap-admin/ui/components/input";
import { Skeleton } from "@sap-admin/ui/components/skeleton";
import { cn } from "@sap-admin/ui/lib/utils";
import { useQuery } from "@tanstack/react-query";

import { formatDuration } from "@/lib/format";
import { trpc } from "@/utils/trpc";

import { DurationHistogram } from "./duration-histogram";
import { ExternalIdBarChart } from "./external-id-bar-chart";
import {
  OutlierTable,
  type OutlierMetric,
} from "./outlier-table";
import { TokenAreaChart } from "./token-area-chart";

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

const OUTLIER_METRICS: { key: OutlierMetric; label: string }[] = [
  { key: "tokens", label: "Tokens" },
  { key: "duration", label: "Duration" },
  { key: "audio", label: "Audio" },
];

const dateInputClass =
  "h-8 w-auto min-w-0 rounded-none border border-input bg-transparent px-2.5 py-1 text-xs outline-none [color-scheme:light] placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-1 focus-visible:ring-ring/50 dark:bg-input/30 dark:[color-scheme:dark]";

const compactFormat = new Intl.NumberFormat("en-US", {
  notation: "compact",
  maximumFractionDigits: 1,
});
const fullFormat = new Intl.NumberFormat("en-US");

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

export function MetricsDashboard() {
  const [range, setRange] = useState<Range>(defaultRange);
  const [activePreset, setActivePreset] = useState<string | null>("7d");
  const [selectedExternalId, setSelectedExternalId] = useState<string>("");
  const [search, setSearch] = useState("");
  const [outlierMetric, setOutlierMetric] = useState<OutlierMetric>("tokens");

  const fromIso = range.from.toISOString();
  const toIso = range.to.toISOString();

  const summary = useQuery(
    trpc.metrics.summary.queryOptions({ from: fromIso, to: toIso }),
  );
  const byExternalId = useQuery(
    trpc.metrics.byExternalId.queryOptions({
      from: fromIso,
      to: toIso,
      limit: 100,
    }),
  );
  const timeSeries = useQuery(
    trpc.metrics.timeSeries.queryOptions({
      from: fromIso,
      to: toIso,
      granularity: range.granularity,
      ...(selectedExternalId ? { externalId: selectedExternalId } : {}),
    }),
  );
  const outliers = useQuery(
    trpc.metrics.outliers.queryOptions({
      from: fromIso,
      to: toIso,
      metric: outlierMetric,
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
  const totalTokens = s
    ? s.inputTokens + s.inputCachedTokens + s.outputTokens
    : 0;
  const stats = [
    {
      label: "Runs",
      value: s ? fullFormat.format(s.runs) : "—",
      hint: s ? `${s.distinctExternalIds} distinct clients` : undefined,
    },
    {
      label: "Total tokens",
      value: s ? compactFormat.format(totalTokens) : "—",
      hint: s ? `${compactFormat.format(s.inputCachedTokens)} cached` : undefined,
    },
    {
      label: "Audio time",
      value: s ? formatDuration(s.audioSeconds) : "—",
    },
    {
      label: "Avg duration",
      value:
        s && s.runs > 0 ? formatDuration(s.totalDurationMs / 1000 / s.runs) : "—",
    },
    {
      label: "Failures",
      value: s ? fullFormat.format(s.failures) : "—",
      hint: s ? `${fullFormat.format(s.escalations)} escalations` : undefined,
    },
  ];

  const ids = (byExternalId.data ?? []).map((row) => row.externalId);
  const searchLower = search.trim().toLowerCase();
  const filteredById = (byExternalId.data ?? []).filter((row) =>
    searchLower ? row.externalId.toLowerCase().includes(searchLower) : true,
  );
  const filteredOutliers = (outliers.data ?? []).filter((row) =>
    searchLower
      ? (row.externalId ?? "").toLowerCase().includes(searchLower)
      : true,
  );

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
            htmlFor="metrics-from"
            className="text-xs text-muted-foreground"
          >
            From
          </label>
          <input
            id="metrics-from"
            type="date"
            className={dateInputClass}
            value={toDateInput(range.from)}
            onChange={(event) => handleFromChange(event.target.value)}
          />
          <label
            htmlFor="metrics-to"
            className="text-xs text-muted-foreground"
          >
            To
          </label>
          <input
            id="metrics-to"
            type="date"
            className={dateInputClass}
            value={toDateInput(range.to)}
            onChange={(event) => handleToChange(event.target.value)}
          />
        </div>
      </div>

      <div className="flex flex-wrap items-center gap-3">
        <div className="flex items-center gap-2">
          <label
            htmlFor="metrics-client"
            className="text-xs text-muted-foreground"
          >
            Client
          </label>
          <select
            id="metrics-client"
            value={selectedExternalId}
            onChange={(event) => setSelectedExternalId(event.target.value)}
            className="h-8 max-w-56 rounded-none border border-input bg-transparent px-2 text-xs outline-none focus-visible:border-ring dark:bg-input/30"
          >
            <option value="">All clients</option>
            {ids.map((id) => (
              <option key={id} value={id}>
                {id}
              </option>
            ))}
          </select>
        </div>

        <div className="flex items-center gap-2">
          <label
            htmlFor="metrics-search"
            className="text-xs text-muted-foreground"
          >
            Search
          </label>
          <Input
            id="metrics-search"
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            placeholder="Filter client / outlier"
            className="h-8 w-56"
          />
        </div>

        <div className="ml-auto flex items-center gap-2">
          <span className="text-xs text-muted-foreground">Outlier metric</span>
          <div className="flex items-center gap-1">
            {OUTLIER_METRICS.map((metric) => (
              <Button
                key={metric.key}
                size="sm"
                variant={outlierMetric === metric.key ? "secondary" : "outline"}
                className={cn(outlierMetric === metric.key && "font-semibold")}
                onClick={() => setOutlierMetric(metric.key)}
              >
                {metric.label}
              </Button>
            ))}
          </div>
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
          title="Token usage"
          description={
            selectedExternalId
              ? `Input and output tokens for ${selectedExternalId}`
              : "Stacked input and output tokens over time"
          }
          loading={timeSeries.isLoading}
          className="lg:col-span-2"
        >
          <TokenAreaChart
            data={timeSeries.data ?? []}
            granularity={range.granularity}
          />
        </ChartCard>

        <ChartCard
          title="Tokens by client"
          description="Input + output tokens per external id"
          loading={byExternalId.isLoading}
        >
          <ExternalIdBarChart data={filteredById} />
        </ChartCard>

        <ChartCard
          title="Duration distribution"
          description="Average run duration per client"
          loading={byExternalId.isLoading}
        >
          <DurationHistogram data={filteredById} />
        </ChartCard>

        <Card className="lg:col-span-2">
          <CardHeader>
            <CardTitle>Outliers</CardTitle>
            <CardDescription>
              Runs exceeding {outlierMetric} by more than 3 standard deviations
            </CardDescription>
          </CardHeader>
          <CardContent>
            <OutlierTable
              data={filteredOutliers}
              metric={outlierMetric}
              loading={outliers.isLoading}
            />
          </CardContent>
        </Card>
      </div>
    </div>
  );
}
