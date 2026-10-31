"use client";

import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from "@sap-admin/ui/components/empty";
import { Skeleton } from "@sap-admin/ui/components/skeleton";

import { Badge } from "@/components/ui/badge";
import { formatDuration, truncateId } from "@/lib/format";

export type OutlierMetric = "tokens" | "duration" | "audio";

export interface OutlierRow {
  runId: string;
  externalId: string | null;
  value: number;
}

const METRIC_LABEL: Record<OutlierMetric, string> = {
  tokens: "Tokens",
  duration: "Duration",
  audio: "Audio",
};

function formatValue(metric: OutlierMetric, value: number): string {
  if (metric === "tokens") return value.toLocaleString();
  if (metric === "duration") return formatDuration(value / 1000);
  return formatDuration(value);
}

function TableSkeleton() {
  return (
    <div className="space-y-2 py-1">
      {Array.from({ length: 5 }).map((_, i) => (
        <Skeleton key={i} className="h-9 w-full" />
      ))}
    </div>
  );
}

export function OutlierTable({
  data,
  metric,
  loading,
}: {
  data: OutlierRow[];
  metric: OutlierMetric;
  loading: boolean;
}) {
  if (loading) {
    return <TableSkeleton />;
  }

  if (data.length === 0) {
    return (
      <Empty>
        <EmptyHeader>
          <EmptyTitle>No outliers</EmptyTitle>
          <EmptyDescription>
            No runs exceeded the anomaly threshold in this period.
          </EmptyDescription>
        </EmptyHeader>
      </Empty>
    );
  }

  return (
    <div className="overflow-x-auto">
      <table className="w-full border-collapse text-sm">
        <thead>
          <tr className="border-b text-left text-xs text-muted-foreground">
            <th className="px-3 py-2 font-medium">Run ID</th>
            <th className="px-3 py-2 font-medium">Client</th>
            <th className="px-3 py-2 font-medium">{METRIC_LABEL[metric]}</th>
          </tr>
        </thead>
        <tbody>
          {data.map((row, index) => (
            <tr
              key={`${row.runId}-${index}`}
              className="border-b last:border-b-0 hover:bg-muted/50"
            >
              <td className="px-3 py-2">
                <span
                  title={row.runId}
                  className="font-mono text-xs text-primary"
                >
                  {truncateId(row.runId, 12)}
                </span>
              </td>
              <td className="px-3 py-2 text-muted-foreground">
                {row.externalId ?? "—"}
              </td>
              <td className="px-3 py-2 tabular-nums">
                <Badge variant="danger">{formatValue(metric, row.value)}</Badge>
              </td>
            </tr>
          ))}
        </tbody>
      </table>
    </div>
  );
}
