"use client";

import { useEffect, useRef, useState } from "react";
import {
  createBrowserSpeechSynthesizer,
  createLocalVoiceTranscriber,
  createServerVoiceTranscriber,
  createVoiceSession,
  type SpeechSynthesizer,
  type VoiceMode,
  type VoiceSession,
} from "@sam-audio/client-sdk";
import {
  createLocalTranscriber,
  type LocalTranscriber,
  type ModelDownloadProgress,
} from "@sam-audio/client-sdk/local";
import { useVoiceSession } from "@sam-audio/client-sdk-react";
import { CircleAlert, LoaderCircle, Mic, MicOff, Play, Radio, Square } from "lucide-react";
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
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { getConfig } from "@/lib/client/api";
import { browserSap } from "@/lib/client/sap";
import type { PublicConfig } from "@/lib/client/types";
import {
  DEFAULT_WAKE_PHRASE,
  DEFAULT_WAKE_QUIET_MS,
  VOICE_MODES,
  VOICE_SOURCES,
  validateVoiceLabSettings,
  voiceMetricRows,
  voiceMicrophoneLabel,
  voiceWakeLabel,
  type VoiceLabInput,
  type VoiceLabSettings,
  type VoiceSource,
} from "@/lib/voice";
import { cn } from "@/lib/utils";

