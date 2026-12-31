import { useCallback, useEffect, useRef, useState } from "react";
import {
  createVoiceSession,
  type VoiceBackchannelEvent,
  type VoiceInterruptedEvent,
  type VoiceMetrics,
  type VoiceMode,
  type VoiceSession,
  type VoiceSessionError,
  type VoiceSessionEventMap,
  type VoiceSessionOptions,
  type VoiceSessionState,
  type VoiceSpeakOptions,
  type VoiceSpeechResult,
  type VoiceTranscriptEvent,
  type VoiceTurnEvent,
  type VoiceWakeEvent,
  type VoiceWakeOutcome,
  type VoiceWakeStatus,
} from "@sam-audio/client-sdk";

export interface VoiceSessionHandlers {
  onStateChange?: (event: VoiceSessionEventMap["state-change"]) => void;
  onTranscript?: (event: VoiceTranscriptEvent) => void;
  onTurn?: (event: VoiceTurnEvent) => void;
  onInterrupted?: (event: VoiceInterruptedEvent) => void;
  onBackchannel?: (event: VoiceBackchannelEvent) => void;
  onWake?: (event: VoiceWakeEvent) => void;
  onError?: (error: VoiceSessionError) => void;
}

function isVoiceSession(value: unknown): value is VoiceSession {
  return (
    typeof value === "object" &&
    value !== null &&
    "on" in value &&
    "getState" in value &&
    "getMetrics" in value
  );
}

/** Subscribe to voice-session events with stable handler refs; unsubscribes on unmount. */
export function useVoiceEvents(
  session: VoiceSession | null,
  handlers: VoiceSessionHandlers,
): void {
  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;
  useEffect(() => {
    if (session === null) return;
    const offs = [
      session.on("state-change", (event) => handlersRef.current.onStateChange?.(event)),
      session.on("transcript", (event) => handlersRef.current.onTranscript?.(event)),
      session.on("turn", (event) => handlersRef.current.onTurn?.(event)),
      session.on("interrupted", (event) => handlersRef.current.onInterrupted?.(event)),
      session.on("backchannel", (event) => handlersRef.current.onBackchannel?.(event)),
      session.on("wake", (event) => handlersRef.current.onWake?.(event)),
      session.on("error", (error) => handlersRef.current.onError?.(error)),
    ];
    return () => {
      for (const off of offs) off();
    };
  }, [session]);
}

/** Latest session state snapshot, updated on state/transcript/wake/interrupt events. SSR-safe. */
export function useVoiceSessionState(
  session: VoiceSession | null,
): VoiceSessionState | null {
  const [state, setState] = useState<VoiceSessionState | null>(() =>
    session?.getState() ?? null,
  );
  useEffect(() => {
    if (session === null) {
      setState(null);
      return;
    }
    const sync = () => setState(session.getState());
    sync();
    const offs = [
      session.on("state-change", sync),
      session.on("transcript", sync),
      session.on("turn", sync),
      session.on("interrupted", sync),
      session.on("wake", sync),
      session.on("error", sync),
    ];
    return () => {
      for (const off of offs) off();
    };
  }, [session]);
  return state;
}

export interface UseVoiceTranscriptResult {
  event: VoiceTranscriptEvent | null;
  text: string;
  final: boolean;
}

/** Latest transcript event (live or final). SSR-safe. */
export function useVoiceTranscript(
  session: VoiceSession | null,
): UseVoiceTranscriptResult {
  const [event, setEvent] = useState<VoiceTranscriptEvent | null>(null);
  useEffect(() => {
    setEvent(null);
    if (session === null) return;
    return session.on("transcript", setEvent);
  }, [session]);
  return { event, text: event?.text ?? "", final: event?.final ?? false };
}

function useVoiceEventHistory<K extends "turn" | "interrupted" | "backchannel" | "wake">(
  session: VoiceSession | null,
  event: K,
  limit: number,
): VoiceSessionEventMap[K][] {
  const [events, setEvents] = useState<VoiceSessionEventMap[K][]>([]);
  useEffect(() => {
    setEvents([]);
    if (session === null) return;
    const max = Math.max(1, limit);
    return session.on(event, (payload) => {
      setEvents((previous) => [...previous, payload].slice(-max));
    });
  }, [session, event, limit]);
  return events;
}

export interface UseVoiceTurnsResult {
  turns: VoiceTurnEvent[];
  latest: VoiceTurnEvent | null;
}

