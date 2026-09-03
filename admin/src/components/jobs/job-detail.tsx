"use client";

import Link from "next/link";

import type { AppRouter } from "@sap-admin/api/routers/index";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@sap-admin/ui/components/card";
import { Skeleton } from "@sap-admin/ui/components/skeleton";
import { useQuery } from "@tanstack/react-query";
import type { inferRouterOutputs } from "@trpc/server";

import { Badge } from "@/components/ui/badge";
import type { BadgeVariant } from "@/components/ui/badge";
import { formatDateTime, formatDuration } from "@/lib/format";
import { trpc } from "@/utils/trpc";

import { PipelineProgress } from "./pipeline-progress";
import { SegmentsTable } from "./segments-table";

type RouterOutputs = inferRouterOutputs<AppRouter>;
type JobDetailData = RouterOutputs["jobs"]["get"];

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

function stageBadge(status: string): BadgeVariant {
  switch (status) {
    case "completed":
      return "success";
    case "failed":
      return "danger";
    case "processing":
      return "info";
    default:
      return "neutral";
  }
}

function stageDuration(startedAt: Date | null, completedAt: Date | null) {
  if (!startedAt || !completedAt) return "—";
  return formatDuration((completedAt.getTime() - startedAt.getTime()) / 1000);
}

function JobDetailInner({ data }: { data: JobDetailData }) {
  const { job, stages, result } = data;
  const badge = statusBadge(job.status);

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h1 className="flex items-center gap-3 text-2xl font-semibold tracking-tight">
            <span className="font-mono text-lg text-muted-foreground">
              {job.jobId}
            </span>
            <Badge variant={badge.variant}>{badge.label}</Badge>
          </h1>
          <div className="mt-1 text-sm text-muted-foreground">
            Created {formatDateTime(job.createdAt)}
            {job.completedAt ? ` · Completed ${formatDateTime(job.completedAt)}` : ""}
          </div>
          {job.webhookUrl && (
            <div className="mt-1 text-sm text-muted-foreground">
              Webhook:{" "}
              <span className="font-mono text-xs">{job.webhookUrl}</span>
            </div>
          )}
        </div>
        <Link
          href="/jobs"
          className="text-sm text-muted-foreground hover:text-foreground"
        >
          ← Back to jobs
        </Link>
      </div>

      <Card>
        <CardHeader>
          <CardTitle>Pipeline</CardTitle>
          <CardDescription>7-stage processing progress</CardDescription>
        </CardHeader>
        <CardContent>
          <PipelineProgress stages={stages} />
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Stages</CardTitle>
          <CardDescription>Per-stage status, timing, and errors</CardDescription>
        </CardHeader>
        <CardContent>
          {stages.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              No stage records yet.
            </p>
          ) : (
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-3">
              {stages.map((stage) => (
                <div
                  key={stage.stageName}
                  className="rounded-lg ring-1 ring-foreground/10 p-3"
                >
                  <div className="flex items-center justify-between">
                    <span className="font-mono text-sm">{stage.stageName}</span>
                    <Badge variant={stageBadge(stage.status)}>
                      {stage.status}
                    </Badge>
                  </div>
                  <dl className="mt-2 space-y-1 text-xs text-muted-foreground">
                    <div className="flex justify-between">
                      <dt>Duration</dt>
                      <dd className="tabular-nums">
                        {stageDuration(stage.startedAt, stage.completedAt)}
                      </dd>
                    </div>
                    <div className="flex justify-between">
                      <dt>Attempts</dt>
                      <dd className="tabular-nums">{stage.attemptCount}</dd>
                    </div>
                  </dl>
                  {stage.errorMessage && (
                    <p className="mt-2 break-words text-xs text-red-500">
                      {stage.errorMessage}
                    </p>
                  )}
                </div>
              ))}
            </div>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Result</CardTitle>
          <CardDescription>
            {result
              ? `${result.segments.length} segments · ${formatDuration(result.duration_seconds)} · language ${result.dominant_language ?? "—"}`
              : "No result yet"}
          </CardDescription>
        </CardHeader>
        <CardContent>
          {result ? (
            <SegmentsTable segments={result.segments} />
          ) : (
            <p className="text-sm text-muted-foreground">
              {job.status === "failed"
                ? `Job failed: ${job.errorMessage ?? "unknown error"}`
                : "Job is still processing — result will appear when complete."}
            </p>
          )}
        </CardContent>
      </Card>
    </div>
  );
}

export default function JobDetail({ jobId }: { jobId: string }) {
  const query = useQuery(trpc.jobs.get.queryOptions({ jobId }));

  if (query.isLoading) {
    return (
      <div className="space-y-4">
        <Skeleton className="h-16 w-full" />
        <Skeleton className="h-40 w-full" />
        <Skeleton className="h-64 w-full" />
      </div>
    );
  }

  if (!query.data) {
    return (
      <div className="py-12 text-center text-sm text-muted-foreground">
        Job not found.
      </div>
    );
  }

  return <JobDetailInner data={query.data} />;
}
