"use client";

import {
  Empty,
  EmptyDescription,
  EmptyTitle,
} from "@sap-admin/ui/components/empty";
import {
  Cell,
  Legend,
  Pie,
  PieChart,
  ResponsiveContainer,
  Tooltip,
} from "recharts";

export interface ErrorSlice {
  stageName: string;
  count: number;
}

export interface ErrorMessage {
  errorMessage: string | null;
  count: number;
}

const COLORS = [
  "var(--chart-1)",
  "var(--chart-2)",
  "var(--chart-3)",
  "var(--chart-4)",
  "var(--chart-5)",
] as const;

function truncateLabel(value: string): string {
  return value.length > 42 ? `${value.slice(0, 42)}…` : value;
}

export function ErrorPie({
  byStage,
  topMessages,
}: {
  byStage: ErrorSlice[];
  topMessages: ErrorMessage[];
}) {
  let slices = byStage;
  if (slices.length === 0) {
    slices = topMessages.map((message) => ({
      stageName: truncateLabel(message.errorMessage ?? "Unknown error"),
      count: message.count,
    }));
  }

  slices = slices.filter((slice) => slice.count > 0);

  if (slices.length === 0) {
    return (
      <Empty className="h-full">
        <EmptyTitle>No errors</EmptyTitle>
        <EmptyDescription>No failed jobs recorded.</EmptyDescription>
      </Empty>
    );
  }

  return (
    <ResponsiveContainer width="100%" height="100%">
      <PieChart margin={{ top: 8, right: 12, left: -8, bottom: 8 }}>
        <Pie
          data={slices}
          dataKey="count"
          nameKey="stageName"
          innerRadius="55%"
          outerRadius="80%"
          paddingAngle={2}
          stroke="var(--card)"
          strokeWidth={1}
        >
          {slices.map((slice, index) => (
            <Cell key={slice.stageName} fill={COLORS[index % COLORS.length]} />
          ))}
        </Pie>
        <Tooltip
          contentStyle={{
            background: "var(--card)",
            border: "1px solid var(--border)",
            borderRadius: 0,
            fontSize: 12,
          }}
          labelStyle={{ color: "var(--muted-foreground)" }}
        />
        <Legend
          layout="vertical"
          align="right"
          verticalAlign="middle"
          wrapperStyle={{ fontSize: 11 }}
        />
      </PieChart>
    </ResponsiveContainer>
  );
}