/** Bounded completed-turn history (and optional callback). SSR-safe. */
export function useVoiceTurns(
  session: VoiceSession | null,
  options: { limit?: number; onTurn?: (event: VoiceTurnEvent) => void } = {},
): UseVoiceTurnsResult {
  const turns = useVoiceEventHistory(session, "turn", options.limit ?? 20);
  const onTurnRef = useRef(options.onTurn);
  onTurnRef.current = options.onTurn;
  useEffect(() => {
    if (session === null) return;
    return session.on("turn", (event) => onTurnRef.current?.(event));
  }, [session]);
  return { turns, latest: turns.at(-1) ?? null };
}

export interface UseVoiceInterruptionsResult {
  interruptions: VoiceInterruptedEvent[];
  latest: VoiceInterruptedEvent | null;
}

/** Bounded interruption history with heard/spoken text. SSR-safe. */
export function useVoiceInterruptions(
  session: VoiceSession | null,
  limit = 20,
): UseVoiceInterruptionsResult {
  const interruptions = useVoiceEventHistory(session, "interrupted", limit);
  return { interruptions, latest: interruptions.at(-1) ?? null };
}

export interface UseVoiceBackchannelsResult {
  backchannels: VoiceBackchannelEvent[];
  latest: VoiceBackchannelEvent | null;
}

/** Bounded short-reply/backchannel history. SSR-safe. */
export function useVoiceBackchannels(
  session: VoiceSession | null,
  limit = 20,
): UseVoiceBackchannelsResult {
  const backchannels = useVoiceEventHistory(session, "backchannel", limit);
  return { backchannels, latest: backchannels.at(-1) ?? null };
}

export interface UseVoiceWakeResult {
  wake: VoiceWakeStatus | null;
  events: VoiceWakeEvent[];
  latest: VoiceWakeEvent | null;
}

/** Always-on wake status and bounded wake event history. SSR-safe. */
export function useVoiceWake(
  session: VoiceSession | null,
  limit = 20,
): UseVoiceWakeResult {
  const [wake, setWake] = useState<VoiceWakeStatus | null>(
    () => session?.getState().wake ?? null,
  );
  const events = useVoiceEventHistory(session, "wake", limit);
  useEffect(() => {
    if (session === null) {
      setWake(null);
      return;
    }
    const sync = () => setWake(session.getState().wake);
    sync();
    const offState = session.on("state-change", sync);
    const offWake = session.on("wake", sync);
    return () => {
      offState();
      offWake();
    };
  }, [session]);
  return { wake, events, latest: events.at(-1) ?? null };
}

export interface UseVoiceMetricsResult {
  metrics: VoiceMetrics | null;
  refresh(): void;
}

/**
 * Poll the session's measurement counters/snapshot (timers, buffers, wake and
 * latency counters) while mounted. SSR renders the initial snapshot.
 */
export function useVoiceMetrics(
  session: VoiceSession | null,
  intervalMs = 500,
): UseVoiceMetricsResult {
  const [metrics, setMetrics] = useState<VoiceMetrics | null>(
    () => session?.getMetrics() ?? null,
  );
  const refresh = useCallback(() => {
    if (session !== null) setMetrics(session.getMetrics());
  }, [session]);
  useEffect(() => {
    if (session === null) {
      setMetrics(null);
      return;
    }
    const sync = () => setMetrics(session.getMetrics());
    sync();
    const offs = [
      session.on("state-change", sync),
      session.on("turn", sync),
      session.on("interrupted", sync),
      session.on("wake", sync),
    ];
    const timer =
      intervalMs > 0 ? globalThis.setInterval(sync, intervalMs) : null;
    return () => {
      for (const off of offs) off();
      if (timer !== null) globalThis.clearInterval(timer);
    };
  }, [session, intervalMs]);
  return { metrics, refresh };
}

export interface UseVoiceSessionSettings {
  /** Start the microphone/session on mount (client only). Default false. */
  autoStart?: boolean;
  historyLimit?: number;
  metricsIntervalMs?: number;
}

export interface UseVoiceSessionResult {
  session: VoiceSession;
  state: VoiceSessionState;
  listening: boolean;
  wake: VoiceWakeStatus;
  transcript: VoiceTranscriptEvent | null;
  turns: VoiceTurnEvent[];
  interruptions: VoiceInterruptedEvent[];
  backchannels: VoiceBackchannelEvent[];
  wakeEvents: VoiceWakeEvent[];
  metrics: VoiceMetrics;
  error: VoiceSessionError | null;
  start(): Promise<void>;
  stop(): Promise<void>;
  mute(): Promise<void>;
  unmute(): Promise<void>;
  recover(): Promise<void>;
  cancel(): void;
  setMode(mode: VoiceMode): void;
  speak(
    text: string | AsyncIterable<string>,
    options?: VoiceSpeakOptions,
  ): Promise<VoiceSpeechResult>;
  pressPushToTalk(): boolean;
  releasePushToTalk(): void;
  togglePushToTalk(): boolean;
  recordWakeOutcome(outcome: VoiceWakeOutcome): void;
  refreshMetrics(): void;
}

