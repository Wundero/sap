"use client";

import {
  Empty,
  EmptyDescription,
  EmptyTitle,
} from "@sap-admin/ui/components/empty";
import {
  Bar,
  BarChart,
  CartesianGrid,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";

export interface DurationSample {
  avgDurationMs: number;
}

const axisTick = { fontSize: 11, fill: "var(--muted-foreground)" } as const;

const BUCKETS = [
  { label: "0–1s", min: 0, max: 1_000 },
  { label: "1–5s", min: 1_000, max: 5_000 },
  { label: "5–30s", min: 5_000, max: 30_000 },
  { label: "30s–2m", min: 30_000, max: 120_000 },
  { label: "2m+", min: 120_000, max: Number.POSITIVE_INFINITY },
] as const;

export function DurationHistogram({ data }: { data: DurationSample[] }) {
  const samples = data
    .map((row) => row.avgDurationMs)
    .filter((value) => Number.isFinite(value));

  if (samples.length === 0) {
    return (
      <Empty className="h-full">
        <EmptyTitle>No data yet</EmptyTitle>
        <EmptyDescription>No duration samples available.</EmptyDescription>
      </Empty>
    );
  }

  const rows = BUCKETS.map((bucket) => ({
    name: bucket.label,
    count: samples.filter(
      (value) => value >= bucket.min && value < bucket.max,
    ).length,
  }));

  return (
    <ResponsiveContainer width="100%" height="100%">
      <BarChart
        data={rows}
        margin={{ top: 8, right: 12, left: -8, bottom: 0 }}
      >
        <CartesianGrid
          strokeDasharray="3 3"
          stroke="var(--border)"
          vertical={false}
        />
        <XAxis
          dataKey="name"
          tick={axisTick}
          tickLine={false}
          axisLine={false}
        />
        <YAxis
          allowDecimals={false}
          tick={axisTick}
          tickLine={false}
          axisLine={false}
        />
        <Tooltip
          cursor={{ fill: "var(--muted)", opacity: 0.35 }}
          contentStyle={{
            background: "var(--card)",
            border: "1px solid var(--border)",
            borderRadius: 0,
            fontSize: 12,
          }}
          labelStyle={{ color: "var(--muted-foreground)" }}
        />
        <Bar dataKey="count" name="Clients" fill="var(--chart-5)" />
      </BarChart>
    </ResponsiveContainer>
  );
}
