"use client";

import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import { useParams } from "next/navigation";
import { AlertTriangle, ArrowLeft, RefreshCw } from "lucide-react";
import { AnalyticsPanel } from "@/components/analytics-panel";
import { StatusBadge } from "@/components/status-badge";
import { TranscriptBundle } from "@/components/transcript-view";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Separator } from "@/components/ui/separator";
import { formatDuration } from "@/lib/analytics";
import { ApiError, getRates, getRun, getSpeakers } from "@/lib/client/api";
import type {
  CostRates,
  RunDto,
  RunEventDto,
  SpeakerDto,
} from "@/lib/client/types";
import { isTerminal, MODE_LABELS } from "@/lib/domain";

const EVENT_LABELS: Record<string, string> = {
  created: "Run created",
  model_ready: "On-device model ready",
  model_failed: "On-device model failed",
  capture_started: "Capture started",
  capture_stopped: "Capture stopped; final processing starts",
  upload_started: "Upload started",
  uploaded: "Audio uploaded",
  upload_finalized: "Upload finalized",
  submitted: "SAP job submitted",
  first_local_draft: "First on-device draft",
  first_server_draft: "First server live draft",
  fallback: "Fallback to server live drafts",
  final_ready: "Final transcript observed",
  failed: "Failed",
  cancelled: "Cancelled",
  sync_error: "SAP sync error",
  processing_observed: "SAP processing observed",
};

function eventLabel(type: string): string {
  return (
    EVENT_LABELS[type] ??
    (type.startsWith("client_")
      ? `Client marked ${type.slice(7)}`
      : type.replaceAll("_", " "))
  );
}

