"use client";

import {
  Empty,
  EmptyDescription,
  EmptyTitle,
} from "@sap-admin/ui/components/empty";
import {
  Area,
  AreaChart,
  CartesianGrid,
  Legend,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";

export interface ThroughputPoint {
  bucket: string;
  submitted: number;
  completed: number;
  avgLatencySeconds: number;
}

const axisTick = { fontSize: 11, fill: "var(--muted-foreground)" } as const;

function formatBucket(bucket: string, granularity: "hour" | "day"): string {
  const date = new Date(bucket);
  if (Number.isNaN(date.getTime())) return bucket;
  if (granularity === "hour") {
    return `${date.toLocaleDateString(undefined, {
      month: "short",
      day: "numeric",
    })} ${date.toLocaleTimeString(undefined, {
      hour: "2-digit",
      minute: "2-digit",
    })}`;
  }
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

export function ThroughputChart({
  data,
  granularity,
}: {
  data: ThroughputPoint[];
  granularity: "hour" | "day";
}) {
  if (data.length === 0) {
    return (
      <Empty className="h-full">
        <EmptyTitle>No data yet</EmptyTitle>
        <EmptyDescription>No jobs recorded in this period.</EmptyDescription>
      </Empty>
    );
  }

  const chartData = data.map((point) => ({
    ...point,
    label: formatBucket(point.bucket, granularity),
  }));

  return (
    <ResponsiveContainer width="100%" height="100%">
      <AreaChart
        data={chartData}
        margin={{ top: 8, right: 12, left: -8, bottom: 0 }}
      >
        <defs>
          <linearGradient id="fillSubmitted" x1="0" y1="0" x2="0" y2="1">
            <stop offset="5%" stopColor="var(--chart-1)" stopOpacity={0.24} />
            <stop offset="95%" stopColor="var(--chart-1)" stopOpacity={0} />
          </linearGradient>
          <linearGradient id="fillCompleted" x1="0" y1="0" x2="0" y2="1">
            <stop offset="5%" stopColor="var(--chart-2)" stopOpacity={0.24} />
            <stop offset="95%" stopColor="var(--chart-2)" stopOpacity={0} />
          </linearGradient>
        </defs>
        <CartesianGrid
          strokeDasharray="3 3"
          stroke="var(--border)"
          vertical={false}
        />
        <XAxis
          dataKey="label"
          tick={axisTick}
          tickLine={false}
          axisLine={false}
          minTickGap={24}
          interval="preserveStartEnd"
        />
        <YAxis
          allowDecimals={false}
          tick={axisTick}
          tickLine={false}
          axisLine={false}
        />
        <Tooltip
          contentStyle={{
            background: "var(--card)",
            border: "1px solid var(--border)",
            borderRadius: 0,
            fontSize: 12,
          }}
          labelStyle={{ color: "var(--muted-foreground)" }}
        />
        <Legend wrapperStyle={{ fontSize: 12 }} />
        <Area
          type="monotone"
          dataKey="submitted"
          name="Submitted"
          stroke="var(--chart-1)"
          strokeWidth={2}
          fill="url(#fillSubmitted)"
          dot={false}
          activeDot={{ r: 3 }}
        />
        <Area
          type="monotone"
          dataKey="completed"
          name="Completed"
          stroke="var(--chart-2)"
          strokeWidth={2}
          fill="url(#fillCompleted)"
          dot={false}
          activeDot={{ r: 3 }}
        />
      </AreaChart>
    </ResponsiveContainer>
  );
}
