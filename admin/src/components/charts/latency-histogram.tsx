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

import type { ThroughputPoint } from "./throughput-chart";

const axisTick = { fontSize: 11, fill: "var(--muted-foreground)" } as const;

const BUCKETS = [
  { label: "0–30s", min: 0, max: 30 },
  { label: "30–60s", min: 30, max: 60 },
  { label: "1–2m", min: 60, max: 120 },
  { label: "2–5m", min: 120, max: 300 },
  { label: "5m+", min: 300, max: Number.POSITIVE_INFINITY },
] as const;

export function LatencyHistogram({ data }: { data: ThroughputPoint[] }) {
  const samples = data
    .map((point) => point.avgLatencySeconds)
    .filter((value) => Number.isFinite(value));

  if (samples.length === 0) {
    return (
      <Empty className="h-full">
        <EmptyTitle>No data yet</EmptyTitle>
        <EmptyDescription>No processing-time samples available.</EmptyDescription>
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
        <Bar dataKey="count" name="Buckets" fill="var(--chart-3)" />
      </BarChart>
    </ResponsiveContainer>
  );
}
