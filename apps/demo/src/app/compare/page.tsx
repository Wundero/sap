"use client";

import { useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { ArrowUpRight, GitCompareArrows } from "lucide-react";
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
import { Checkbox } from "@/components/ui/checkbox";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import {
  calculateCost,
  formatBytes,
  formatCurrency,
  formatDuration,
  type CostRates,
} from "@/lib/analytics";
import { getRates, getRuns } from "@/lib/client/api";
import type { RichTranscript } from "@/lib/client/transcript";
import type { RunDto } from "@/lib/client/types";
import { isTerminal, MODE_LABELS } from "@/lib/domain";
import { cn } from "@/lib/utils";

function finalTranscripts(run: RunDto): RichTranscript[] {
  const bundle = run.transcript as {
    parts?: { transcript?: RichTranscript | null }[];
  } | null;
  return (bundle?.parts ?? [])
    .map((part) => part.transcript)
    .filter((transcript): transcript is RichTranscript =>
      Boolean(transcript?.utterances?.length),
    );
}

interface Row {
  label: string;
  values: string[];
  group: string;
}

export default function ComparePage() {
  const [runs, setRuns] = useState<RunDto[]>([]);
  const [rates, setRates] = useState<CostRates | null>(null);
  const [selected, setSelected] = useState<string[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    (async () => {
      try {
        const [runResult, rateResult] = await Promise.all([
          getRuns(),
          getRates(),
        ]);
        setRuns(runResult.runs.filter((run) => isTerminal(run.status)));
        setRates(rateResult.rates);
      } catch (caught) {
        setError(caught instanceof Error ? caught.message : String(caught));
      } finally {
        setLoaded(true);
      }
    })();
  }, []);

  function toggle(id: string, checked: boolean) {
    setSelected((previous) =>
      checked ? [...previous, id] : previous.filter((value) => value !== id),
    );
  }

  const chosen = selected
    .map((id) => runs.find((run) => run.id === id))
    .filter((run): run is RunDto => Boolean(run));

  const rows = useMemo<Row[]>(() => {
    if (!rates || chosen.length === 0) return [];
    const build = (
      label: string,
      group: string,
      getter: (run: RunDto) => string,
    ): Row => ({
      label,
      group,
      values: chosen.map(getter),
    });

    const costGetter =
      (key: "final" | "live" | "local" | "total") => (run: RunDto) => {
        const cost = calculateCost(run.metrics, rates);
        if (key === "total") {
          return cost.total === null
            ? "incomplete"
            : formatCurrency(cost.total, rates.currency);
        }
        const item = cost.items.find((candidate) => candidate.key === key);
        return item?.cost === null || item === undefined
          ? "unpriced"
          : formatCurrency(item.cost, rates.currency);
      };

    return [
      build("Mode", "Requested", (run) => MODE_LABELS[run.mode]),
      build("Draft source", "Requested", (run) =>
        run.config.draftSource === "none"
          ? "final only"
          : run.config.draftSource === "local"
            ? `on-device · ${run.config.localModelId ?? "?"}`
            : "server",
      ),
      build(
        "Language",
        "Requested",
        (run) => run.config.language ?? "server default",
      ),
      build("Speaker bounds", "Requested", (run) =>
        run.config.minSpeakers === undefined &&
        run.config.maxSpeakers === undefined
          ? "server default"
          : `${run.config.minSpeakers ?? "?"}–${run.config.maxSpeakers ?? "?"}`,
      ),
      build("Known speakers", "Requested", (run) =>
        run.config.speakerIds.length === 0
          ? "none"
          : `${run.config.speakerIds.length} selected`,
      ),
      build(
        "Match threshold",
        "Requested",
        (run) => run.config.speakerMatchThreshold?.toString() ?? "default",
      ),
      build("Outcome", "Outcome", (run) => run.status),
      build("Error", "Outcome", (run) => run.error ?? "—"),
      build("Final utterances", "Outcome", (run) =>
        String(
          finalTranscripts(run).reduce(
            (sum, transcript) => sum + transcript.utterances.length,
            0,
          ),
        ),
      ),
      build(
        "Returned language",
        "Outcome",
        (run) =>
          finalTranscripts(run)
            .map((transcript) => transcript.language)
            .filter(Boolean)
            .join(", ") || "—",
      ),
      build(
        "Models",
        "Outcome",
        (run) =>
          [
            ...new Set(
              finalTranscripts(run).flatMap((transcript) =>
                (transcript.model_provenance ?? []).map(
                  (model) =>
                    `${model.purpose}:${model.model} (${model.status})`,
                ),
              ),
            ),
          ].join(", ") || "—",
      ),
      build("Recorded audio", "Measured", (run) =>
        formatDuration(run.metrics.audio?.durationMs),
      ),
      build("Bytes", "Measured", (run) =>
        formatBytes(run.metrics.audio?.bytes),
      ),
      build("Final audio", "Measured", (run) =>
        formatDuration(run.metrics.handling?.finalAudioMs),
      ),
      build("Server live audio", "Measured", (run) =>
        formatDuration(run.metrics.handling?.serverLiveAudioMs),
      ),
      build("On-device audio", "Measured", (run) =>
        formatDuration(run.metrics.handling?.localDraftAudioMs),
      ),
      build("Local model load", "Measured", (run) =>
        formatDuration(run.metrics.localDraft?.loadMs),
      ),
      build(
        "Local drafts",
        "Measured",
        (run) => run.metrics.localDraft?.draftCount?.toString() ?? "—",
      ),
      build("Fallback", "Measured", (run) =>
        run.metrics.localDraft?.fallbackAt ||
        run.metrics.localDraft?.fallbackReason
          ? "yes"
          : "no",
      ),
      build("Cost · final", "Estimate", costGetter("final")),
      build("Cost · live", "Estimate", costGetter("live")),
      build("Cost · on-device", "Estimate", costGetter("local")),
      build(`Total (${rates.currency})`, "Estimate", costGetter("total")),
    ];
  }, [chosen, rates]);

  let lastGroup = "";

  return (
    <div className="space-y-6">
      <div>
        <p className="text-xs font-medium uppercase tracking-[0.18em] text-muted-foreground">
          Side by side
        </p>
        <h1 className="mt-1 text-2xl font-semibold tracking-tight">
          Compare runs
        </h1>
        <p className="mt-1 max-w-2xl text-sm text-muted-foreground">
          Differences in requested settings are highlighted. Costs everywhere on
          this page use the same current rates, so rate changes never make
          history incomparable.
        </p>
      </div>

      {error ? (
        <Alert variant="destructive">
          <AlertTitle>Could not load comparison data</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}

      <Card>
        <CardHeader>
          <CardTitle className="flex items-center gap-2 text-base">
            <GitCompareArrows className="size-4" /> Finished runs
          </CardTitle>
          <CardDescription>
            Select two or more completed runs. Failed and partial runs are
            included.
          </CardDescription>
        </CardHeader>
        <CardContent>
          {!loaded ? (
            <p className="text-sm text-muted-foreground">Loading runs…</p>
          ) : runs.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              No completed runs yet.
            </p>
          ) : (
            <div className="grid gap-2 sm:grid-cols-2 xl:grid-cols-3">
              {runs.map((run) => (
                <label
                  key={run.id}
                  className="flex cursor-pointer items-center gap-3 rounded-lg border px-3 py-2 hover:bg-muted/40"
                >
                  <Checkbox
                    checked={selected.includes(run.id)}
                    onCheckedChange={(checked) =>
                      toggle(run.id, checked === true)
                    }
                  />
                  <span className="min-w-0 flex-1">
                    <span className="block truncate text-sm font-medium">
                      {run.title || "Untitled run"}
                    </span>
                    <span className="block text-xs text-muted-foreground">
                      {MODE_LABELS[run.mode]} ·{" "}
                      {new Date(run.createdAt).toLocaleString()}
                    </span>
                  </span>
                  <StatusBadge status={run.status} />
                </label>
              ))}
            </div>
          )}
        </CardContent>
      </Card>

      {chosen.length > 0 && rates ? (
        <Card>
          <CardHeader>
            <CardTitle className="text-base">
              {chosen.length} runs compared
            </CardTitle>
            <CardDescription>
              Amber cells differ from at least one other selected run in the
              same row.
            </CardDescription>
          </CardHeader>
          <CardContent className="px-0">
            <div className="overflow-x-auto">
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead className="sticky left-0 z-10 min-w-44 bg-card pl-6">
                      Attribute
                    </TableHead>
                    {chosen.map((run) => (
                      <TableHead key={run.id} className="min-w-60">
                        <div className="flex items-center gap-2">
                          <span className="truncate font-medium">
                            {run.title || "Untitled"}
                          </span>
                          <StatusBadge status={run.status} />
                          <Button
                            variant="ghost"
                            size="icon-xs"
                            nativeButton={false}
                            render={<Link href={`/runs/${run.id}`} />}
                            aria-label="Open run"
                          >
                            <ArrowUpRight />
                          </Button>
                        </div>
                      </TableHead>
                    ))}
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {rows.map((row) => {
                    const showGroup = row.group !== lastGroup;
                    lastGroup = row.group;
                    const differs = new Set(row.values).size > 1;
                    return (
                      <TableRow
                        key={row.label}
                        className={showGroup ? "border-t-2" : undefined}
                      >
                        <TableCell className="sticky left-0 z-10 bg-card pl-6 text-xs font-medium">
                          {showGroup ? (
                            <span className="block text-muted-foreground">
                              {row.group}
                            </span>
                          ) : null}
                          {row.label}
                        </TableCell>
                        {row.values.map((value, index) => (
                          <TableCell
                            key={index}
                            className={cn(
                              "whitespace-normal break-words text-xs",
                              differs && "bg-amber-50/80 dark:bg-amber-950/20",
                            )}
                          >
                            {value}
                          </TableCell>
                        ))}
                      </TableRow>
                    );
                  })}
                </TableBody>
              </Table>
            </div>
            <p className="px-6 pt-3 text-xs text-muted-foreground">
              Highlighting covers requested values and outcomes in this table.
              Deployments with different server defaults may still produce
              differences that were not requested here.
            </p>
          </CardContent>
        </Card>
      ) : chosen.length === 1 ? (
        <p className="text-sm text-muted-foreground">
          Select one more run to compare.
        </p>
      ) : null}
    </div>
  );
}
