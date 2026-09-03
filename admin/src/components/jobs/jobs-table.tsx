"use client";

import Link from "next/link";
import { useState } from "react";

import type { AppRouter } from "@sap-admin/api/routers/index";
import { Button } from "@sap-admin/ui/components/button";
import {
  Empty,
  EmptyDescription,
  EmptyHeader,
  EmptyTitle,
} from "@sap-admin/ui/components/empty";
import { Skeleton } from "@sap-admin/ui/components/skeleton";
import { cn } from "@sap-admin/ui/lib/utils";
import { useQuery } from "@tanstack/react-query";
import type { inferRouterOutputs } from "@trpc/server";

import { Badge } from "@/components/ui/badge";
import type { BadgeVariant } from "@/components/ui/badge";
import { formatDuration, formatRelativeTime, truncateId } from "@/lib/format";
import { trpc } from "@/utils/trpc";

type RouterOutputs = inferRouterOutputs<AppRouter>;
type JobListItem = RouterOutputs["jobs"]["list"]["items"][number];

const PAGE_SIZE = 20;

const STATUS_OPTIONS = [
  { value: "", label: "All" },
  { value: "pending", label: "Pending" },
  { value: "processing", label: "Processing" },
  { value: "completed", label: "Completed" },
  { value: "failed", label: "Failed" },
] as const;

function statusBadge(status: string): { label: string; variant: BadgeVariant } {
  switch (status) {
    case "completed":
      return { label: "Completed", variant: "success" };
    case "processing":
      return { label: "Processing", variant: "warning" };
    case "failed":
      return { label: "Failed", variant: "danger" };
    default:
      return { label: "Pending", variant: "neutral" };
  }
}

function StageCell({ item }: { item: JobListItem }) {
  const { completed, total, currentStageLabel } = item.stageProgress;
  if (item.status === "completed") {
    return (
      <span className="text-muted-foreground">
        {total}/{total}
      </span>
    );
  }
  return (
    <span className="text-muted-foreground">
      {completed}/{total}
      {currentStageLabel ? ` — ${currentStageLabel}` : ""}
    </span>
  );
}

function TableSkeleton() {
  return (
    <div className="space-y-2 py-1">
      {Array.from({ length: 8 }).map((_, i) => (
        <Skeleton key={i} className="h-9 w-full" />
      ))}
    </div>
  );
}

export default function JobsTable() {
  const [status, setStatus] = useState<string>("");
  const [page, setPage] = useState(0);

  const query = useQuery({
    ...trpc.jobs.list.queryOptions({
      limit: PAGE_SIZE,
      offset: page * PAGE_SIZE,
      ...(status ? { status } : {}),
    }),
    placeholderData: (prev) => prev,
    refetchInterval: (q) => {
      const active = (q.state.data?.items ?? []).some(
        (j) => j.status === "processing" || j.status === "pending",
      );
      return active ? 10_000 : false;
    },
  });

  const items = query.data?.items ?? [];
  const total = query.data?.total ?? 0;
  const totalPages = Math.max(1, Math.ceil(total / PAGE_SIZE));
  const hasActive = items.some(
    (j) => j.status === "processing" || j.status === "pending",
  );

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">Jobs</h1>
          <p className="text-sm text-muted-foreground">
            {total} transcription {total === 1 ? "job" : "jobs"}
          </p>
        </div>
        <select
          value={status}
          onChange={(e) => {
            setStatus(e.target.value);
            setPage(0);
          }}
          className="h-8 rounded-none border border-input bg-transparent px-2 text-xs outline-none focus-visible:border-ring"
        >
          {STATUS_OPTIONS.map((opt) => (
            <option key={opt.value} value={opt.value}>
              {opt.label}
            </option>
          ))}
        </select>
      </div>

      {query.isLoading && items.length === 0 ? (
        <TableSkeleton />
      ) : items.length === 0 ? (
        <Empty>
          <EmptyHeader>
            <EmptyTitle>No jobs</EmptyTitle>
            <EmptyDescription>
              Transcription jobs will appear here once the pipeline starts
              processing.
            </EmptyDescription>
          </EmptyHeader>
        </Empty>
      ) : (
        <div className="overflow-x-auto rounded-lg ring-1 ring-foreground/10">
          <table className="w-full border-collapse text-sm">
            <thead>
              <tr className="border-b text-left text-xs text-muted-foreground">
                <th className="px-3 py-2 font-medium">Job ID</th>
                <th className="px-3 py-2 font-medium">Status</th>
                <th className="px-3 py-2 font-medium">Stage</th>
                <th className="px-3 py-2 font-medium">Started</th>
                <th className="px-3 py-2 font-medium">ETA</th>
              </tr>
            </thead>
            <tbody>
              {items.map((item) => {
                const badge = statusBadge(item.status);
                return (
                  <tr key={item.jobId} className="border-b last:border-b-0">
                    <td className="px-3 py-2">
                      <Link
                        href={`/jobs/${item.jobId}`}
                        title={item.jobId}
                        className="font-mono text-xs text-primary hover:underline"
                      >
                        {truncateId(item.jobId, 12)}
                      </Link>
                    </td>
                    <td className="px-3 py-2">
                      <Badge variant={badge.variant}>{badge.label}</Badge>
                    </td>
                    <td className="px-3 py-2">
                      <StageCell item={item} />
                    </td>
                    <td className="px-3 py-2 text-muted-foreground">
                      {formatRelativeTime(item.createdAt)}
                    </td>
                    <td className="px-3 py-2 tabular-nums text-muted-foreground">
                      {item.etaSeconds !== null
                        ? formatDuration(item.etaSeconds)
                        : "—"}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}

      <div className="flex items-center justify-between">
        <span className="text-xs text-muted-foreground">
          Page {page + 1} of {totalPages}
        </span>
        <div className="flex gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={page === 0}
            onClick={() => setPage((p) => Math.max(0, p - 1))}
          >
            Previous
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={page + 1 >= totalPages}
            onClick={() => setPage((p) => p + 1)}
          >
            Next
          </Button>
        </div>
      </div>

      <span
        className={cn(
          "text-xs text-muted-foreground",
          hasActive ? "visible" : "invisible",
        )}
      >
        Auto-refreshing every 10s while jobs are active…
      </span>
    </div>
  );
}
