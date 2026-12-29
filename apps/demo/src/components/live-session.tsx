"use client";

import { useEffect, useRef, useState } from "react";
import {
  LiveRecordingController,
  type LocalTranscriberInstance,
  type LocalTranscriptUpdate,
  type ModelDownloadProgress,
} from "@sam-audio/client-sdk";
import type { RichTranscript as Transcript } from "@/lib/client/transcript";
import { LoaderCircle, Mic, Square } from "lucide-react";
import { toast } from "sonner";
import { AudioVisualizer } from "@/components/audio-visualizer";
import { TranscriptView } from "@/components/transcript-view";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Progress } from "@/components/ui/progress";
import { splitLiveAudio, type MetricsPatch } from "@/lib/analytics";
import { patchRun, startRunHeartbeat } from "@/lib/client/api";
import {
  instrumentProvider,
  loadLocalModel,
  type LoadedLocalModel,
} from "@/lib/client/local-model";
import { errorText } from "@/lib/client/run-flows";
import { browserSap, type BrowserSap } from "@/lib/client/sap";
import type { PublicConfig, RunDto } from "@/lib/client/types";
import { buildPolicy, type RunConfig } from "@/lib/domain";

type Phase = "preparing" | "recording" | "stopping";
type Draft = LocalTranscriptUpdate & { key: string };

function formatElapsed(ms: number): string {
  const totalSeconds = Math.floor(ms / 1000);
  return `${String(Math.floor(totalSeconds / 60)).padStart(2, "0")}:${String(totalSeconds % 60).padStart(2, "0")}`;
}

