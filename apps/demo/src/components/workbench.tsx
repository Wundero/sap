"use client";

import { useCallback, useEffect, useState } from "react";
import Link from "next/link";
import {
  ArrowRight,
  CircleAlert,
  LoaderCircle,
  Play,
  Radio,
} from "lucide-react";
import { toast } from "sonner";
import { ClipCapture } from "@/components/clip-capture";
import { LiveSession } from "@/components/live-session";
import { RunForm } from "@/components/run-form";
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
import { createRun, getConfig, getRuns, getSpeakers } from "@/lib/client/api";
import { errorText, uploadFileRun } from "@/lib/client/run-flows";
import { browserSap } from "@/lib/client/sap";
import type { PublicConfig, RunDto, SpeakerDto } from "@/lib/client/types";
import { validateRunConfig, type RunConfig } from "@/lib/domain";

type ActiveCapture =
  | { kind: "live"; run: RunDto; config: RunConfig }
  | { kind: "clip"; run: RunDto; config: RunConfig };

function timeAgo(iso: string): string {
  const seconds = Math.max(
    0,
    Math.round((Date.now() - new Date(iso).getTime()) / 1000),
  );
  if (seconds < 60) return `${seconds}s ago`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m ago`;
  return `${Math.floor(seconds / 3600)}h ago`;
}

export function Workbench() {
  const [publicConfig, setPublicConfig] = useState<PublicConfig | null>(null);
  const [configError, setConfigError] = useState<string | null>(null);
  const [speakers, setSpeakers] = useState<SpeakerDto[]>([]);
  const [runs, setRuns] = useState<RunDto[]>([]);
  const [config, setConfig] = useState<RunConfig>({
    mode: "live",
    draftSource: "server",
    speakerIds: [],
  });
  const [title, setTitle] = useState("");
  const [file, setFile] = useState<File | null>(null);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [active, setActive] = useState<ActiveCapture | null>(null);
  const [starting, setStarting] = useState(false);

  const refreshRuns = useCallback(async () => {
    try {
      const result = await getRuns();
      setRuns(result.runs);
    } catch {
      // Keep the last list visible if the app database is briefly unavailable.
    }
  }, []);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      const [configResult, speakerResult] = await Promise.allSettled([
        getConfig(),
        getSpeakers(),
      ]);
      if (cancelled) return;
      if (configResult.status === "fulfilled")
        setPublicConfig(configResult.value);
      else setConfigError(errorText(configResult.reason));
      if (speakerResult.status === "fulfilled")
        setSpeakers(speakerResult.value.speakers);
    })();
    void refreshRuns();
    const timer = window.setInterval(() => void refreshRuns(), 2000);
    return () => {
      cancelled = true;
      window.clearInterval(timer);
    };
  }, [refreshRuns]);

  function handleConfigChange(next: RunConfig) {
    setConfig(next);
    setErrors({});
  }

  async function start() {
    setErrors({});
    if (!publicConfig) {
      setErrors({ config: "SAP configuration is not available yet." });
      return;
    }
    if (config.mode === "file-upload" && !file) {
      setErrors({ file: "Choose an audio file first." });
      return;
    }
    if ((config.mode === "live" || config.mode === "record-upload") && active) {
      setErrors({
        config: "Stop the current microphone capture before starting another.",
      });
      return;
    }
    const validated = validateRunConfig(
      config,
      speakers.map((speaker) => speaker.id),
    );
    if (!validated.ok) {
      setErrors(validated.errors);
      return;
    }

    setStarting(true);
    try {
      const { run } = await createRun({
        title: title.trim() || undefined,
        config: validated.value,
      });
      setRuns((previous) => [run, ...previous]);
      if (run.mode === "live") {
        setActive({ kind: "live", run, config: validated.value });
      } else if (run.mode === "record-upload") {
        setActive({ kind: "clip", run, config: validated.value });
      } else if (file) {
        // Keep the chosen file so Start can immediately submit the same file again.
        void uploadFileRun({ run, sap: browserSap(publicConfig), file });
        toast.info("Upload started", {
          description:
            "It runs independently. You can configure and start another run now.",
        });
        void refreshRuns();
      }
      setTitle("");
    } catch (error) {
      const details =
        error && typeof error === "object" && "details" in error
          ? ((error as { details?: { errors?: Record<string, string> } })
              .details?.errors ?? {})
          : {};
      if (Object.keys(details).length > 0) setErrors(details);
      else
        toast.error("Could not create run", { description: errorText(error) });
    } finally {
      setStarting(false);
    }
  }

  function captureEnded() {
    setActive(null);
    window.setTimeout(() => void refreshRuns(), 350);
  }

  const captureBlocked =
    active !== null &&
    (config.mode === "live" || config.mode === "record-upload");
  const errorMessages = [...new Set(Object.values(errors).filter(Boolean))];
  const activeRuns = runs.filter(
    (run) => !["ready", "partial", "failed", "cancelled"].includes(run.status),
  );

  return (
    <div className="grid gap-6 lg:grid-cols-[minmax(0,460px)_minmax(0,1fr)]">
      <div className="space-y-4">
        <RunForm
          config={config}
          onChange={handleConfigChange}
          title={title}
          onTitleChange={setTitle}
          models={publicConfig?.models ?? []}
          speakers={speakers}
          file={file}
          onFileChange={(next) => {
            setFile(next);
            setErrors((previous) => ({ ...previous, file: "" }));
          }}
          errors={errors}
        />
        {configError ? (
          <Alert variant="destructive">
            <CircleAlert />
            <AlertTitle>App server problem</AlertTitle>
            <AlertDescription>{configError}</AlertDescription>
          </Alert>
        ) : null}
        {errorMessages.length > 0 ? (
          <Alert variant="destructive">
            <CircleAlert />
            <AlertTitle>Check the configuration</AlertTitle>
            <AlertDescription>
              <ul className="list-disc space-y-0.5 pl-4">
                {errorMessages.map((message) => (
                  <li key={message}>{message}</li>
                ))}
              </ul>
            </AlertDescription>
          </Alert>
        ) : null}
        <Button
          size="lg"
          className="w-full"
          disabled={starting || !publicConfig || captureBlocked}
          onClick={() => void start()}
        >
          {starting ? (
            <LoaderCircle className="animate-spin" />
          ) : (
            <Play className="fill-current" />
          )}
          {captureBlocked
            ? "Capture in progress"
            : starting
              ? "Creating run"
              : config.mode === "file-upload"
                ? "Upload and start job"
                : config.mode === "live"
                  ? "Prepare and start live run"
                  : "Start recording a clip"}
        </Button>
        <p className="text-center text-xs text-muted-foreground">
          Starts return immediately. Submitted runs keep processing while you
          start the next one.
        </p>
      </div>

      <div className="space-y-6">
        <Card>
          <CardHeader className="border-b bg-muted/30">
            <div className="flex items-center justify-between gap-3">
              <div>
                <CardTitle>Capture</CardTitle>
                <CardDescription>
                  The active microphone session appears here.
                </CardDescription>
              </div>
              <Radio className="size-4 text-muted-foreground" />
            </div>
          </CardHeader>
          <CardContent className="pt-6">
            {active ? (
              active.kind === "live" ? (
                <LiveSession
                  key={active.run.id}
                  run={active.run}
                  config={active.config}
                  publicConfig={publicConfig as PublicConfig}
                  onCaptureEnd={captureEnded}
                />
              ) : (
                <ClipCapture
                  key={active.run.id}
                  run={active.run}
                  config={active.config}
                  publicConfig={publicConfig as PublicConfig}
                  onCaptureEnd={captureEnded}
                />
              )
            ) : (
              <div className="flex flex-col items-center gap-2 rounded-2xl border border-dashed px-4 py-10 text-center">
                <div className="flex size-10 items-center justify-center rounded-full bg-muted">
                  <Radio className="size-4 text-muted-foreground" />
                </div>
                <p className="text-sm font-medium">
                  No microphone capture running
                </p>
                <p className="max-w-sm text-xs text-muted-foreground">
                  Pick an input path and start. Uploads and final processing do
                  not occupy this space.
                </p>
              </div>
            )}
          </CardContent>
        </Card>

        <Card>
          <CardHeader className="border-b bg-muted/30">
            <div className="flex items-center justify-between">
              <div>
                <CardTitle>Queue</CardTitle>
                <CardDescription>
                  {activeRuns.length > 0
                    ? `${activeRuns.length} run${activeRuns.length === 1 ? "" : "s"} in flight`
                    : "Runs submitted to SAP appear here. Concurrency is controlled by SAP."}
                </CardDescription>
              </div>
              <Button
                variant="ghost"
                size="sm"
                nativeButton={false}
                render={<Link href="/runs" />}
              >
                All runs <ArrowRight />
              </Button>
            </div>
          </CardHeader>
          <CardContent className="pt-2">
            {runs.length === 0 ? (
              <p className="px-1 py-6 text-sm text-muted-foreground">
                Nothing has been started yet.
              </p>
            ) : (
              <ul className="divide-y">
                {runs.slice(0, 6).map((run) => (
                  <li key={run.id}>
                    <Link
                      href={`/runs/${run.id}`}
                      className="flex items-center gap-3 rounded-lg px-1 py-3 transition-colors hover:bg-muted/40"
                    >
                      <div className="min-w-0 flex-1">
                        <p className="truncate text-sm font-medium">
                          {run.title || "Untitled run"}
                        </p>
                        <p className="text-xs text-muted-foreground">
                          {run.mode.replace("-", " ")} ·{" "}
                          {timeAgo(run.createdAt)}
                        </p>
                      </div>
                      <StatusBadge status={run.status} />
                    </Link>
                  </li>
                ))}
              </ul>
            )}
          </CardContent>
        </Card>
      </div>
    </div>
  );
}
