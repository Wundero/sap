/** Browser voice-session wrapper: microphone lifecycle, capture, and public API. */

import { PcmAudioCapture } from "./pcm-capture";
import {
  DEFAULT_VOICE_CONVERSATION_CONFIG,
  DEFAULT_WAKE_QUIET_MS,
  VoiceCore,
  type VoiceConversationConfig,
} from "./voice-core";
import {
  VoiceSessionError,
  type PushToTalkActivation,
  type VoiceMediaDevices,
  type VoiceMetrics,
  type VoiceMode,
  type VoicePcmCapture,
  type VoicePcmFrame,
  type VoiceScheduler,
  type VoiceSessionEventMap,
  type VoiceSessionOptions,
  type VoiceSessionState,
  type VoiceSpeakOptions,
  type VoiceSpeechResult,
  type VoiceVisibility,
  type VoiceWakeOutcome,
} from "./voice-types";

type Listener<K extends keyof VoiceSessionEventMap> = (
  event: VoiceSessionEventMap[K],
) => void;

const DEFAULT_PRE_ROLL_MS = 300;
const DEFAULT_RELEASE_TAIL_MS = 250;
const DEFAULT_MIN_PRESS_MS = 150;
const PAGE_SUSPENDED_MESSAGE =
  "page was suspended; microphone capture is paused until the page is visible again";

const defaultScheduler: VoiceScheduler = {
  now: () => Date.now(),
  setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
  clearTimeout: (handle) =>
    globalThis.clearTimeout(handle as ReturnType<typeof globalThis.setTimeout>),
};

class SupersededOperation extends Error {}

interface OpenedMicrophone {
  stream: MediaStream;
  track: MediaStreamTrack;
  capture: VoicePcmCapture;
}

function pageSuspendedError(): VoiceSessionError {
  return new VoiceSessionError("page-suspended", PAGE_SUSPENDED_MESSAGE);
}

function closedError(): VoiceSessionError {
  return new VoiceSessionError("closed", "voice session is closed", false);
}

function defaultVisibility(): VoiceVisibility {
  const doc = typeof document !== "undefined" ? document : undefined;
  const win = typeof window !== "undefined" ? window : undefined;
  return {
    get hidden() {
      if (doc === undefined) return false;
      return doc.visibilityState === "hidden" || doc.hidden === true;
    },
    subscribe(listener) {
      if (doc === undefined && win === undefined) return () => undefined;
      const onChange = (): void => {
        listener(doc !== undefined && (doc.visibilityState === "hidden" || doc.hidden === true));
      };
      const onFreeze = (): void => listener(true);
      const onPageHide = (): void => listener(true);
      const onPageShow = (): void => listener(false);
      doc?.addEventListener("visibilitychange", onChange);
      doc?.addEventListener("freeze", onFreeze);
      doc?.addEventListener("resume", onChange);
      win?.addEventListener("pagehide", onPageHide);
      win?.addEventListener("pageshow", onPageShow);
      return () => {
        doc?.removeEventListener("visibilitychange", onChange);
        doc?.removeEventListener("freeze", onFreeze);
        doc?.removeEventListener("resume", onChange);
        win?.removeEventListener("pagehide", onPageHide);
        win?.removeEventListener("pageshow", onPageShow);
      };
    },
  };
}

function mapMicrophoneError(error: unknown): VoiceSessionError {
  if (error instanceof VoiceSessionError) return error;
  const name = typeof error === "object" && error !== null && "name" in error
    ? String((error as { name?: unknown }).name ?? "")
    : "";
  if (name === "NotAllowedError" || name === "SecurityError" || name === "PermissionDeniedError") {
    return new VoiceSessionError(
      "permission-denied",
      "microphone permission was denied; allow microphone access and retry",
    );
  }
  if (
    name === "NotFoundError" ||
    name === "DevicesNotFoundError" ||
    name === "OverconstrainedError" ||
    name === "ConstraintNotSatisfiedError"
  ) {
    return new VoiceSessionError(
      "no-microphone",
      "no microphone was found; connect a microphone and retry",
    );
  }
  if (name === "NotReadableError" || name === "TrackStartError") {
    return new VoiceSessionError(
      "microphone-unavailable",
      "microphone is unavailable or in use by another application",
    );
  }
  const message = error instanceof Error ? error.message : String(error);
  return new VoiceSessionError(
    "microphone-unavailable",
    name === "AbortError" ? "microphone access was interrupted" : message,
  );
}

