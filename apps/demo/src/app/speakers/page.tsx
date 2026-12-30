"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import type { Speaker } from "@sam-audio/client-sdk";
import { Mic, Plus, Square, Trash2, Upload, UserRound } from "lucide-react";
import { toast } from "sonner";
import { AudioVisualizer } from "@/components/audio-visualizer";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button, buttonVariants } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Separator } from "@/components/ui/separator";
import {
  forgetSpeaker,
  getConfig,
  getSpeakers,
  rememberSpeaker,
  updateSpeakerDirectory,
} from "@/lib/client/api";
import { WavRecorder } from "@/lib/client/media";
import { errorText } from "@/lib/client/run-flows";
import { browserSap } from "@/lib/client/sap";
import type { PublicConfig, SpeakerDto } from "@/lib/client/types";
import { cn } from "@/lib/utils";

const SNIPPET_MAX_MS = 10_000;

export default function SpeakersPage() {
  const [publicConfig, setPublicConfig] = useState<PublicConfig | null>(null);
  const publicConfigRef = useRef<PublicConfig | null>(null);
  const [speakers, setSpeakers] = useState<SpeakerDto[]>([]);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [detail, setDetail] = useState<Speaker | null>(null);
  const [externalId, setExternalId] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [candidateNames, setCandidateNames] = useState("");
  const [creating, setCreating] = useState(false);
  const [recording, setRecording] = useState(false);
  const [elapsed, setElapsed] = useState(0);
  const [busySample, setBusySample] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const recorderRef = useRef<WavRecorder | null>(null);
  const recordingSpeakerIdRef = useRef<string | null>(null);
  const timerRef = useRef<number | null>(null);
  const startedAtRef = useRef(0);
  const autoStopRef = useRef<number | null>(null);

  const refreshList = useCallback(async () => {
    const result = await getSpeakers();
    setSpeakers(result.speakers);
    return result.speakers;
  }, []);

  const selectSpeaker = useCallback(async (id: string) => {
    setSelectedId(id);
    setDetail(null);
    const config = publicConfigRef.current;
    if (!config) return;
    try {
      const speaker = await browserSap(config).speakers.get(id);
      setDetail(speaker);
      const count = speaker.samples.length;
      setSpeakers((previous) =>
        previous.map((item) =>
          item.id === id ? { ...item, sampleCount: count } : item,
        ),
      );
      await updateSpeakerDirectory(id, count).catch(() => undefined);
    } catch (caught) {
      setError(`Could not read speaker from SAP: ${errorText(caught)}`);
    }
  }, []);

  useEffect(() => {
    (async () => {
      try {
        const [config, list] = await Promise.all([getConfig(), refreshList()]);
        publicConfigRef.current = config;
        setPublicConfig(config);
        if (list[0]) void selectSpeaker(list[0].id);
      } catch (caught) {
        setError(errorText(caught));
      }
    })();
    return () => {
      if (timerRef.current !== null) window.clearInterval(timerRef.current);
      if (autoStopRef.current !== null)
        window.clearTimeout(autoStopRef.current);
      void recorderRef.current?.cancel();
    };
  }, [refreshList, selectSpeaker]);

  async function createSpeaker() {
    if (!publicConfig) return;
    const trimmedId = externalId.trim();
    if (!trimmedId) {
      toast.error("External ID is required");
      return;
    }
    setCreating(true);
    try {
      const sap = browserSap(publicConfig);
      const created = await sap.speakers.create(
        trimmedId,
        displayName.trim() || undefined,
        candidateNames
          .split(",")
          .map((name) => name.trim())
          .filter(Boolean),
      );
      await rememberSpeaker({
        id: created.id,
        externalId: created.external_id,
        displayName: displayName.trim() || null,
        candidateNames: created.candidate_names ?? [],
        sampleCount: 0,
      });
      await refreshList();
      setExternalId("");
      setDisplayName("");
      setCandidateNames("");
      await selectSpeaker(created.id);
      toast.success("Speaker created", {
        description: "Add a snippet so it can be matched in transcripts.",
      });
    } catch (caught) {
      toast.error("Could not create speaker", {
        description: errorText(caught),
      });
    } finally {
      setCreating(false);
    }
  }

  async function addSample(
    blob: Blob,
    contentType: string,
    speakerId: string,
  ) {
    if (!publicConfig) return;
    setBusySample(true);
    try {
      await browserSap(publicConfig).speakers.addSample(speakerId, blob, {
        contentType,
      });
      await selectSpeaker(speakerId);
      await refreshList();
      toast.success("Snippet added");
    } catch (caught) {
      toast.error("Could not add snippet", { description: errorText(caught) });
    } finally {
      setBusySample(false);
    }
  }

  async function toggleRecording() {
    if (recording) {
      await stopRecording();
      return;
    }
    if (!detail) return;
    if (typeof MediaRecorder === "undefined") {
      toast.error("This browser cannot capture microphone audio");
      return;
    }
    const targetSpeakerId = detail.id;
    const recorder = new WavRecorder();
    recorderRef.current = recorder;
    recordingSpeakerIdRef.current = targetSpeakerId;
    try {
      await recorder.start();
      startedAtRef.current = Date.now();
      setElapsed(0);
      setRecording(true);
      timerRef.current = window.setInterval(
        () => setElapsed(Date.now() - startedAtRef.current),
        100,
      );
      autoStopRef.current = window.setTimeout(
        () => void stopRecording(),
        SNIPPET_MAX_MS,
      );
    } catch (caught) {
      recorderRef.current = null;
      recordingSpeakerIdRef.current = null;
      toast.error("Could not start snippet capture", {
        description: errorText(caught),
      });
    }
  }

  async function stopRecording() {
    if (timerRef.current !== null) window.clearInterval(timerRef.current);
    if (autoStopRef.current !== null) window.clearTimeout(autoStopRef.current);
    timerRef.current = null;
    autoStopRef.current = null;
    setRecording(false);
    const targetSpeakerId = recordingSpeakerIdRef.current;
    try {
      const blob = await recorderRef.current?.stop();
      if (blob && blob.size > 44 && targetSpeakerId) {
        await addSample(blob, "audio/wav", targetSpeakerId);
      }
    } catch (caught) {
      toast.error("Could not save snippet", { description: errorText(caught) });
    } finally {
      recorderRef.current = null;
      recordingSpeakerIdRef.current = null;
    }
  }

  async function uploadWav(file: File) {
    if (
      !file.name.toLowerCase().endsWith(".wav") &&
      file.type !== "audio/wav" &&
      file.type !== "audio/x-wav"
    ) {
      toast.error("Use a WAV file for snippets");
      return;
    }
    if (!detail) return;
    await addSample(file, "audio/wav", detail.id);
  }

  async function removeSample(sampleId: string) {
    if (!publicConfig || !detail) return;
    try {
      await browserSap(publicConfig).speakers.deleteSample(detail.id, sampleId);
      await selectSpeaker(detail.id);
      await refreshList();
    } catch (caught) {
      toast.error("Could not delete snippet", {
        description: errorText(caught),
      });
    }
  }

  async function removeSpeaker(speaker: SpeakerDto) {
    if (!publicConfig) return;
    if (
      !window.confirm(
        `Delete ${speaker.displayName ?? speaker.externalId} and all its snippets from SAP?`,
      )
    )
      return;
    try {
      await browserSap(publicConfig).speakers.delete(speaker.id);
      await forgetSpeaker(speaker.id);
      const remaining = await refreshList();
      setSelectedId(null);
      setDetail(null);
      if (remaining[0]) void selectSpeaker(remaining[0].id);
    } catch (caught) {
      toast.error("Could not delete speaker", {
        description: errorText(caught),
      });
    }
  }

  return (
    <div className="space-y-6">
      <div>
        <p className="text-xs font-medium uppercase tracking-[0.18em] text-muted-foreground">
          Known-speaker matching
        </p>
        <h1 className="mt-1 text-2xl font-semibold tracking-tight">Speakers</h1>
        <p className="mt-1 max-w-2xl text-sm text-muted-foreground">
          Create SAP speaker identities, then record or upload short WAV
          snippets. Select enrolled speakers on a run to see whether final
          speaker clusters resolve to these names.
        </p>
      </div>

      {error ? (
        <Alert variant="destructive">
          <AlertTitle>SAP connection problem</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}

      <div className="grid gap-6 lg:grid-cols-[360px_minmax(0,1fr)]">
        <div className="space-y-4">
          <Card>
            <CardHeader>
              <CardTitle className="text-base">New speaker</CardTitle>
              <CardDescription>
                The SAP id is stored here so the app can list identities.
              </CardDescription>
            </CardHeader>
            <CardContent className="space-y-3">
              <div className="space-y-2">
                <Label htmlFor="speaker-external-id">External ID</Label>
                <Input
                  id="speaker-external-id"
                  placeholder="e.g. sam"
                  value={externalId}
                  onChange={(event) => setExternalId(event.target.value)}
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="speaker-display-name">Display name</Label>
                <Input
                  id="speaker-display-name"
                  placeholder="e.g. Sam Rivera"
                  value={displayName}
                  onChange={(event) => setDisplayName(event.target.value)}
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="speaker-candidate-names">
                  Candidate names (optional)
                </Label>
                <Input
                  id="speaker-candidate-names"
                  placeholder="Sam, Sammy"
                  value={candidateNames}
                  onChange={(event) => setCandidateNames(event.target.value)}
                />
                <p className="text-xs text-muted-foreground">
                  Spoken names SAP may replace in final transcript text. Comma
                  separated.
                </p>
              </div>
              <Button
                className="w-full"
                disabled={creating || !publicConfig || recording}
                onClick={() => void createSpeaker()}
              >
                {creating ? (
                  <span className="size-4 animate-spin rounded-full border-2 border-current border-t-transparent" />
                ) : (
                  <Plus />
                )}
                Create speaker
              </Button>
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle className="text-base">Enrolled identities</CardTitle>
              <CardDescription>
                {speakers.length} remembered in the app.
              </CardDescription>
            </CardHeader>
            <CardContent className="space-y-1.5">
              {speakers.length === 0 ? (
                <p className="text-sm text-muted-foreground">
                  No speakers yet.
                </p>
              ) : (
                speakers.map((speaker) => (
                  <div
                    key={speaker.id}
                    className={cn(
                      "flex items-center gap-2 rounded-lg border p-1",
                      selectedId === speaker.id
                        ? "border-primary bg-primary/5"
                        : "",
                    )}
                  >
                    <button
                      type="button"
                      disabled={recording}
                      className="flex min-w-0 flex-1 items-center gap-2 rounded-md px-2 py-1.5 text-left hover:bg-muted/50 disabled:pointer-events-none disabled:opacity-60"
                      onClick={() => void selectSpeaker(speaker.id)}
                    >
                      <span className="flex size-7 shrink-0 items-center justify-center rounded-full bg-muted">
                        <UserRound className="size-3.5" />
                      </span>
                      <span className="min-w-0 flex-1">
                        <span className="block truncate text-sm font-medium">
                          {speaker.displayName ?? speaker.externalId}
                        </span>
                        <span className="block truncate text-xs text-muted-foreground">
                          {speaker.externalId} · {speaker.sampleCount} snippet
                          {speaker.sampleCount === 1 ? "" : "s"}
                        </span>
                      </span>
                    </button>
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      aria-label="Delete speaker"
                      disabled={recording}
                      onClick={() => void removeSpeaker(speaker)}
                    >
                      <Trash2 />
                    </Button>
                  </div>
                ))
              )}
            </CardContent>
          </Card>
        </div>

        <Card>
          <CardHeader className="border-b bg-muted/30">
            <CardTitle className="text-base">
              {detail
                ? (detail.display_name ?? detail.external_id)
                : "Select a speaker"}
            </CardTitle>
            <CardDescription>
              Record a clear, single-voice snippet here. It is sent as 16 kHz
              mono WAV and embedded by SAP.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-6 pt-6">
            {!detail ? (
              <p className="text-sm text-muted-foreground">
                Pick a speaker on the left or create one.
              </p>
            ) : (
              <>
                <div className="space-y-3 rounded-xl border bg-gradient-to-b from-muted/40 to-background p-4">
                  <div className="flex items-center justify-between gap-3">
                    <div className="flex items-center gap-2">
                      <Badge variant={recording ? "default" : "secondary"}>
                        {recording ? "Recording snippet" : "Snippet recorder"}
                      </Badge>
                      {recording ? (
                        <span className="font-mono text-sm tabular-nums text-muted-foreground">
                          {(Math.min(SNIPPET_MAX_MS, elapsed) / 1000).toFixed(
                            1,
                          )}
                          s / 10s
                        </span>
                      ) : null}
                    </div>
                    <Button
                      variant={recording ? "destructive" : "default"}
                      size="sm"
                      disabled={busySample}
                      onClick={() => void toggleRecording()}
                    >
                      {recording ? (
                        <Square className="fill-current" />
                      ) : (
                        <Mic />
                      )}
                      {recording ? "Stop and add" : "Record snippet"}
                    </Button>
                  </div>
                  <AudioVisualizer
                    active={recording}
                    bars={7}
                    className="h-20"
                  />
                  <p className="text-center text-xs text-muted-foreground">
                    Up to 10 seconds. Speak naturally in a quiet room.
                  </p>
                </div>

                <div className="flex flex-wrap items-center gap-3">
                  <label
                    htmlFor="wav-upload"
                    aria-disabled={busySample || recording}
                    className={cn(
                      buttonVariants({ variant: "outline", size: "sm" }),
                      (busySample || recording) &&
                        "pointer-events-none opacity-50",
                    )}
                  >
                    <Upload /> Upload WAV
                  </label>
                  <input
                    id="wav-upload"
                    type="file"
                    accept=".wav,audio/wav,audio/x-wav"
                    className="sr-only"
                    disabled={busySample || recording}
                    onChange={(event) => {
                      const chosen = event.target.files?.[0];
                      event.target.value = "";
                      if (chosen) void uploadWav(chosen);
                    }}
                  />
                  <span className="text-xs text-muted-foreground">
                    or send an existing WAV file.
                  </span>
                </div>

                <Separator />

                <div>
                  <div className="mb-2 flex items-center justify-between">
                    <h2 className="text-sm font-medium">Snippets in SAP</h2>
                    <Badge variant="outline">{detail.samples.length}</Badge>
                  </div>
                  {detail.samples.length === 0 ? (
                    <p className="text-sm text-muted-foreground">
                      No snippets yet. Speaker matching needs at least one
                      embedding for this identity.
                    </p>
                  ) : (
                    <ul className="space-y-2">
                      {detail.samples.map((sample) => (
                        <li
                          key={sample.id}
                          className="flex items-center justify-between gap-3 rounded-lg border px-3 py-2 text-sm"
                        >
                          <div>
                            <p className="font-medium">{sample.media_type}</p>
                            <p className="font-mono text-[11px] text-muted-foreground">
                              {(sample.size_bytes / 1024).toFixed(1)} KiB ·{" "}
                              {sample.id}
                            </p>
                          </div>
                          <Button
                            variant="ghost"
                            size="icon-sm"
                            aria-label="Delete snippet"
                            onClick={() => void removeSample(sample.id)}
                          >
                            <Trash2 />
                          </Button>
                        </li>
                      ))}
                    </ul>
                  )}
                </div>
              </>
            )}
          </CardContent>
        </Card>
      </div>
    </div>
  );
}
