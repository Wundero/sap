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

export interface ExternalIdRow {
  externalId: string;
  runs: number;
  inputTokens: number;
  outputTokens: number;
  audioSeconds: number;
  avgDurationMs: number;
}

const axisTick = { fontSize: 11, fill: "var(--muted-foreground)" } as const;

const tooltipStyle = {
  background: "var(--card)",
  border: "1px solid var(--border)",
  borderRadius: 0,
  fontSize: 12,
} as const;

function truncate(value: string): string {
  return value.length > 20 ? `${value.slice(0, 20)}…` : value;
}

export function ExternalIdBarChart({ data }: { data: ExternalIdRow[] }) {
  if (data.length === 0) {
    return (
      <Empty className="h-full">
        <EmptyTitle>No data yet</EmptyTitle>
        <EmptyDescription>No usage recorded in this period.</EmptyDescription>
      </Empty>
    );
  }

  const chartData = data.map((row) => ({
    name: truncate(row.externalId),
    fullName: row.externalId,
    tokens: row.inputTokens + row.outputTokens,
  }));

  const fullNames = new Map(chartData.map((row) => [row.name, row.fullName]));

  return (
    <ResponsiveContainer width="100%" height="100%">
      <BarChart
        data={chartData}
        layout="vertical"
        margin={{ top: 8, right: 12, left: 8, bottom: 0 }}
      >
        <CartesianGrid
          strokeDasharray="3 3"
          stroke="var(--border)"
          horizontal={false}
        />
        <XAxis type="number" tick={axisTick} tickLine={false} axisLine={false} />
        <YAxis
          type="category"
          dataKey="name"
          tick={axisTick}
          tickLine={false}
          axisLine={false}
          width={120}
        />
        <Tooltip
          contentStyle={tooltipStyle}
          labelStyle={{ color: "var(--muted-foreground)" }}
          labelFormatter={(label) => fullNames.get(String(label)) ?? label}
        />
        <Bar dataKey="tokens" name="Tokens" fill="var(--chart-4)" />
      </BarChart>
    </ResponsiveContainer>
  );
}