function stopTracks(stream: MediaStream | null, track: MediaStreamTrack | null): void {
  const tracks = new Set<MediaStreamTrack>();
  if (track !== null) tracks.add(track);
  if (stream !== null) {
    const fromStream =
      typeof stream.getTracks === "function"
        ? stream.getTracks()
        : stream.getAudioTracks();
    for (const candidate of fromStream) tracks.add(candidate);
  }
  for (const candidate of tracks) {
    try {
      candidate.stop();
    } catch {
      // Track already stopped.
    }
  }
}

class VoiceSessionImpl {
  private readonly listeners = new Map<
    keyof VoiceSessionEventMap,
    Set<(event: VoiceSessionEventMap[keyof VoiceSessionEventMap]) => void>
  >();
  private readonly scheduler: VoiceScheduler;
  private readonly visibility: VoiceVisibility;
  private visibilityUnsubscribe: (() => void) | null = null;
  private readonly core: VoiceCore;
  private readonly frameMs: number;
  private stream: MediaStream | null = null;
  private track: MediaStreamTrack | null = null;
  private capture: VoicePcmCapture | null = null;
  private attachedDevices: VoiceMediaDevices | null = null;
  private stoppedTrack = false;
  private desiredActive = false;
  private muted = false;
  private suspended = false;
  private closed = false;
  private operationEpoch = 0;
  private pendingStart: Promise<void> | null = null;
  private pendingStartEpoch = 0;
  private pendingUnmute: Promise<void> | null = null;
  private pendingUnmuteEpoch = 0;
  private pendingReacquire: Promise<void> | null = null;
  private pendingReacquireEpoch = 0;

  public constructor(private readonly options: VoiceSessionOptions) {
    this.scheduler = options.scheduler ?? defaultScheduler;
    this.visibility = options.visibility ?? defaultVisibility();
    this.frameMs = options.frameMs ?? 100;
    const conversation: VoiceConversationConfig = {
      speechThreshold:
        options.speechThreshold ?? DEFAULT_VOICE_CONVERSATION_CONFIG.speechThreshold,
      speechStartMs:
        options.speechStartMs ?? DEFAULT_VOICE_CONVERSATION_CONFIG.speechStartMs,
      bargeInConfirmMs:
        options.bargeInConfirmMs ?? DEFAULT_VOICE_CONVERSATION_CONFIG.bargeInConfirmMs,
      silenceMs: options.silenceMs ?? DEFAULT_VOICE_CONVERSATION_CONFIG.silenceMs,
      endOfTurnThreshold:
        options.endOfTurnThreshold ??
        DEFAULT_VOICE_CONVERSATION_CONFIG.endOfTurnThreshold,
      endOfTurnWaitMs:
        options.endOfTurnWaitMs ?? DEFAULT_VOICE_CONVERSATION_CONFIG.endOfTurnWaitMs,
      maxTurnMs: options.maxTurnMs ?? DEFAULT_VOICE_CONVERSATION_CONFIG.maxTurnMs,
      backchannels:
        options.backchannels ?? DEFAULT_VOICE_CONVERSATION_CONFIG.backchannels,
      backchannelMaxMs:
        options.backchannelMaxMs ?? DEFAULT_VOICE_CONVERSATION_CONFIG.backchannelMaxMs,
      echoSuppression:
        options.echoSuppression ?? DEFAULT_VOICE_CONVERSATION_CONFIG.echoSuppression,
      echoSuppressionWindowMs:
        options.echoSuppressionWindowMs ??
        DEFAULT_VOICE_CONVERSATION_CONFIG.echoSuppressionWindowMs,
      echoSimilarityThreshold:
        options.echoSimilarityThreshold ??
        DEFAULT_VOICE_CONVERSATION_CONFIG.echoSimilarityThreshold,
      echoMinWords:
        options.echoMinWords ?? DEFAULT_VOICE_CONVERSATION_CONFIG.echoMinWords,
    };
    this.core = new VoiceCore({
      transcriber: options.transcriber,
      mode: options.mode ?? "push-to-talk",
      activation: options.activation ?? "hold",
      preRollMs: options.preRollMs ?? DEFAULT_PRE_ROLL_MS,
      releaseTailMs: options.releaseTailMs ?? DEFAULT_RELEASE_TAIL_MS,
      minPressMs: options.minPressMs ?? DEFAULT_MIN_PRESS_MS,
      scheduler: this.scheduler,
      conversation,
      wake: {
        phrase: options.wakePhrase ?? null,
        detector: options.wakeDetector ?? null,
        quietMs: options.wakeQuietMs ?? DEFAULT_WAKE_QUIET_MS,
      },
      ...(options.speaker === undefined ? {} : { speaker: options.speaker }),
      ...(options.player === undefined ? {} : { player: options.player }),
      emit: (event, payload) => this.emitEvent(event, payload),
    });
  }