function formatTime(iso: string): string {
  return new Date(iso).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export default function RunDetailPage() {
  const params = useParams<{ id: string }>();
  const id = params.id;
  const [run, setRun] = useState<RunDto | null>(null);
  const [events, setEvents] = useState<RunEventDto[]>([]);
  const [speakers, setSpeakers] = useState<SpeakerDto[]>([]);
  const [rates, setRates] = useState<CostRates | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  const refresh = useCallback(async () => {
    try {
      const result = await getRun(id);
      setRun(result.run);
      setEvents(result.events);
      setError(null);
    } catch (caught) {
      if (caught instanceof ApiError && caught.status === 404)
        setError("Run not found.");
      else setError(caught instanceof Error ? caught.message : String(caught));
    }
  }, [id]);

  useEffect(() => {
    void refresh();
    void getRates()
      .then((result) => setRates(result.rates))
      .catch(() => undefined);
    void getSpeakers()
      .then((result) => setSpeakers(result.speakers))
      .catch(() => undefined);
  }, [refresh]);

  useEffect(() => {
    if (!run || isTerminal(run.status)) return;
    const timer = window.setInterval(() => void refresh(), 1500);
    return () => window.clearInterval(timer);
  }, [run, refresh]);

  async function manualRefresh() {
    setRefreshing(true);
    await refresh();
    setRefreshing(false);
  }

  if (error && !run) {
    return (
      <div className="space-y-4">
        <Button
          variant="link"
          className="px-0"
          nativeButton={false}
          render={<Link href="/runs" />}
        >
          <ArrowLeft /> Back to runs
        </Button>
        <Alert variant="destructive">
          <AlertTriangle />
          <AlertTitle>Could not load this run</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      </div>
    );
  }

  if (!run) {
    return <p className="text-sm text-muted-foreground">Loading run…</p>;
  }

  const speakerName = (speakerId: string) => {
    const speaker = speakers.find((item) => item.id === speakerId);
    return speaker?.displayName ?? speaker?.externalId ?? speakerId;
  };
  const active = !isTerminal(run.status);

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div className="space-y-2">
          <Button
            variant="link"
            className="h-auto px-0"
            nativeButton={false}
            render={<Link href="/runs" />}
          >
            <ArrowLeft /> Runs
          </Button>
          <div className="flex flex-wrap items-center gap-3">
            <h1 className="text-2xl font-semibold tracking-tight">
              {run.title || "Untitled run"}
            </h1>
            <StatusBadge status={run.status} />
          </div>
          <p className="font-mono text-xs text-muted-foreground">
            {run.id} · created {formatTime(run.createdAt)}
          </p>
        </div>
        <Button
          variant="outline"
          size="sm"
          onClick={() => void manualRefresh()}
          disabled={refreshing}
        >
          <RefreshCw className={refreshing ? "animate-spin" : undefined} />{" "}
          Refresh
        </Button>
      </div>

      {error ? (
        <Alert variant="destructive">
          <AlertTriangle />
          <AlertTitle>Could not refresh this run</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}

      {run.error ? (
        <Alert variant="destructive">
          <AlertTriangle />
          <AlertTitle>
            {active
              ? "Latest SAP sync problem"
              : "Run did not complete cleanly"}
          </AlertTitle>
          <AlertDescription>{run.error}</AlertDescription>
        </Alert>
      ) : null}

      {active ? (
        <Alert>
          <AlertTitle>This run is still being processed</AlertTitle>
          <AlertDescription>
            {run.status === "recording"
              ? "Capture is active in the Workbench tab. Final transcript appears after you stop and SAP finishes."
              : "The page polls the server, which reconciles with SAP when it is reachable. Final completion time is therefore approximate."}
          </AlertDescription>
        </Alert>
      ) : null}

      <div className="grid gap-4 lg:grid-cols-[minmax(0,1fr)_340px]">
        <Card>
          <CardHeader>
            <CardTitle className="text-base">Transcript</CardTitle>
            <CardDescription>
              Final text with speaker clusters, known-speaker labels, utterance
              and word timings.
            </CardDescription>
          </CardHeader>
          <CardContent>
            {run.transcript ? (
              <TranscriptBundle bundle={run.transcript} />
            ) : (
              <p className="text-sm text-muted-foreground">
                {active
                  ? "No final transcript yet. Provisional drafts are shown only while live capture is on the Workbench."
                  : "SAP has not returned a final transcript for this run."}
              </p>
            )}
          </CardContent>
        </Card>

        <div className="space-y-4">
          <Card>
            <CardHeader>
              <CardTitle className="text-base">
                Requested configuration
              </CardTitle>
              <CardDescription>What this run asked SAP to do.</CardDescription>
            </CardHeader>
            <CardContent className="space-y-3 text-sm">
              <div className="flex flex-wrap gap-1.5">
                <Badge variant="secondary">{MODE_LABELS[run.mode]}</Badge>
                {run.config.draftSource !== "none" ? (
                  <Badge variant="outline">
                    {run.config.draftSource === "local"
                      ? `On-device · ${run.config.localModelId}`
                      : "Server live drafts"}
                  </Badge>
                ) : (
                  <Badge variant="outline">Final transcript only</Badge>
                )}
              </div>
              <Separator />
              <dl className="space-y-2">
                <div className="flex justify-between gap-3">
                  <dt className="text-muted-foreground">Language</dt>
                  <dd>{run.config.language ?? "server default"}</dd>
                </div>
                <div className="flex justify-between gap-3">
                  <dt className="text-muted-foreground">Speaker bounds</dt>
                  <dd>
                    {run.config.minSpeakers === undefined &&
                    run.config.maxSpeakers === undefined
                      ? "server default"
                      : `${run.config.minSpeakers ?? "?"}–${run.config.maxSpeakers ?? "?"}`}
                  </dd>
                </div>
                <div className="flex justify-between gap-3">
                  <dt className="text-muted-foreground">Known speakers</dt>
                  <dd className="text-right">
                    {run.config.speakerIds.length === 0
                      ? "none"
                      : run.config.speakerIds.map(speakerName).join(", ")}
                  </dd>
                </div>
                {run.config.speakerMatchThreshold !== undefined ? (
                  <div className="flex justify-between gap-3">
                    <dt className="text-muted-foreground">Match threshold</dt>
                    <dd>{run.config.speakerMatchThreshold}</dd>
                  </div>
                ) : null}
              </dl>
              <Separator />
              <dl className="space-y-2 text-xs">
                <div className="flex justify-between gap-3">
                  <dt className="text-muted-foreground">SAP recording</dt>
                  <dd
                    className="truncate font-mono"
                    title={run.sapRecordingId ?? undefined}
                  >
                    {run.sapRecordingId ?? "—"}
                  </dd>
                </div>
                <div className="flex justify-between gap-3">
                  <dt className="text-muted-foreground">SAP job</dt>
                  <dd
                    className="truncate font-mono"
                    title={run.sapJobId ?? undefined}
                  >
                    {run.sapJobId ?? "—"}
                  </dd>
                </div>
                <div className="flex justify-between gap-3">
                  <dt className="text-muted-foreground">Recorded audio</dt>
                  <dd className="font-mono">
                    {formatDuration(run.metrics.audio?.durationMs)}
                  </dd>
                </div>
              </dl>
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle className="text-base">Timeline</CardTitle>
              <CardDescription>
                Browser and server observations, oldest first.
              </CardDescription>
            </CardHeader>
            <CardContent>
              <ol className="relative space-y-3 border-l pl-4">
                {events.map((event) => (
                  <li key={event.id} className="relative">
                    <span className="absolute -left-[21px] top-1.5 size-2 rounded-full border-2 border-background bg-primary" />
                    <p className="text-xs font-medium">
                      {eventLabel(event.type)}
                    </p>
                    <p className="font-mono text-[11px] text-muted-foreground">
                      {formatTime(event.at)}
                    </p>
                    {event.type === "sync_error" &&
                    typeof event.data.message === "string" ? (
                      <p className="mt-0.5 text-[11px] text-destructive">
                        {event.data.message}
                      </p>
                    ) : null}
                  </li>
                ))}
              </ol>
              {events.length === 0 ? (
                <p className="text-xs text-muted-foreground">
                  No events recorded.
                </p>
              ) : null}
            </CardContent>
          </Card>
        </div>
      </div>

      {rates ? (
        <AnalyticsPanel run={run} events={events} rates={rates} />
      ) : null}
    </div>
  );
}
