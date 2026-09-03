"use client";

import Link from "next/link";
import { Fragment, useState } from "react";
import type { ReactNode } from "react";

import type { AppRouter } from "@sap-admin/api/routers/index";
import { Empty, EmptyDescription, EmptyHeader, EmptyTitle } from "@sap-admin/ui/components/empty";
import { Skeleton } from "@sap-admin/ui/components/skeleton";
import { cn } from "@sap-admin/ui/lib/utils";
import { useQuery } from "@tanstack/react-query";
import type { inferRouterOutputs } from "@trpc/server";

import { Badge } from "@/components/ui/badge";
import type { BadgeVariant } from "@/components/ui/badge";
import {
  formatBytes,
  formatDateTime,
  formatDuration,
  formatRelativeTime,
  truncateId,
} from "@/lib/format";
import { trpc } from "@/utils/trpc";

type RouterOutputs = inferRouterOutputs<AppRouter>;

export type LiveSession = RouterOutputs["live"]["get"];
export type LiveState = "open" | "closed" | "expired";

function toDate(value: Date): Date {
  return new Date(value);
}

function stateBadge(state: string): { label: string; variant: BadgeVariant } {
  switch (state) {
    case "open":
      return { label: "Open", variant: "success" };
    case "closed":
      return { label: "Closed", variant: "neutral" };
    case "expired":
      return { label: "Expired", variant: "warning" };
    default:
      return { label: state, variant: "neutral" };
  }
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

function DetailItem({
  label,
  value,
  mono = false,
}: {
  label: string;
  value: ReactNode;
  mono?: boolean;
}) {
  return (
    <div className="min-w-0">
      <div className="text-xs text-muted-foreground">{label}</div>
      <div className={cn("truncate text-sm", mono && "font-mono text-xs")}>{value}</div>
    </div>
  );
}

function SessionDetail({ sessionId }: { sessionId: string }) {
  const detailQuery = useQuery(trpc.live.get.queryOptions({ sessionId }));

  if (detailQuery.isLoading) {
    return (
      <div className="space-y-2 p-4">
        <Skeleton className="h-4 w-1/3" />
        <Skeleton className="h-4 w-2/3" />
        <Skeleton className="h-4 w-1/2" />
      </div>
    );
  }

  const session = detailQuery.data;
  if (!session) {
    return <div className="p-4 text-sm text-muted-foreground">Session not found.</div>;
  }

  return (
    <div className="grid grid-cols-1 gap-x-6 gap-y-3 p-4 sm:grid-cols-2 lg:grid-cols-3">
      <DetailItem
        label="Recording path"
        mono
        value={session.recordingPath ?? "—"}
      />
      <DetailItem label="Recording size" value={formatBytes(session.recordingSizeBytes)} />
      <DetailItem
        label="Job"
        value={
          session.jobId ? (
            <Link
              href={`/jobs/${session.jobId}`}
              className="font-mono text-primary hover:underline"
            >
              {truncateId(session.jobId, 12)}
            </Link>
          ) : (
            "—"
          )
        }
      />
      <DetailItem label="Language" value={session.language ?? "—"} />
      <DetailItem label="Routing" value={session.routing ?? "—"} />
      <DetailItem
        label="Closed"
        value={session.closedAt ? formatDateTime(toDate(session.closedAt)) : "—"}
      />
    </div>
  );
}

export function SessionsTable({
  items,
  isLoading,
}: {
  items: LiveSession[];
  isLoading: boolean;
}) {
  const [expandedId, setExpandedId] = useState<string | null>(null);

  if (isLoading && items.length === 0) {
    return <TableSkeleton />;
  }

  if (items.length === 0) {
    return (
      <Empty>
        <EmptyHeader>
          <EmptyTitle>No sessions yet</EmptyTitle>
          <EmptyDescription>
            Live transcription sessions will appear here once the pipeline starts recording.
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
            <th className="py-2 pr-4 font-medium">Session</th>
            <th className="py-2 pr-4 font-medium">State</th>
            <th className="py-2 pr-4 font-medium">Started</th>
            <th className="py-2 pr-4 font-medium">Duration</th>
            <th className="py-2 pr-4 font-medium">Routing</th>
            <th className="py-2 pr-4 font-medium">Chunks</th>
            <th className="py-2 pr-4 font-medium">Recording</th>
          </tr>
        </thead>
        <tbody>
          {items.map((session) => {
            const expanded = expandedId === session.sessionId;
            const state = stateBadge(session.state);
            return (
              <Fragment key={session.sessionId}>
                <tr
                  onClick={() => setExpandedId(expanded ? null : session.sessionId)}
                  aria-expanded={expanded}
                  className="cursor-pointer border-b transition-colors hover:bg-muted/50"
                >
                  <td className="py-2 pr-4">
                    <span
                      title={session.sessionId}
                      className="font-mono text-xs text-primary underline-offset-4 hover:underline"
                    >
                      {truncateId(session.sessionId)}
                    </span>
                  </td>
                  <td className="py-2 pr-4">
                    <Badge variant={state.variant}>{state.label}</Badge>
                  </td>
                  <td className="py-2 pr-4 text-muted-foreground">
                    {formatRelativeTime(toDate(session.startedAt))}
                  </td>
                  <td className="py-2 pr-4 tabular-nums">
                    {formatDuration(session.durationSeconds)}
                  </td>
                  <td className="py-2 pr-4">
                    {session.routing === "fast" ? (
                      <Badge variant="info">fast</Badge>
                    ) : (
                      <Badge variant="neutral">{session.routing ?? "—"}</Badge>
                    )}
                  </td>
                  <td className="py-2 pr-4 tabular-nums">{session.chunksReceived}</td>
                  <td className="py-2 pr-4 tabular-nums">
                    {formatBytes(session.recordingSizeBytes)}
                  </td>
                </tr>
                {expanded && (
                  <tr className="border-b">
                    <td colSpan={7} className="bg-muted/30 p-0">
                      <SessionDetail sessionId={session.sessionId} />
                    </td>
                  </tr>
                )}
              </Fragment>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}