  public getState(): VoiceSessionState {
    const state = this.core.getState();
    return { ...state, listening: this.microphoneListening() };
  }

  public isClosed(): boolean {
    return this.closed;
  }

  private ensureVisibilitySubscribed(): void {
    if (this.visibilityUnsubscribe !== null) return;
    this.visibilityUnsubscribe = this.visibility.subscribe((hidden) => {
      this.onVisibilityChange(hidden);
    });
  }

  private microphoneListening(): boolean {
    return (
      !this.closed &&
      !this.muted &&
      !this.suspended &&
      this.desiredActive &&
      this.track?.readyState === "live" &&
      this.capture !== null
    );
  }

  public get state(): VoiceSessionState["state"] {
    return this.core.getState().state;
  }

  public get mode(): VoiceMode {
    return this.core.getState().mode;
  }

  public get activation(): PushToTalkActivation {
    return this.options.activation ?? "hold";
  }

  public get listening(): boolean {
    return this.microphoneListening();
  }

  public getMetrics(): VoiceMetrics {
    let listenerCount = 0;
    for (const set of this.listeners.values()) listenerCount += set.size;
    const metrics = this.core.getMetrics();
    return {
      ...metrics,
      listenerCount,
      mediaDeviceListenerCount:
        this.attachedDevices?.removeEventListener !== undefined ? 1 : 0,
      microphoneActive: this.microphoneListening(),
      activeTrackCount:
        !this.closed && this.track?.readyState === "live" ? 1 : 0,
    };
  }

  public recordWakeOutcome(outcome: VoiceWakeOutcome): void {
    this.core.recordWakeOutcome(outcome);
  }

  public on<K extends keyof VoiceSessionEventMap>(
    event: K,
    listener: Listener<K>,
  ): () => void {
    let set = this.listeners.get(event);
    if (set === undefined) {
      set = new Set();
      this.listeners.set(event, set);
    }
    const wrapped = listener as (event: VoiceSessionEventMap[keyof VoiceSessionEventMap]) => void;
    set.add(wrapped);
    return () => {
      set.delete(wrapped);
    };
  }

  public async start(): Promise<void> {
    if (this.closed) throw closedError();
    if (this.muted) {
      throw new VoiceSessionError(
        "microphone-unavailable",
        "voice session is muted; call unmute() before start()",
      );
    }
    if (this.pendingStart !== null) {
      if (this.pendingStartEpoch === this.operationEpoch) return this.pendingStart;
      return this.pendingStart.catch(() => undefined).then(() => this.start());
    }
    if (this.pendingUnmute !== null) {
      return this.pendingUnmute.catch(() => undefined).then(() => this.start());
    }
    if (this.pendingReacquire !== null) {
      return this.pendingReacquire.catch(() => undefined).then(() => this.start());
    }
    this.ensureVisibilitySubscribed();
    if (this.desiredActive && this.track?.readyState === "live" && this.capture !== null) {
      const current = this.core.currentState;
      if (
        current === "listening" ||
        current === "user-speaking" ||
        current === "thinking" ||
        current === "agent-speaking"
      ) {
        return;
      }
      if (this.visibility.hidden) {
        this.markPageSuspended();
        return;
      }
      if (this.suspended) {
        this.suspended = false;
        await this.resumeFromSuspend();
        return;
      }
      this.core.beginListening();
      return;
    }
    let tracked: Promise<void>;
    const epoch = ++this.operationEpoch;
    this.pendingStartEpoch = epoch;
    const run = this.startFresh(epoch);
    tracked = run.finally(() => {
      if (this.pendingStart === tracked) {
        this.pendingStart = null;
        this.pendingStartEpoch = 0;
      }
    });
    this.pendingStart = tracked;
    return tracked;
  }