/**
 * Own or bind a voice session with state, transcript, turn, interruption,
 * backchannel, wake and metrics hooks. Owned sessions request no microphone
 * permission until `start()` (or `autoStart`) and are closed on unmount.
 * Passing a `VoiceSession` instance binds to it without closing it.
 *
 * Options passed with an inline object are captured once on mount; change
 * modes with `setMode()` or pass a stable session instance to reconfigure.
 */
export function useVoiceSession(
  input: VoiceSessionOptions | VoiceSession,
  handlers: VoiceSessionHandlers = {},
  settings: UseVoiceSessionSettings = {},
): UseVoiceSessionResult {
  const external = isVoiceSession(input);
  const inputRef = useRef(input);
  const [ownedSession, setOwnedSession] = useState<VoiceSession | null>(() =>
    external ? null : createVoiceSession(input),
  );
  const session = external ? input : (ownedSession as VoiceSession);
  const historyLimit = settings.historyLimit ?? 20;

  useVoiceEvents(session, handlers);
  const state = useVoiceSessionState(session) ?? session.getState();
  const transcriptState = useVoiceTranscript(session);
  const turnsState = useVoiceTurns(session, { limit: historyLimit });
  const interruptionsState = useVoiceInterruptions(session, historyLimit);
  const backchannelsState = useVoiceBackchannels(session, historyLimit);
  const wakeState = useVoiceWake(session, historyLimit);
  const metricsState = useVoiceMetrics(session, settings.metricsIntervalMs ?? 500);

  useEffect(() => {
    if (external) return;
    if (session.isClosed()) {
      // StrictMode replays effects setup->cleanup->setup with the same render;
      // replace a session closed by the simulated unmount.
      setOwnedSession(
        createVoiceSession(inputRef.current as VoiceSessionOptions),
      );
      return;
    }
    return () => {
      void session.close();
    };
  }, [external, session]);

  const handlersRef = useRef(handlers);
  handlersRef.current = handlers;
  useEffect(() => {
    if (!settings.autoStart || session.isClosed()) return;
    let cancelled = false;
    void session.start().catch((error: unknown) => {
      if (cancelled) return;
      const failure =
        error instanceof Error ? (error as VoiceSessionError) : null;
      if (failure !== null) handlersRef.current.onError?.(failure);
    });
    return () => {
      cancelled = true;
    };
  }, [session, settings.autoStart]);

  const start = useCallback(() => session.start(), [session]);
  const stop = useCallback(() => session.stop(), [session]);
  const mute = useCallback(() => session.mute(), [session]);
  const unmute = useCallback(() => session.unmute(), [session]);
  const recover = useCallback(() => session.recover(), [session]);
  const cancel = useCallback(() => session.cancel(), [session]);
  const setMode = useCallback((mode: VoiceMode) => session.setMode(mode), [session]);
  const speak = useCallback(
    (text: string | AsyncIterable<string>, options?: VoiceSpeakOptions) =>
      session.speak(text, options),
    [session],
  );
  const pressPushToTalk = useCallback(() => session.pressPushToTalk(), [session]);
  const releasePushToTalk = useCallback(() => session.releasePushToTalk(), [session]);
  const togglePushToTalk = useCallback(() => session.togglePushToTalk(), [session]);
  const recordWakeOutcome = useCallback(
    (outcome: VoiceWakeOutcome) => session.recordWakeOutcome(outcome),
    [session],
  );

  return {
    session,
    state,
    listening: state.listening,
    wake: wakeState.wake ?? state.wake,
    transcript: transcriptState.event,
    turns: turnsState.turns,
    interruptions: interruptionsState.interruptions,
    backchannels: backchannelsState.backchannels,
    wakeEvents: wakeState.events,
    metrics: metricsState.metrics ?? session.getMetrics(),
    error: state.error,
    start,
    stop,
    mute,
    unmute,
    recover,
    cancel,
    setMode,
    speak,
    pressPushToTalk,
    releasePushToTalk,
    togglePushToTalk,
    recordWakeOutcome,
    refreshMetrics: metricsState.refresh,
  };
}
