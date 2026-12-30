"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { ArrowUpRight, Plus } from "lucide-react";
import { StatusBadge } from "@/components/status-badge";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { formatDuration } from "@/lib/analytics";
import { getRuns } from "@/lib/client/api";
import type { RunDto } from "@/lib/client/types";
import { isTerminal, MODE_LABELS } from "@/lib/domain";
import { cn } from "@/lib/utils";

type Filter = "active" | "all" | "complete";

function configSummary(run: RunDto): string {
  const parts: string[] = [];
  if (run.config.draftSource !== "none")
    parts.push(`${run.config.draftSource} drafts`);
  if (run.config.language) parts.push(run.config.language);
  if (run.config.speakerIds.length > 0)
    parts.push(`${run.config.speakerIds.length} known speaker(s)`);
  if (
    run.config.minSpeakers !== undefined ||
    run.config.maxSpeakers !== undefined
  ) {
    parts.push(
      `${run.config.minSpeakers ?? "?"}–${run.config.maxSpeakers ?? "?"} speakers`,
    );
  }
  return parts.join(" · ") || "deployment defaults";
}

export default function RunsPage() {
  const [runs, setRuns] = useState<RunDto[]>([]);
  const [filter, setFilter] = useState<Filter>("all");
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      setRuns((await getRuns()).runs);
      setError(null);
    } catch (caught) {
      setError(caught instanceof Error ? caught.message : String(caught));
    } finally {
      setLoaded(true);
    }
  }, []);

  useEffect(() => {
    void refresh();
    const timer = window.setInterval(() => void refresh(), 1500);
    return () => window.clearInterval(timer);
  }, [refresh]);

  const visible = useMemo(
    () =>
      runs.filter((run) =>
        filter === "all"
          ? true
          : filter === "active"
            ? !isTerminal(run.status)
            : isTerminal(run.status),
      ),
    [runs, filter],
  );

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-end justify-between gap-3">
        <div>
          <p className="text-xs font-medium uppercase tracking-[0.18em] text-muted-foreground">
            Run history
          </p>
          <h1 className="mt-1 text-2xl font-semibold tracking-tight">Runs</h1>
          <p className="mt-1 text-sm text-muted-foreground">
            Every submission is independent. This page re-polls active runs from
            SAP.
          </p>
        </div>
        <Button nativeButton={false} render={<Link href="/" />}>
          <Plus /> New run
        </Button>
      </div>

      {error ? (
        <Alert variant="destructive">
          <AlertTitle>Could not refresh runs</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}

      <Card>
        <CardHeader className="border-b bg-muted/30">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div>
              <CardTitle className="text-base">
                {visible.length} run{visible.length === 1 ? "" : "s"}
              </CardTitle>
              <CardDescription>
                Select a run to inspect its transcript, timeline and cost.
              </CardDescription>
            </div>
            <div className="flex rounded-lg border bg-background p-0.5">
              {(["all", "active", "complete"] as const).map((value) => (
                <button
                  key={value}
                  type="button"
                  onClick={() => setFilter(value)}
                  className={cn(
                    "rounded-md px-3 py-1.5 text-xs font-medium capitalize transition-colors",
                    filter === value
                      ? "bg-muted text-foreground"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  {value}
                </button>
              ))}
            </div>
          </div>
        </CardHeader>
        <CardContent className="px-0">
          {!loaded ? (
            <p className="px-6 py-10 text-sm text-muted-foreground">
              Loading runs…
            </p>
          ) : visible.length === 0 ? (
            <div className="flex flex-col items-center gap-2 px-6 py-14 text-center">
              <p className="text-sm font-medium">No runs here yet</p>
              <p className="text-xs text-muted-foreground">
                Configure a run on the Workbench and start it.
              </p>
              <Button
                variant="outline"
                size="sm"
                className="mt-2"
                nativeButton={false}
                render={<Link href="/" />}
              >
                Open Workbench
              </Button>
            </div>
          ) : (
            <div className="overflow-x-auto">
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead className="pl-6">Run</TableHead>
                    <TableHead>Input</TableHead>
                    <TableHead>Configuration</TableHead>
                    <TableHead>Status</TableHead>
                    <TableHead className="text-right">Recorded audio</TableHead>
                    <TableHead className="pr-6" />
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {visible.map((run) => (
                    <TableRow key={run.id}>
                      <TableCell className="max-w-[240px] pl-6">
                        <Link
                          href={`/runs/${run.id}`}
                          className="font-medium hover:underline"
                        >
                          {run.title || "Untitled run"}
                        </Link>
                        <p className="mt-0.5 font-mono text-[11px] text-muted-foreground">
                          {new Date(run.createdAt).toLocaleString()}
                        </p>
                      </TableCell>
                      <TableCell className="whitespace-nowrap text-sm">
                        {MODE_LABELS[run.mode]}
                      </TableCell>
                      <TableCell className="max-w-[280px] truncate text-xs text-muted-foreground">
                        {configSummary(run)}
                      </TableCell>
                      <TableCell>
                        <StatusBadge status={run.status} />
                      </TableCell>
                      <TableCell className="text-right font-mono text-xs tabular-nums">
                        {formatDuration(run.metrics.audio?.durationMs)}
                      </TableCell>
                      <TableCell className="pr-6 text-right">
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          nativeButton={false}
                          render={<Link href={`/runs/${run.id}`} />}
                          aria-label="Open run"
                        >
                          <ArrowUpRight />
                        </Button>
                      </TableCell>
                    </TableRow>
                  ))}
                </TableBody>
              </Table>
            </div>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