  public async stop(): Promise<void> {
    if (this.closed) return;
    this.operationEpoch += 1;
    this.desiredActive = false;
    this.muted = false;
    this.suspended = false;
    this.core.setIdle();
    await this.stopCurrentMicrophone();
  }

  public async mute(): Promise<void> {
    if (this.closed || this.muted) return;
    this.operationEpoch += 1;
    this.muted = true;
    this.suspended = false;
    this.core.setMuted();
    const capture = this.releaseCurrentTracks();
    if (capture !== null) {
      await callCapture(capture, "stop");
    }
  }

  public async unmute(): Promise<void> {
    if (this.closed) throw closedError();
    if (!this.muted) return;
    if (this.pendingUnmute !== null) {
      if (this.pendingUnmuteEpoch === this.operationEpoch) return this.pendingUnmute;
      return this.pendingUnmute.catch(() => undefined).then(() => this.unmute());
    }
    let tracked: Promise<void>;
    const epoch = ++this.operationEpoch;
    this.pendingUnmuteEpoch = epoch;
    const run = (async () => {
      if (this.pendingStart !== null) {
        await this.pendingStart.catch(() => undefined);
      }
      if (this.pendingReacquire !== null) {
        await this.pendingReacquire.catch(() => undefined);
      }
      await this.unmuteFresh(epoch);
    })();
    tracked = run.finally(() => {
      if (this.pendingUnmute === tracked) {
        this.pendingUnmute = null;
        this.pendingUnmuteEpoch = 0;
      }
    });
    this.pendingUnmute = tracked;
    return tracked;
  }

  public async recover(): Promise<void> {
    if (this.closed) throw closedError();
    this.ensureVisibilitySubscribed();
    if (this.muted) {
      await this.unmute();
      return;
    }
    if (this.pendingStart !== null) {
      if (this.pendingStartEpoch === this.operationEpoch) return this.pendingStart;
      return this.pendingStart.catch(() => undefined).then(() => this.recover());
    }
    if (this.pendingUnmute !== null) {
      if (this.pendingUnmuteEpoch === this.operationEpoch) return this.pendingUnmute;
      return this.pendingUnmute.catch(() => undefined).then(() => this.recover());
    }
    if (this.pendingReacquire !== null) {
      if (this.pendingReacquireEpoch === this.operationEpoch) return this.pendingReacquire;
      return this.pendingReacquire.catch(() => undefined).then(() => this.recover());
    }
    if (!this.desiredActive) {
      await this.start();
      return;
    }
    if (this.visibility.hidden) {
      this.markPageSuspended();
      return;
    }
    if (this.track?.readyState === "live" && this.capture !== null) {
      if (this.suspended) {
        this.suspended = false;
        await this.resumeFromSuspend();
        return;
      }
      this.core.resumeListening();
      return;
    }
    await this.reacquire();
  }

  public setMode(mode: VoiceMode): void {
    this.core.setMode(mode);
  }

  public pressPushToTalk(): boolean {
    return this.core.pressPushToTalk();
  }

  public releasePushToTalk(): void {
    this.core.releasePushToTalk();
  }

  public togglePushToTalk(): boolean {
    return this.core.togglePushToTalk();
  }

  public cancel(): void {
    this.core.cancel();
  }

  public speak(
    text: string | AsyncIterable<string>,
    options: VoiceSpeakOptions = {},
  ): Promise<VoiceSpeechResult> {
    return this.core.speak(text, options);
  }

  public async close(): Promise<void> {
    if (this.closed) return;
    this.operationEpoch += 1;
    this.desiredActive = false;
    this.muted = false;
    this.suspended = false;
    this.visibilityUnsubscribe?.();
    this.visibilityUnsubscribe = null;
    if (this.attachedDevices?.removeEventListener !== undefined) {
      this.attachedDevices.removeEventListener("devicechange", this.onDeviceChange);
    }
    this.attachedDevices = null;
    const capture = this.capture;
    this.capture = null;
    const coreClosing = this.core.close();
    this.closed = true;
    this.releaseCurrentTracks();
    if (capture !== null) {
      await callCapture(capture, "stop");
    }
    await coreClosing;
    this.listeners.clear();
    try {
      await this.options.transcriber.close?.();
    } catch {
      // Best-effort adapter teardown.
    }
  }

