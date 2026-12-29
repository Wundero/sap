"use client";

import { useEffect, useRef, useState } from "react";
import { LoaderCircle, Mic, Square } from "lucide-react";
import { toast } from "sonner";
import { AudioVisualizer } from "@/components/audio-visualizer";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { patchRun, startRunHeartbeat } from "@/lib/client/api";
import { CAPTURE_CANCELLED, ClipRecorder } from "@/lib/client/media";
import { errorText, uploadClipRun } from "@/lib/client/run-flows";
import { browserSap } from "@/lib/client/sap";
import type { PublicConfig, RunDto } from "@/lib/client/types";
import type { RunConfig } from "@/lib/domain";

function formatElapsed(ms: number): string {
  const totalSeconds = Math.floor(ms / 1000);
  return `${String(Math.floor(totalSeconds / 60)).padStart(2, "0")}:${String(totalSeconds % 60).padStart(2, "0")}`;
}

export function ClipCapture({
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
  const [phase, setPhase] = useState<"starting" | "recording" | "stopping">(
    "starting",
  );
  const [elapsedMs, setElapsedMs] = useState(0);
  const recorderRef = useRef<ClipRecorder | null>(null);
  const startedAtRef = useRef(0);
  const startedRef = useRef(false);
  const mountedRef = useRef(true);
  const finishingRef = useRef(false);
  const cancelledRef = useRef(false);
  const stopHeartbeatRef = useRef<(() => void) | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    const cleanup = () => {
      mountedRef.current = false;
      window.setTimeout(() => {
        if (mountedRef.current || finishingRef.current) return;
        const active = recorderRef.current;
        if (!active) return;
        // Navigating away abandons this pre-submission capture.
        finishingRef.current = true;
        cancelledRef.current = true;
        recorderRef.current = null;
        stopHeartbeatRef.current?.();
        stopHeartbeatRef.current = null;
        void active
          .cancel()
          .then(() =>
            patchRun(run.id, {
              status: "cancelled",
              event: {
                type: "cancelled",
                data: { stage: "recording", reason: "navigated_away" },
              },
            }),
          )
          .catch(() => undefined);
      }, 0);
    };

    if (startedRef.current) return cleanup;
    startedRef.current = true;
    stopHeartbeatRef.current = startRunHeartbeat(run.id);
    const recorder = new ClipRecorder();
    recorderRef.current = recorder;
    (async () => {
      try {
        await recorder.start();
        if (cancelledRef.current) {
          await recorder.cancel();
          return;
        }
        startedAtRef.current = Date.now();
        setPhase("recording");
        await patchRun(run.id, {
          status: "recording",
          event: { type: "capture_started" },
        }).catch(() => undefined);
      } catch (error) {
        if (
          cancelledRef.current ||
          errorText(error) === CAPTURE_CANCELLED
        ) {
          return;
        }
        stopHeartbeatRef.current?.();
        stopHeartbeatRef.current = null;
        recorderRef.current = null;
        await patchRun(run.id, {
          status: "failed",
          error: errorText(error),
          event: { type: "failed", data: { message: errorText(error) } },
        }).catch(() => undefined);
        if (mountedRef.current) {
          toast.error("Could not start recording", {
            description: errorText(error),
          });
          onCaptureEnd(run.id);
        }
      }
    })();

    return cleanup;
    // Start exactly once for this capture attempt.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);

  useEffect(() => {
    if (phase !== "recording") return;
    const timer = window.setInterval(
      () => setElapsedMs(Date.now() - startedAtRef.current),
      200,
    );
    return () => window.clearInterval(timer);
  }, [phase]);

  async function cancel() {
    const recorder = recorderRef.current;
    if (!recorder || finishingRef.current) return;
    finishingRef.current = true;
    cancelledRef.current = true;
    recorderRef.current = null;
    stopHeartbeatRef.current?.();
    stopHeartbeatRef.current = null;
    await recorder.cancel();
    await patchRun(run.id, {
      status: "cancelled",
      event: { type: "cancelled", data: { stage: "recording" } },
    }).catch(() => undefined);
    if (mountedRef.current) onCaptureEnd(run.id);
  }

  async function stop() {
    const recorder = recorderRef.current;
    if (!recorder || finishingRef.current) return;
    finishingRef.current = true;
    recorderRef.current = null;
    setPhase("stopping");
    try {
      const blob = await recorder.stop();
      const durationMs = Date.now() - startedAtRef.current;
      const sap = browserSap(publicConfig);
      toast.info("Uploading clip in the background", {
        description:
          "You can start another capture now; final processing continues independently.",
      });
      void uploadClipRun({ run, config, sap, blob, durationMs });
    } catch (error) {
      await patchRun(run.id, {
        status: "failed",
        error: errorText(error),
        event: { type: "failed", data: { message: errorText(error) } },
      }).catch(() => undefined);
      if (mountedRef.current) {
        toast.error("Could not finish recording", {
          description: errorText(error),
        });
      }
    } finally {
      stopHeartbeatRef.current?.();
      stopHeartbeatRef.current = null;
      if (mountedRef.current) onCaptureEnd(run.id);
    }
  }

  return (
    <div className="space-y-4">
      <div className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-2">
          <Badge variant={phase === "recording" ? "default" : "secondary"}>
            {phase === "starting"
              ? "Starting"
              : phase === "recording"
                ? "Recording clip"
                : "Preparing upload"}
          </Badge>
          <span className="font-mono text-sm tabular-nums text-muted-foreground">
            {formatElapsed(elapsedMs)}
          </span>
        </div>
        {phase === "recording" ? (
          <div className="flex gap-2">
            <Button variant="outline" size="sm" onClick={() => void cancel()}>
              Discard
            </Button>
            <Button variant="destructive" size="sm" onClick={() => void stop()}>
              <Square className="fill-current" />
              Stop and upload
            </Button>
          </div>
        ) : (
          <Button variant="outline" size="sm" disabled>
            <LoaderCircle className="animate-spin" />
            {phase === "starting" ? "Waiting for microphone" : "Saving clip"}
          </Button>
        )}
      </div>
      <div className="flex flex-col items-center gap-3 rounded-2xl border bg-gradient-to-b from-muted/40 to-background px-4 py-7">
        <div className="flex size-10 items-center justify-center rounded-full border bg-background shadow-sm">
          {phase === "recording" ? (
            <Mic className="size-4" />
          ) : (
            <LoaderCircle className="size-4 animate-spin" />
          )}
        </div>
        <AudioVisualizer
          active={phase === "recording"}
          bars={7}
          className="h-24"
        />
        <p className="max-w-md text-center text-xs text-muted-foreground">
          This path records locally first. After you stop, the clip uploads as
          reliable recording chunks and SAP produces only the final transcript.
          Upload continues if you start another run.
        </p>
      </div>
    </div>
  );
}
