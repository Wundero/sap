"use client";

import {
  Empty,
  EmptyDescription,
  EmptyTitle,
} from "@sap-admin/ui/components/empty";
import {
  CartesianGrid,
  Legend,
  Line,
  LineChart,
  ResponsiveContainer,
  Tooltip,
  XAxis,
  YAxis,
} from "recharts";

export interface EscalationPoint {
  day: string;
  escalationRate: number;
  avgConfidenceBefore: number | null;
  avgConfidenceAfter: number | null;
}

const axisTick = { fontSize: 11, fill: "var(--muted-foreground)" } as const;

const tooltipStyle = {
  background: "var(--card)",
  border: "1px solid var(--border)",
  borderRadius: 0,
  fontSize: 12,
} as const;

function formatDay(day: string): string {
  const date = new Date(`${day}T00:00:00`);
  if (Number.isNaN(date.getTime())) return day;
  return date.toLocaleDateString(undefined, { month: "short", day: "numeric" });
}

export function EscalationChart({ data }: { data: EscalationPoint[] }) {
  if (data.length === 0) {
    return (
      <Empty className="h-full">
        <EmptyTitle>No data yet</EmptyTitle>
        <EmptyDescription>No completed jobs in this period.</EmptyDescription>
      </Empty>
    );
  }

  const hasConfidence = data.some(
    (point) =>
      point.avgConfidenceBefore != null || point.avgConfidenceAfter != null,
  );

  const rateData = data.map((point) => ({
    ...point,
    label: formatDay(point.day),
  }));

  const confidenceData = data
    .filter(
      (point) =>
        point.avgConfidenceBefore != null || point.avgConfidenceAfter != null,
    )
    .map((point) => ({
      label: formatDay(point.day),
      before:
        point.avgConfidenceBefore != null
          ? point.avgConfidenceBefore * 100
          : null,
      after:
        point.avgConfidenceAfter != null ? point.avgConfidenceAfter * 100 : null,
    }));

  return (
    <div className="flex h-full flex-col gap-4">
      <div className="min-h-0 flex-1">
        <ResponsiveContainer width="100%" height="100%">
          <LineChart
            data={rateData}
            margin={{ top: 8, right: 12, left: -8, bottom: 0 }}
          >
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
              unit="%"
              tick={axisTick}
              tickLine={false}
              axisLine={false}
              domain={[0, "auto"]}
            />
            <Tooltip
              contentStyle={tooltipStyle}
              labelStyle={{ color: "var(--muted-foreground)" }}
            />
            <Line
              type="monotone"
              dataKey="escalationRate"
              name="Escalation rate"
              stroke="var(--chart-5)"
              strokeWidth={2}
              dot={false}
              activeDot={{ r: 3 }}
            />
          </LineChart>
        </ResponsiveContainer>
      </div>

      {hasConfidence && (
        <div className="min-h-0 flex-1">
          <ResponsiveContainer width="100%" height="100%">
            <LineChart
              data={confidenceData}
              margin={{ top: 8, right: 12, left: -8, bottom: 0 }}
            >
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
                unit="%"
                tick={axisTick}
                tickLine={false}
                axisLine={false}
                domain={[0, 100]}
              />
              <Tooltip
                contentStyle={tooltipStyle}
                labelStyle={{ color: "var(--muted-foreground)" }}
              />
              <Legend wrapperStyle={{ fontSize: 12 }} />
              <Line
                type="monotone"
                dataKey="before"
                name="Confidence before"
                stroke="var(--chart-2)"
                strokeWidth={2}
                dot={false}
                activeDot={{ r: 3 }}
              />
              <Line
                type="monotone"
                dataKey="after"
                name="Confidence after"
                stroke="var(--chart-3)"
                strokeWidth={2}
                dot={false}
                activeDot={{ r: 3 }}
              />
            </LineChart>
          </ResponsiveContainer>
        </div>
      )}
    </div>
  );
}