  private async startFresh(epoch: number): Promise<void> {
    this.desiredActive = true;
    try {
      await this.stopCurrentMicrophone();
      if (!this.canCommit(epoch)) throw new SupersededOperation();
      if (this.visibility.hidden) {
        this.markPageSuspended();
        return;
      }
      const opened = await this.openMicrophone(epoch);
      if (!this.canCommit(epoch) || this.visibility.hidden) {
        await this.discardOpened(opened);
        if (this.closed) throw closedError();
        if (this.visibility.hidden) this.markPageSuspended();
        return;
      }
      this.commitMicrophone(opened);
      this.suspended = false;
      this.core.beginListening();
    } catch (error) {
      if (error instanceof SupersededOperation) {
        if (this.closed) throw closedError();
        return;
      }
      if (this.closed) throw closedError();
      if (epoch !== this.operationEpoch) return;
      await this.stopCurrentMicrophone();
      this.desiredActive = false;
      const failure = mapMicrophoneError(error);
      this.core.setError(failure);
      throw failure;
    }
  }

  private async unmuteFresh(epoch: number): Promise<void> {
    this.muted = false;
    try {
      this.ensureVisibilitySubscribed();
      if (!this.desiredActive) {
        this.core.setIdle();
        return;
      }
      await this.stopCurrentMicrophone();
      if (!this.canCommit(epoch)) throw new SupersededOperation();
      if (this.visibility.hidden) {
        this.markPageSuspended();
        return;
      }
      const opened = await this.openMicrophone(epoch);
      if (!this.canCommit(epoch) || this.visibility.hidden) {
        await this.discardOpened(opened);
        if (this.closed) throw closedError();
        if (this.visibility.hidden) this.markPageSuspended();
        return;
      }
      this.commitMicrophone(opened);
      this.suspended = false;
      this.core.resumeListening();
    } catch (error) {
      if (error instanceof SupersededOperation) {
        if (this.closed) throw closedError();
        return;
      }
      if (this.closed) throw closedError();
      if (epoch !== this.operationEpoch) return;
      await this.stopCurrentMicrophone();
      this.muted = true;
      const failure = mapMicrophoneError(error);
      this.core.setError(failure);
      throw failure;
    }
  }

  private async reacquireFresh(epoch: number): Promise<void> {
    try {
      if (!this.desiredActive || this.muted) return;
      if (this.visibility.hidden) {
        this.markPageSuspended();
        return;
      }
      await this.stopCurrentMicrophone();
      if (!this.canCommit(epoch)) throw new SupersededOperation();
      if (this.visibility.hidden) {
        this.markPageSuspended();
        return;
      }
      const opened = await this.openMicrophone(epoch);
      if (!this.canCommit(epoch) || this.visibility.hidden) {
        await this.discardOpened(opened);
        if (this.closed) throw closedError();
        if (this.visibility.hidden) this.markPageSuspended();
        return;
      }
      this.commitMicrophone(opened);
      this.suspended = false;
      this.core.resumeListening();
    } catch (error) {
      if (error instanceof SupersededOperation) {
        if (this.closed) throw closedError();
        return;
      }
      if (this.closed) throw closedError();
      if (epoch !== this.operationEpoch) return;
      await this.stopCurrentMicrophone();
      const failure = mapMicrophoneError(error);
      this.core.setError(failure);
      throw failure;
    }
  }

  private reacquire(): Promise<void> {
    if (this.closed) return Promise.reject(closedError());
    if (this.pendingReacquire !== null) {
      if (this.pendingReacquireEpoch === this.operationEpoch) return this.pendingReacquire;
      return this.pendingReacquire
        .catch(() => undefined)
        .then(() => this.reacquire());
    }
    let tracked: Promise<void>;
    const epoch = ++this.operationEpoch;
    this.pendingReacquireEpoch = epoch;
    const run = (async () => {
      if (this.pendingStart !== null) {
        await this.pendingStart.catch(() => undefined);
      }
      await this.reacquireFresh(epoch);
    })();
    tracked = run.finally(() => {
      if (this.pendingReacquire === tracked) {
        this.pendingReacquire = null;
        this.pendingReacquireEpoch = 0;
      }
    });
    this.pendingReacquire = tracked;
    return tracked;
  }