interface PreparedVoice {
  session: VoiceSession;
  settings: VoiceLabSettings;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

async function prepareLocalTranscriber(
  onProgress: (progress: ModelDownloadProgress) => void,
): Promise<LocalTranscriber> {
  return createLocalTranscriber({
    language: "en",
    worker: false,
    loadRuntimeAsset: async (name) => {
      const response = await fetch(
        `/api/voice-assets/${encodeURIComponent(name)}`,
      );
      if (!response.ok) {
        throw new Error(
          `local runtime asset '${name}' failed with HTTP ${response.status}`,
        );
      }
      return response.arrayBuffer();
    },
    onProgress,
  });
}

export function VoiceLab() {
  const [config, setConfig] = useState<PublicConfig | null>(null);
  const [configChecked, setConfigChecked] = useState(false);
  const [input, setInput] = useState<VoiceLabInput>({
    mode: "conversation",
    source: "local",
    wakePhrase: DEFAULT_WAKE_PHRASE,
    wakeQuietMs: DEFAULT_WAKE_QUIET_MS,
    replyAloud: false,
  });
  const [prepared, setPrepared] = useState<PreparedVoice | null>(null);
  const [preparing, setPreparing] = useState(false);
  const [progress, setProgress] = useState<ModelDownloadProgress | null>(null);
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [prepareError, setPrepareError] = useState<string | null>(null);
  const preparedRef = useRef<PreparedVoice | null>(null);
  const preparingRef = useRef(false);
  const mountedRef = useRef(true);
  const pendingLocalRef = useRef(new Set<LocalTranscriber>());

  function setPreparedValue(value: PreparedVoice | null) {
    preparedRef.current = value;
    if (mountedRef.current) setPrepared(value);
  }

  async function closePrepared() {
    const active = preparedRef.current;
    setPreparedValue(null);
    if (active !== null) await active.session.close().catch(() => undefined);
  }

  useEffect(() => {
    mountedRef.current = true;
    let cancelled = false;
    void getConfig()
      .then((value) => {
        if (!cancelled) setConfig(value);
      })
      .catch(() => {
        if (!cancelled) setConfig(null);
      })
      .finally(() => {
        if (!cancelled) setConfigChecked(true);
      });
    return () => {
      cancelled = true;
      mountedRef.current = false;
      const active = preparedRef.current;
      preparedRef.current = null;
      if (active !== null) void active.session.close().catch(() => undefined);
      for (const model of pendingLocalRef.current) {
        void model.close().catch(() => undefined);
      }
      pendingLocalRef.current.clear();
    };
  }, []);

  function patch(next: Partial<VoiceLabInput>) {
    setInput((previous) => ({ ...previous, ...next }));
    setErrors({});
    setPrepareError(null);
  }

  async function prepare() {
    if (preparingRef.current) return;
    const validated = validateVoiceLabSettings(input, {
      serverAvailable: config !== null,
    });
    if (!validated.ok) {
      setErrors(validated.errors);
      return;
    }
    const settings = validated.value;
    preparingRef.current = true;
    setPreparing(true);
    setPrepareError(null);
    setProgress(null);
    let localTranscriber: LocalTranscriber | null = null;
    let detectorLocal: LocalTranscriber | null = null;
    let createdSession: VoiceSession | null = null;
    const reportProgress = (entry: ModelDownloadProgress) => {
      if (mountedRef.current) setProgress(entry);
    };
    try {
      if (settings.source === "local") {
        localTranscriber = await prepareLocalTranscriber(reportProgress);
        if (!mountedRef.current) {
          await localTranscriber.close().catch(() => undefined);
          return;
        }
        pendingLocalRef.current.add(localTranscriber);
      }
      const transcriber =
        settings.source === "local"
          ? createLocalVoiceTranscriber(localTranscriber!)
          : createServerVoiceTranscriber(
              browserSap(config!).recordings,
              { title: "voice-demo" },
            );
      let wakeDetector = undefined;
      if (settings.source === "server" && settings.wakePhrase.length > 0) {
        detectorLocal = await prepareLocalTranscriber(reportProgress);
        if (!mountedRef.current) {
          await detectorLocal.close().catch(() => undefined);
          await localTranscriber?.close().catch(() => undefined);
          return;
        }
        pendingLocalRef.current.add(detectorLocal);
        wakeDetector = createLocalVoiceTranscriber(detectorLocal);
      }
      let speaker: SpeechSynthesizer | undefined;
      if (settings.replyAloud) {
        speaker = createBrowserSpeechSynthesizer({ language: "en" });
      }
      const session = createVoiceSession({
        mode: settings.mode,
        transcriber,
        ...(settings.wakePhrase.length > 0 ? { wakePhrase: settings.wakePhrase } : {}),
        ...(wakeDetector === undefined ? {} : { wakeDetector }),
        wakeQuietMs: settings.wakeQuietMs,
        ...(speaker === undefined ? {} : { speaker }),
      });
      createdSession = session;
      if (localTranscriber !== null) pendingLocalRef.current.delete(localTranscriber);
      if (detectorLocal !== null) pendingLocalRef.current.delete(detectorLocal);
      if (!mountedRef.current) {
        await session.close().catch(() => undefined);
        return;
      }
      setPreparedValue({ session, settings });
      setConfigChecked(true);
    } catch (error) {
      if (createdSession !== null) {
        await createdSession.close().catch(() => undefined);
      } else {
        await localTranscriber?.close().catch(() => undefined);
        await detectorLocal?.close().catch(() => undefined);
      }
      if (localTranscriber !== null) pendingLocalRef.current.delete(localTranscriber);
      if (detectorLocal !== null) pendingLocalRef.current.delete(detectorLocal);
      if (mountedRef.current) setPrepareError(errorText(error));
    } finally {
      preparingRef.current = false;
      if (mountedRef.current) {
        setPreparing(false);
        setProgress(null);
      }
    }
  }

  const locked = prepared !== null || preparing;
  const errorMessages = Object.entries(errors)
    .filter(([key, message]) => key !== "source" && Boolean(message))
    .map(([, message]) => message);

  return (
    <div className="grid gap-6 lg:grid-cols-[minmax(0,420px)_minmax(0,1fr)]">
      <Card className="overflow-hidden">
        <CardHeader className="border-b bg-muted/30">
          <CardTitle>Voice setup</CardTitle>
          <CardDescription>
            Exercise push-to-talk, conversation and always-on with local
            transcription or a configured SAP server.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-6 pt-6">
          <section className="space-y-2">
            <Label>Transcription source</Label>
            <div className="grid gap-2" role="radiogroup" aria-label="Transcription source">
              {VOICE_SOURCES.map((source) => {
                const available = source.id === "local" || config !== null;
                const active = input.source === source.id;
                return (
                  <button
                    key={source.id}
                    type="button"
                    role="radio"
                    aria-checked={active}
                    disabled={locked || !available}
                    onClick={() => patch({ source: source.id as VoiceSource })}
                    className={cn(
                      "rounded-xl border px-3 py-2.5 text-left transition-colors disabled:opacity-50",
                      active
                        ? "border-primary bg-primary/5 ring-1 ring-primary"
                        : "hover:bg-muted/50",
                    )}
                  >
                    <span className="block text-sm font-medium">{source.label}</span>
                    <span className="block text-xs text-muted-foreground">
                      {source.hint}
                      {source.id === "server" && configChecked && config === null
                        ? " (app /api/config unavailable)"
                        : ""}
                    </span>
                  </button>
                );
              })}
            </div>
          </section>

          <section className="space-y-2">
            <Label htmlFor="voice-wake-phrase">Wake phrase (optional)</Label>
            <Input
              id="voice-wake-phrase"
              value={input.wakePhrase}
              disabled={locked}
              maxLength={120}
              onChange={(event) => patch({ wakePhrase: event.target.value })}
              placeholder="e.g. hey sap"
            />
            <p className="text-xs text-muted-foreground">
              Matched by a local detector before any server transcription.
              {input.source === "server" && input.wakePhrase.trim().length > 0
                ? " Server source also loads the local detector; pre-wake audio never reaches SAP."
                : ""}
            </p>
            {errors.wakePhrase ? (
              <p className="text-xs text-destructive">{errors.wakePhrase}</p>
            ) : null}
          </section>

          <section className="grid gap-4 sm:grid-cols-2">
            <div className="space-y-2">
              <Label htmlFor="voice-wake-quiet">Wake quiet period (ms)</Label>
              <Input
                id="voice-wake-quiet"
                inputMode="numeric"
                value={input.wakeQuietMs}
                disabled={locked}
                onChange={(event) => patch({ wakeQuietMs: event.target.value })}
              />
              {errors.wakeQuietMs ? (
                <p className="text-xs text-destructive">{errors.wakeQuietMs}</p>
              ) : null}
            </div>
            <div className="space-y-2">
              <Label>Reply aloud</Label>
              <div className="flex h-9 items-center gap-2">
                <Switch
                  checked={input.replyAloud}
                  disabled={locked}
                  onCheckedChange={(checked) => patch({ replyAloud: checked })}
                />
                <span className="text-xs text-muted-foreground">
                  Browser speechSynthesis (may use the network)
                </span>
              </div>
            </div>
          </section>

          {errors.source ? (
            <p className="text-xs text-destructive">{errors.source}</p>
          ) : null}
          {errorMessages.length > 0 ? (
            <Alert variant="destructive">
              <CircleAlert />
              <AlertTitle>Check voice settings</AlertTitle>
              <AlertDescription>
                <ul className="list-disc space-y-0.5 pl-4">
                  {errorMessages.map((message) => (
                    <li key={message}>{message}</li>
                  ))}
                </ul>
              </AlertDescription>
            </Alert>
          ) : null}
          {prepareError ? (
            <Alert variant="destructive">
              <CircleAlert />
              <AlertTitle>Could not prepare voice session</AlertTitle>
              <AlertDescription>{prepareError}</AlertDescription>
            </Alert>
          ) : null}
          {progress ? (
            <p className="text-xs text-muted-foreground">
              Loading local model: {progress.filesLoaded}/{progress.filesTotal} files
              {progress.fraction === undefined
                ? ""
                : ` (${Math.round(progress.fraction * 100)}%)`}
            </p>
          ) : null}

          {prepared === null ? (
            <Button
              className="w-full"
              disabled={preparing || (configChecked && input.source === "server" && config === null)}
              onClick={() => void prepare()}
            >
              {preparing ? <LoaderCircle className="animate-spin" /> : <Mic />}
              {preparing ? "Preparing voice…" : "Prepare voice session"}
            </Button>
          ) : (
            <Button variant="outline" className="w-full" onClick={() => void closePrepared()}>
              <Square /> Stop and release microphone
            </Button>
          )}
          <p className="text-xs text-muted-foreground">
            Mode switches reuse the same microphone stream. Changing
            transcription, wake or quiet settings requires releasing and
            preparing again.
          </p>
        </CardContent>
      </Card>

      {prepared ? (
        <VoiceRunner
          session={prepared.session}
          initialMode={prepared.settings.mode}
          wakePhrase={prepared.settings.wakePhrase}
          wakeQuietMs={prepared.settings.wakeQuietMs}
          replyAloud={prepared.settings.replyAloud}
          onClose={() => void closePrepared()}
        />
      ) : (
        <Card>
          <CardHeader>
            <CardTitle>Ready when you are</CardTitle>
            <CardDescription>
              On-device mode works without a SAP server. A server mode wake
              phrase automatically adds the local wake detector, and a
              non-local transcriber without one fails configuration explicitly.
            </CardDescription>
          </CardHeader>
          <CardContent className="text-sm text-muted-foreground">
            Start a session to see the microphone indicator, mode controls,
            transcript, turns, interruptions and measurement counters.
          </CardContent>
        </Card>
      )}
    </div>
  );
}

function VoiceRunner({
  session,
  initialMode,
  wakePhrase,
  wakeQuietMs,
  replyAloud,
  onClose,
}: {
  session: VoiceSession;
  initialMode: VoiceMode;
  wakePhrase: string;
  wakeQuietMs: number;
  replyAloud: boolean;
  onClose: () => void;
}) {
  const [mode, setMode] = useState<VoiceMode>(initialMode);
  const [actionError, setActionError] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);
  const holdingRef = useRef(false);
  const voice = useVoiceSession(session, {
    onTurn: (event) => {
      if (!replyAloud) return;
      void session
        .speak(`I heard: ${event.text}`)
        .catch((error: unknown) => setActionError(errorText(error)));
    },
  });