export function LiveSession({
  run,
  config,
  publicConfig,
  onCaptureEnd,
}: {
  run: RunDto;
  config: RunConfig;
  publicConfig: PublicConfig;
  onCaptureEnd: (runId: string) => void;
}) {
  const [phase, setPhase] = useState<Phase>("preparing");
  const [progress, setProgress] = useState<ModelDownloadProgress | null>(null);
  const [localDrafts, setLocalDrafts] = useState<Draft[]>([]);
  const [serverTranscript, setServerTranscript] = useState<Transcript | null>(
    null,
  );
  const [modeLabel, setModeLabel] = useState<"server" | "local" | "fallback">(
    config.draftSource === "local" ? "local" : "server",
  );
  const [fallbackNote, setFallbackNote] = useState<string | null>(null);
  const [elapsedMs, setElapsedMs] = useState(0);

  const startedRef = useRef(false);
  const mountedRef = useRef(true);
  const finalizingRef = useRef(false);
  const controllerRef = useRef<LiveRecordingController | null>(null);
  const startPromiseRef = useRef<Promise<void> | null>(null);
  const sapRef = useRef<BrowserSap | null>(null);
  const abortRef = useRef<AbortController | null>(null);
  const cancelledRef = useRef(false);
  const stopHeartbeatRef = useRef<(() => void) | null>(null);
  const startAtRef = useRef(0);
  const fallbackAtRef = useRef<string | undefined>(undefined);
  const actualDraftSourceRef = useRef<"server" | "local">("server");
  const modelRef = useRef<LoadedLocalModel | null>(null);
  const loadFailureRef = useRef<string | undefined>(undefined);
  const draftCountRef = useRef(0);
  const lastDraftAtRef = useRef<string | undefined>(undefined);
  const firstLocalEventRef = useRef(false);
  const firstServerEventRef = useRef(false);

  function stopHeartbeat() {
    stopHeartbeatRef.current?.();
    stopHeartbeatRef.current = null;
  }

  function report(patch: Parameters<typeof patchRun>[1]) {
    return patchRun(run.id, patch).catch(() => undefined);
  }

  function collectDraft(update: LocalTranscriptUpdate) {
    draftCountRef.current += 1;
    lastDraftAtRef.current = new Date().toISOString();
    const key = update.draftId ?? `${update.startMs}:${update.endMs}`;
    setLocalDrafts((previous) => {
      const next = previous.filter((draft) => draft.key !== key);
      next.push({ ...update, key });
      return next.sort((a, b) => a.startMs - b.startMs);
    });
    if (!firstLocalEventRef.current) {
      firstLocalEventRef.current = true;
      void report({ event: { type: "first_local_draft" } });
    }
  }

  async function closeLoadedModel() {
    const loaded = modelRef.current;
    modelRef.current = null;
    await Promise.resolve(loaded?.instance.close?.()).catch(() => undefined);
  }

  /**
   * Ends this capture attempt exactly once. A recording that reached SAP is
   * finalized even when the page is left; work SAP already accepted is never
   * marked failed by a bookkeeping error.
   */
  async function finalizeLive({ cancelled }: { cancelled: boolean }) {
    if (finalizingRef.current) return;
    finalizingRef.current = true;
    stopHeartbeat();
    abortRef.current?.abort();

    if (startPromiseRef.current) {
      await startPromiseRef.current.catch(() => undefined);
    }
    const controller = controllerRef.current;
    const recordingId = controller?.recordingId ?? null;

    if (!controller || !recordingId) {
      await closeLoadedModel();
      await report({
        status: "cancelled",
        event: {
          type: "cancelled",
          data: { stage: "preparing", ...(cancelled ? {} : { reason: "navigated_away" }) },
        },
      });
      if (mountedRef.current) onCaptureEnd(run.id);
      return;
    }

    const sap = sapRef.current ?? browserSap(publicConfig);
    if (cancelled) {
      try {
        await controller.stop();
      } catch {
        // The SAP recording is deleted below even if finalizing was interrupted.
      }
      await sap.recordings.delete(recordingId).catch(() => undefined);
      await report({
        status: "cancelled",
        sapRecordingId: recordingId,
        event: { type: "cancelled", data: { stage: "startup" } },
      });
      if (mountedRef.current) onCaptureEnd(run.id);
      return;
    }

    const stopAt = Date.now();
    const startAt = startAtRef.current || stopAt;
    const durationMs = Math.max(0, stopAt - startAt);
    try {
      const snapshot = await controller.stop();
      const fallbackAtIso = fallbackAtRef.current;
      const fallbackAtMs = fallbackAtIso
        ? Date.parse(fallbackAtIso)
        : undefined;
      const split =
        actualDraftSourceRef.current === "local"
          ? splitLiveAudio("local", startAt, stopAt, fallbackAtMs)
          : splitLiveAudio("server", startAt, stopAt);
      const metrics: MetricsPatch = {
        audio: { durationMs, channels: 1, mediaType: "audio/webm" },
        handling: { finalAudioMs: durationMs, ...split },
        localDraft: {
          ...(config.localModelId ? { modelId: config.localModelId } : {}),
          ...(modelRef.current ? { loadMs: modelRef.current.loadMs } : {}),
          draftCount: draftCountRef.current,
          ...(lastDraftAtRef.current
            ? { lastDraftAt: lastDraftAtRef.current }
            : {}),
          ...(fallbackAtIso ? { fallbackAt: fallbackAtIso } : {}),
          ...(loadFailureRef.current
            ? { fallbackReason: loadFailureRef.current }
            : {}),
        },
      };
      const jobId =
        snapshot.parts
          ?.map((part) => part.job_id)
          .find((id): id is string => Boolean(id)) ?? undefined;
      try {
        await patchRun(run.id, {
          status: "processing",
          sapRecordingId: recordingId,
          ...(jobId ? { sapJobId: jobId } : {}),
          submittedAt: new Date().toISOString(),
          metrics,
          event: {
            type: "capture_stopped",
            data: {
              durationMs,
              localDraftAudioMs: split.localDraftAudioMs,
              serverLiveAudioMs: split.serverLiveAudioMs,
            },
          },
        });
      } catch (error) {
        // Finalization succeeded in SAP. Leave the run non-terminal so the
        // server can reconcile the recording by its stored id.
        await report({
          error: errorText(error),
          event: {
            type: "bookkeeping_error",
            data: { message: errorText(error) },
          },
        });
      }
    } catch (error) {
      // Do not fail SAP-accepted work. Reconciliation or the stale sweep will
      // decide if SAP never received a finalized recording.
      await report({
        sapRecordingId: recordingId,
        error: errorText(error),
        event: {
          type: "bookkeeping_error",
          data: { message: errorText(error) },
        },
      });
      if (mountedRef.current) {
        toast.error("Could not finalize live recording", {
          description: errorText(error),
        });
      }
    } finally {
      if (mountedRef.current) onCaptureEnd(run.id);
    }
  }

  async function begin() {
    stopHeartbeatRef.current = startRunHeartbeat(run.id);
    const sap = browserSap(publicConfig);
    sapRef.current = sap;
    const abort = new AbortController();
    abortRef.current = abort;

    try {
      let provider: LocalTranscriberInstance | undefined;
      if (config.draftSource === "local" && config.localModelId) {
        try {
          const loaded = await loadLocalModel({
            modelId: config.localModelId,
            language: config.language,
            config: publicConfig,
            signal: abort.signal,
            onProgress: setProgress,
          });
          if (cancelledRef.current) {
            await loaded.instance.close?.();
            return;
          }
          modelRef.current = loaded;
          provider = instrumentProvider(loaded.instance, collectDraft);
          actualDraftSourceRef.current = "local";
          await report({
            metrics: {
              localDraft: { modelId: loaded.modelId, loadMs: loaded.loadMs },
            },
            event: {
              type: "model_ready",
              data: { modelId: loaded.modelId, loadMs: loaded.loadMs },
            },
          });
        } catch (error) {
          if (cancelledRef.current || abort.signal.aborted) return;
          loadFailureRef.current = errorText(error);
          actualDraftSourceRef.current = "server";
          setModeLabel("fallback");
          setFallbackNote(
            `On-device model unavailable: ${loadFailureRef.current}. Using server live drafts.`,
          );
          await report({
            metrics: {
              localDraft: {
                modelId: config.localModelId,
                fallbackReason: loadFailureRef.current,
                fallbackAt: new Date().toISOString(),
              },
            },
            event: {
              type: "model_failed",
              data: { message: loadFailureRef.current },
            },
          });
        }
      }

      if (cancelledRef.current) return;

      const controller = new LiveRecordingController(sap.recordings, {
        policy: buildPolicy(config),
        codec: "opus",
        timesliceMs: 250,
        ...(provider
          ? {
              draftMode: "client",
              localTranscription: {
                modelId: config.localModelId,
                language: config.language,
                provider,
              },
            }
          : { draftMode: "server" }),
      });
      controllerRef.current = controller;

      controller.subscribe((state) => {
        if (state.transcript) {
          setServerTranscript(state.transcript as unknown as Transcript);
          if (!firstServerEventRef.current) {
            firstServerEventRef.current = true;
            void report({ event: { type: "first_server_draft" } });
          }
        }
        setModeLabel(
          state.localTranscription === "disabled"
            ? loadFailureRef.current
              ? "fallback"
              : "server"
            : state.localTranscription,
        );
        if (
          state.localTranscription === "fallback" &&
          actualDraftSourceRef.current === "local" &&
          fallbackAtRef.current === undefined
        ) {
          fallbackAtRef.current = new Date().toISOString();
          const reason = state.error ?? "On-device drafting lagged or failed";
          setFallbackNote(reason);
          toast.warning("Switched to server live drafts", {
            description: reason,
          });
          void report({
            metrics: {
              localDraft: {
                fallbackAt: fallbackAtRef.current,
                fallbackReason: reason,
              },
            },
            event: { type: "fallback", data: { reason } },
          });
        }
      });

      startAtRef.current = Date.now();
      const startPromise = controller.start();
      startPromiseRef.current = startPromise;
      await startPromise;
      if (cancelledRef.current) {
        // Cancel was pressed while the microphone/stream was starting.
        finalizingRef.current = false;
        await finalizeLive({ cancelled: true });
        return;
      }
      if (finalizingRef.current) return;
      const recordingId = controller.recordingId;
      if (recordingId) {
        await report({
          status: "recording",
          sapRecordingId: recordingId,
          event: { type: "capture_started" },
        });
      }
      if (mountedRef.current) setPhase("recording");
    } catch (error) {
      if (cancelledRef.current) {
        finalizingRef.current = false;
        await finalizeLive({ cancelled: true });
        return;
      }
      const recordingId = controllerRef.current?.recordingId;
      if (recordingId) {
        await sap.recordings.delete(recordingId).catch(() => undefined);
      }
      stopHeartbeat();
      finalizingRef.current = true;
      await report({
        status: "failed",
        error: errorText(error),
        event: { type: "failed", data: { message: errorText(error) } },
      });
      if (mountedRef.current) {
        toast.error("Could not start live recording", {
          description: errorText(error),
        });
        onCaptureEnd(run.id);
      }
    }
  }

  useEffect(() => {
    mountedRef.current = true;
    const cleanup = () => {
      mountedRef.current = false;
      // Defer so React Strict Mode's immediate remount does not stop a capture.
      window.setTimeout(() => {
        if (mountedRef.current) return;
        void finalizeLive({ cancelled: false });
      }, 0);
    };
    if (startedRef.current) return cleanup;
    startedRef.current = true;
    void begin();
    return cleanup;
    // The run id identifies this capture attempt; config is snapshotted for the run.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (phase !== "recording") return;
    const timer = window.setInterval(
      () => setElapsedMs(Date.now() - startAtRef.current),
      200,
    );
    return () => window.clearInterval(timer);
  }, [phase]);

  function cancelPreparation() {
    cancelledRef.current = true;
    abortRef.current?.abort();
    // If the controller exists, begin() is still awaiting start(); it will see
    // the cancellation and run finalizeLive. Otherwise finalize immediately.
    if (!controllerRef.current) void finalizeLive({ cancelled: true });
  }

  async function stopRecording() {
    if (phase !== "recording") return;
    setPhase("stopping");
    await finalizeLive({ cancelled: false });
  }

  const downloadFraction = progress?.fraction;

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="flex items-center gap-2">
          <Badge variant={phase === "recording" ? "default" : "secondary"}>
            {phase === "preparing"
              ? "Preparing"
              : phase === "recording"
                ? "Recording"
                : "Finalizing"}
          </Badge>
          <span className="font-mono text-sm tabular-nums text-muted-foreground">
            {phase === "recording" ? formatElapsed(elapsedMs) : "00:00"}
          </span>
        </div>
        {phase === "preparing" ? (
          <Button
            variant="outline"
            size="sm"
            onClick={() => void cancelPreparation()}
          >
            Cancel
          </Button>
        ) : (
          <Button
            variant="destructive"
            size="sm"
            disabled={phase === "stopping"}
            onClick={() => void stopRecording()}
          >
            {phase === "stopping" ? (
              <LoaderCircle className="animate-spin" />
            ) : (
              <Square className="fill-current" />
            )}
            {phase === "stopping" ? "Finalizing" : "Stop recording"}
          </Button>
        )}
      </div>

      <div className="relative overflow-hidden rounded-2xl border bg-gradient-to-b from-muted/40 to-background px-4 py-6">
        <div className="pointer-events-none absolute inset-x-0 top-0 h-24 bg-[radial-gradient(circle_at_top,color-mix(in_oklch,var(--primary),transparent_82%),transparent_70%)]" />
        <div className="relative flex flex-col items-center gap-3">
          <div className="flex size-10 items-center justify-center rounded-full border bg-background shadow-sm">
            {phase === "preparing" ? (
              <LoaderCircle className="size-4 animate-spin text-muted-foreground" />
            ) : (
              <Mic className="size-4" />
            )}
          </div>
          <AudioVisualizer
            active={phase === "recording"}
            bars={7}
            className="h-24"
          />
          <p className="text-sm font-medium">
            {phase === "preparing"
              ? "Getting the microphone and model ready"
              : phase === "recording"
                ? modeLabel === "local"
                  ? "Drafting on this device"
                  : "Drafting through SAP live transcription"
                : "Sending the last chunks and finalizing"}
          </p>
          <p className="max-w-md text-center text-xs text-muted-foreground">
            {phase === "recording"
              ? "Stop whenever you like. Final diarization and known-speaker matching run after finalization, not in this live view."
              : "The run becomes independent once submission finishes; you can immediately start another."}
          </p>
        </div>
      </div>

      {phase === "preparing" && progress ? (
        <div className="space-y-1.5">
          <div className="flex justify-between text-xs text-muted-foreground">
            <span>
              {progress.file} · {progress.filesLoaded}/{progress.filesTotal}{" "}
              files
            </span>
            <span>
              {downloadFraction !== undefined
                ? `${Math.round(downloadFraction * 100)}%`
                : "Loading"}
            </span>
          </div>
          <Progress
            value={
              downloadFraction !== undefined ? downloadFraction * 100 : null
            }
          />
        </div>
      ) : null}

      {fallbackNote ? (
        <Alert>
          <AlertTitle>Fallback in use</AlertTitle>
          <AlertDescription>{fallbackNote}</AlertDescription>
        </Alert>
      ) : null}

      {localDrafts.length > 0 && modeLabel === "local" ? (
        <div className="space-y-2">
          <div className="flex items-center gap-2">
            <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
              On-device draft
            </h3>
            <Badge variant="outline">not final</Badge>
          </div>
          <div className="space-y-1.5 rounded-xl border border-dashed bg-muted/20 px-4 py-3">
            {localDrafts.map((draft) => (
              <p key={draft.key} className="text-sm leading-6">
                {draft.text}
              </p>
            ))}
          </div>
        </div>
      ) : null}

      {serverTranscript ? (
        <div className="space-y-2">
          <h3 className="text-xs font-semibold uppercase tracking-wide text-muted-foreground">
            Server live transcript
          </h3>
          <TranscriptView transcript={serverTranscript} />
        </div>
      ) : phase === "recording" && modeLabel !== "local" ? (
        <p className="text-sm text-muted-foreground">
          Waiting for the first server draft…
        </p>
      ) : null}
    </div>
  );
}