  private canCommit(epoch: number): boolean {
    return (
      epoch === this.operationEpoch &&
      !this.closed &&
      !this.muted &&
      this.desiredActive
    );
  }

  private async acquireStream(): Promise<{
    stream: MediaStream;
    track: MediaStreamTrack;
  }> {
    const devices = this.resolveDevices();
    if (devices === undefined || typeof devices.getUserMedia !== "function") {
      throw new VoiceSessionError(
        "microphone-unsupported",
        "microphone capture is not supported in this browser",
      );
    }
    if (this.attachedDevices !== devices && devices.addEventListener !== undefined) {
      if (this.attachedDevices?.removeEventListener !== undefined) {
        this.attachedDevices.removeEventListener("devicechange", this.onDeviceChange);
      }
      devices.addEventListener("devicechange", this.onDeviceChange);
      this.attachedDevices = devices;
    }
    let stream: MediaStream;
    try {
      stream = await devices.getUserMedia({
        video: false,
        audio: {
          echoCancellation: true,
          noiseSuppression: true,
          autoGainControl: true,
        },
      });
    } catch (error) {
      throw mapMicrophoneError(error);
    }
    if (this.closed) {
      stopTracks(stream, null);
      throw new VoiceSessionError("closed", "voice session is closed", false);
    }
    const tracks =
      typeof stream.getAudioTracks === "function"
        ? stream.getAudioTracks()
        : stream.getTracks().filter((candidate) => candidate.kind === "audio");
    const track = tracks[0];
    if (track === undefined) {
      stopTracks(stream, null);
      throw new VoiceSessionError(
        "no-microphone",
        "no microphone audio track was returned",
      );
    }
    return { stream, track };
  }

  private async openMicrophone(epoch: number): Promise<OpenedMicrophone> {
    const { stream, track } = await this.acquireStream();
    let capture: VoicePcmCapture | null = null;
    try {
      if (!this.canCommit(epoch)) throw new SupersededOperation();
      capture = await this.startCaptureFor(stream);
      if (!this.canCommit(epoch)) throw new SupersededOperation();
      return { stream, track, capture };
    } catch (error) {
      if (capture !== null) await callCapture(capture, "stop");
      stopTracks(stream, track);
      if (error instanceof SupersededOperation) throw error;
      throw mapMicrophoneError(error);
    }
  }

  private async startCaptureFor(stream: MediaStream): Promise<VoicePcmCapture> {
    const factory =
      this.options.createCapture ??
      ((source: MediaStream, onFrame: (frame: VoicePcmFrame) => void) =>
        new PcmAudioCapture(source, onFrame, { frameMs: this.frameMs }));
    let capture: VoicePcmCapture | null = null;
    const onFrame = (frame: VoicePcmFrame): void => {
      if (capture !== null && this.capture === capture) {
        this.core.pushFrame(frame);
      }
    };
    const created = factory(stream, onFrame);
    capture = created;
    try {
      await created.start();
    } catch (error) {
      await callCapture(created, "stop");
      throw mapMicrophoneError(error);
    }
    return created;
  }

  private commitMicrophone(opened: OpenedMicrophone): void {
    this.stream = opened.stream;
    this.track = opened.track;
    this.capture = opened.capture;
    opened.track.addEventListener?.("ended", this.onTrackEnded);
  }

  private async discardOpened(opened: OpenedMicrophone): Promise<void> {
    opened.track.removeEventListener?.("ended", this.onTrackEnded);
    stopTracks(opened.stream, opened.track);
    await callCapture(opened.capture, "stop");
  }

  private async stopCurrentMicrophone(): Promise<void> {
    const capture = this.releaseCurrentTracks();
    if (capture !== null) {
      await callCapture(capture, "stop");
    }
  }