  function switchMode(next: VoiceMode) {
    try {
      voice.setMode(next);
      setMode(next);
      setActionError(null);
    } catch (error) {
      setActionError(errorText(error));
    }
  }

  async function start() {
    setStarting(true);
    setActionError(null);
    try {
      await voice.start();
    } catch (error) {
      setActionError(errorText(error));
    } finally {
      setStarting(false);
    }
  }

  async function muteOrUnmute() {
    setActionError(null);
    try {
      if (voice.state.muted) await voice.unmute();
      else await voice.mute();
    } catch (error) {
      setActionError(errorText(error));
    }
  }

  const metrics = voice.metrics;

  return (
    <div className="space-y-4">
      <Card>
        <CardHeader className="border-b bg-muted/30">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div>
              <CardTitle className="flex items-center gap-2 text-base">
                {voice.listening ? <Mic className="size-4" /> : <MicOff className="size-4" />}
                {voiceMicrophoneLabel(voice.state)}
              </CardTitle>
              <CardDescription>
                {voiceWakeLabel(voice.state)} · state {voice.state.state} · mode {mode}
              </CardDescription>
            </div>
            <div className="flex flex-wrap gap-2">
              <Badge variant={voice.listening ? "default" : "secondary"}>
                {voice.state.listening ? "Microphone on" : "Microphone off"}
              </Badge>
              <Badge variant="outline">{voice.state.state}</Badge>
            </div>
          </div>
        </CardHeader>
        <CardContent className="space-y-4 pt-6">
          <div className="grid gap-2 sm:grid-cols-3" role="radiogroup" aria-label="Voice mode">
            {VOICE_MODES.map((entry) => (
              <button
                key={entry.id}
                type="button"
                role="radio"
                aria-checked={mode === entry.id}
                onClick={() => switchMode(entry.id)}
                className={cn(
                  "rounded-xl border px-3 py-2.5 text-left transition-colors",
                  mode === entry.id
                    ? "border-primary bg-primary/5 ring-1 ring-primary"
                    : "hover:bg-muted/50",
                )}
              >
                <span className="block text-sm font-medium">{entry.label}</span>
                <span className="block text-xs text-muted-foreground">{entry.hint}</span>
              </button>
            ))}
          </div>

          {actionError ? (
            <Alert variant="destructive">
              <CircleAlert />
              <AlertTitle>Voice action failed</AlertTitle>
              <AlertDescription>{actionError}</AlertDescription>
            </Alert>
          ) : null}

          <div className="flex flex-wrap items-center gap-2">
            {voice.state.state === "idle" ? (
              <Button disabled={starting} onClick={() => void start()}>
                {starting ? <LoaderCircle className="animate-spin" /> : <Play />}
                Start microphone
              </Button>
            ) : null}
            <Button variant="outline" onClick={() => void muteOrUnmute()}>
              {voice.state.muted ? <Mic /> : <MicOff />}
              {voice.state.muted ? "Unmute" : "Mute"}
            </Button>
            <Button variant="outline" onClick={() => voice.cancel()}>
              Cancel turn/output
            </Button>
            <Button variant="outline" onClick={() => void voice.stop()}>
              <Square /> Stop
            </Button>
            <Button variant="ghost" onClick={onClose}>
              Release
            </Button>
          </div>

          {mode === "push-to-talk" ? (
            <div className="flex flex-wrap items-center gap-2">
              <Button
                onPointerDown={(event) => {
                  event.currentTarget.setPointerCapture?.(event.pointerId);
                  holdingRef.current = true;
                  voice.pressPushToTalk();
                }}
                onPointerUp={() => {
                  if (!holdingRef.current) return;
                  holdingRef.current = false;
                  voice.releasePushToTalk();
                }}
                onPointerLeave={() => {
                  if (!holdingRef.current) return;
                  holdingRef.current = false;
                  voice.releasePushToTalk();
                }}
                onPointerCancel={() => {
                  if (!holdingRef.current) return;
                  holdingRef.current = false;
                  voice.releasePushToTalk();
                }}
              >
                <Mic /> Hold to talk
              </Button>
              <span className="text-xs text-muted-foreground">
                Hold to talk; release keeps the last word. Cancel discards.
              </span>
            </div>
          ) : (
            <p className="text-xs text-muted-foreground">
              {mode === "always-on"
                ? wakePhrase
                  ? `Listening locally for “${wakePhrase}”; after wake, conversation stays open for ${wakeQuietMs} ms of quiet.`
                  : "Always-on without a wake phrase transcribes every detected utterance until stopped."
                : "Speech starts a turn; silence and end-of-turn handling end it; speaking over a reply barges in."}
            </p>
          )}
        </CardContent>
      </Card>

      <div className="grid gap-4 md:grid-cols-2">
        <Card>
          <CardHeader>
            <CardTitle className="text-base">Transcript and turns</CardTitle>
          </CardHeader>
          <CardContent className="space-y-3 text-sm">
            <div>
              <p className="text-xs uppercase tracking-wide text-muted-foreground">Latest transcript</p>
              <p className="mt-1 whitespace-pre-wrap">
                {voice.transcript?.text || voice.state.transcript || "—"}
                {voice.transcript?.final ? " (final)" : ""}
              </p>
            </div>
            <div>
              <p className="text-xs uppercase tracking-wide text-muted-foreground">
                Turns ({voice.turns.length})
              </p>
              <ul className="mt-1 space-y-1">
                {voice.turns.length === 0 ? <li className="text-muted-foreground">—</li> : null}
                {voice.turns.slice(-5).map((turn, index) => (
                  <li key={`${turn.text}-${index}`} className="rounded border px-2 py-1">
                    {turn.text}
                  </li>
                ))}
              </ul>
            </div>
            <div className="grid gap-2 sm:grid-cols-2">
              <div>
                <p className="text-xs uppercase tracking-wide text-muted-foreground">
                  Interruptions ({voice.interruptions.length})
                </p>
                <ul className="mt-1 space-y-1 text-xs">
                  {voice.interruptions.slice(-3).map((event, index) => (
                    <li key={`${event.reason}-${index}`}>
                      {event.reason}: heard “{event.heardText || "—"}”, spoken “
                      {event.spokenText || "—"}”
                    </li>
                  ))}
                  {voice.interruptions.length === 0 ? (
                    <li className="text-muted-foreground">—</li>
                  ) : null}
                </ul>
              </div>
              <div>
                <p className="text-xs uppercase tracking-wide text-muted-foreground">
                  Wake events ({voice.wakeEvents.length})
                </p>
                <ul className="mt-1 space-y-1 text-xs">
                  {voice.wakeEvents.slice(-4).map((event, index) => (
                    <li key={`${event.reason}-${index}`}>
                      {event.reason}
                      {event.text ? `: “${event.text}”` : ""}
                    </li>
                  ))}
                  {voice.wakeEvents.length === 0 ? (
                    <li className="text-muted-foreground">—</li>
                  ) : null}
                </ul>
              </div>
            </div>
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <div className="flex flex-wrap items-center justify-between gap-2">
              <div>
                <CardTitle className="flex items-center gap-2 text-base">
                  <Radio className="size-4" /> Measurements
                </CardTitle>
                <CardDescription>
                  Live session counters for manual desktop/laptop/phone runs.
                </CardDescription>
              </div>
              <div className="flex gap-1">
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => voice.recordWakeOutcome("false-accept")}
                >
                  + False accept
                </Button>
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => voice.recordWakeOutcome("miss")}
                >
                  + Miss
                </Button>
              </div>
            </div>
          </CardHeader>
          <CardContent>
            <dl className="grid gap-x-4 gap-y-1.5 text-xs sm:grid-cols-2">
              {voiceMetricRows(metrics).map((row) => (
                <div key={row.label} className="flex justify-between gap-2 border-b py-0.5">
                  <dt className="text-muted-foreground">{row.label}</dt>
                  <dd className="max-w-[60%] truncate text-right font-mono" title={row.value}>
                    {row.value}
                  </dd>
                </div>
              ))}
            </dl>
          </CardContent>
        </Card>
      </div>
    </div>
  );
}