  private releaseCurrentTracks(): VoicePcmCapture | null {
    const capture = this.capture;
    this.capture = null;
    const track = this.track;
    this.track = null;
    const stream = this.stream;
    this.stream = null;
    if (track !== null) track.removeEventListener?.("ended", this.onTrackEnded);
    this.stoppedTrack = true;
    try {
      stopTracks(stream, track);
    } finally {
      this.stoppedTrack = false;
    }
    return capture;
  }

  private markPageSuspended(): void {
    this.suspended = true;
    if (!this.desiredActive || this.muted) return;
    this.core.setError(pageSuspendedError());
    if (this.capture !== null) {
      void callCapture(this.capture, "pause");
    }
  }

  private readonly onTrackEnded = (): void => {
    if (this.closed || this.muted || this.stoppedTrack) return;
    const capture = this.releaseCurrentTracks();
    if (capture !== null) {
      void callCapture(capture, "stop");
    }
    this.core.setError(
      new VoiceSessionError(
        "device-unplugged",
        "microphone was unplugged; reconnect a microphone to continue",
      ),
    );
  };

  private readonly onDeviceChange = (): void => {
    if (this.closed || this.muted || this.suspended || !this.desiredActive) return;
    if (
      this.pendingStart !== null ||
      this.pendingUnmute !== null ||
      this.pendingReacquire !== null
    ) {
      return;
    }
    if (this.track?.readyState === "live" && this.track.muted !== true && this.capture !== null) {
      return;
    }
    void this.reacquire().catch(() => {
      // reacquire already surfaced the error through the session.
    });
  };

  private onVisibilityChange(hidden: boolean): void {
    if (this.closed) return;
    if (hidden) {
      if (!this.desiredActive) return;
      this.operationEpoch += 1;
      this.suspended = true;
      if (this.muted) return;
      this.core.setError(pageSuspendedError());
      if (this.capture !== null) {
        void callCapture(this.capture, "pause");
      }
      return;
    }
    if (!this.suspended) return;
    this.suspended = false;
    if (!this.desiredActive || this.muted) return;
    this.operationEpoch += 1;
    void this.resumeFromSuspend();
  }

  private async resumeFromSuspend(): Promise<void> {
    while (
      (this.pendingStart !== null ||
        this.pendingUnmute !== null ||
        this.pendingReacquire !== null) &&
      !this.closed
    ) {
      const pending =
        this.pendingStart ?? this.pendingUnmute ?? this.pendingReacquire;
      if (pending === null) break;
      await pending.catch(() => undefined);
    }
    if (
      this.closed ||
      this.muted ||
      !this.desiredActive ||
      this.visibility.hidden
    ) {
      return;
    }
    if (this.track?.readyState === "live" && this.capture !== null) {
      const epoch = ++this.operationEpoch;
      const capture = this.capture;
      await callCapture(capture, "resume");
      if (
        epoch !== this.operationEpoch ||
        this.closed ||
        this.muted ||
        !this.desiredActive ||
        this.visibility.hidden
      ) {
        return;
      }
      this.suspended = false;
      this.core.resumeListening();
      return;
    }
    await this.reacquire().catch(() => undefined);
  }

  private resolveDevices(): VoiceMediaDevices | undefined {
    const configured = this.options.mediaDevices;
    if (typeof configured === "function") return configured();
    if (configured !== undefined) return configured;
    if (typeof navigator === "undefined") return undefined;
    return navigator.mediaDevices as VoiceMediaDevices | undefined;
  }

  private emitEvent<K extends keyof VoiceSessionEventMap>(
    event: K,
    payload: VoiceSessionEventMap[K],
  ): void {
    const listeners = this.listeners.get(event);
    if (listeners === undefined) return;
    for (const listener of listeners) {
      listener(payload);
    }
  }
}

async function callCapture(
  capture: VoicePcmCapture,
  method: "stop" | "pause" | "resume",
): Promise<void> {
  const fn = capture[method];
  if (typeof fn !== "function") return;
  try {
    await fn.call(capture);
  } catch {
    // Capture teardown/suspension is best-effort.
  }
}

export type VoiceSession = VoiceSessionImpl;

/** Create a browser voice session. Microphone permission is requested on start(). */
export function createVoiceSession(options: VoiceSessionOptions): VoiceSessionImpl {
  return new VoiceSessionImpl(options);
}
