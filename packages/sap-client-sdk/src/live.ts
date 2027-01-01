/** High-level live recording controller: capture, local drafts, fallback, finalize. */

import type { ReliableAudioRecorder as ReliableAudioRecorderType } from "./index";
import {
  LocalTranscriptionSession,
  type LocalPcmFrame,
  type LocalProviderOptions,
  type LocalTranscriptUpdate,
} from "./local";
import { PcmAudioCapture } from "./pcm-capture";
import type {
  ClientDraft,
  RecordingsClient,
  RecordingSnapshot,
  TrackRelationship,
  TranscribePolicy,
} from "./recordings";
import type { AudioCodec } from "./types";
import {
  applyCorrection,
  isCorrectionEvent,
  isTranscript,
  type CorrectionEvent,
  type Transcript,
} from "./transcript";

export type LocalTranscriptionMode = "disabled" | "local" | "fallback";

export interface LiveRecordingOptions {
  title?: string;
  destination?: string;
  mediaType?: string;
  policy?: TranscribePolicy;
  draftMode?: "server" | "client";
  trackRelationships?: TrackRelationship[];
  codec?: AudioCodec;
  channels?: number;
  timesliceMs?: number;
  localTranscription?: LocalProviderOptions | false;
  /** PCM frame duration supplied to local transcription. Default 100 ms. */
  localFrameMs?: number;
  /** Fall back to server live transcription if local processing lags this long. */
  maxLocalLagMs?: number;
  onEvent?: (event: Record<string, unknown>) => void;
}

export interface LiveRecordingState {
  status: "idle" | "recording" | "stopping" | "done" | "error";
  localTranscription: LocalTranscriptionMode;
  recordingId: string | null;
  snapshot: RecordingSnapshot | null;
  lastEvent: Record<string, unknown> | null;
  /** Server transcript with durable rolling corrections applied. */
  transcript: Transcript | null;
  error: string | null;
}

export class LiveRecordingController {
  private readonly listeners = new Set<(state: LiveRecordingState) => void>();
  private state: LiveRecordingState = {
    status: "idle",
    localTranscription: "disabled",
    recordingId: null,
    snapshot: null,
    lastEvent: null,
    transcript: null,
    error: null,
  };
  private corrections = new Map<string, CorrectionEvent>();
  private recorder: ReliableAudioRecorderType | null = null;
  private stream: MediaStream | null = null;
  private ownsStream = false;
  private pcmCapture: PcmAudioCapture | null = null;
  private localSession: LocalTranscriptionSession | null = null;
  private localMode: LocalTranscriptionMode = "disabled";
  private frameQueue: LocalPcmFrame[] = [];
  private pumping = false;
  private oldestFrameAt: number | null = null;
  private lagTimer: ReturnType<typeof setInterval> | null = null;
  private draftTimer: ReturnType<typeof setTimeout> | null = null;
  private pendingDrafts = new Map<string, ClientDraft>();
  private pendingServerTranscription = false;
  private highestAcked = -1;
  private synced = false;
  private stopping = false;

  public constructor(
    private readonly client: RecordingsClient,
    private readonly options: LiveRecordingOptions = {},
  ) {}

  public get recordingId(): string | null {
    return this.state.recordingId;
  }

  public getState(): LiveRecordingState {
    return this.state;
  }

  public subscribe(listener: (state: LiveRecordingState) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  public async start(): Promise<void> {
    if (this.state.status === "recording") return;
    const localRequested =
      this.options.localTranscription !== undefined &&
      this.options.localTranscription !== false;
    const draftMode =
      this.options.draftMode ?? (localRequested ? "client" : "server");
    if (localRequested && draftMode === "server") {
      throw new Error("local transcription requires draft_mode 'client'");
    }
    const recording = await this.client.create({
      source: "live",
      title: this.options.title,
      destination: this.options.destination,
      media_type: this.options.mediaType,
      policy: this.options.policy,
      draft_mode: draftMode,
      track_relationships: this.options.trackRelationships,
    });
    this.update({
      recordingId: recording.id,
      snapshot: recording,
      status: "recording",
      localTranscription: localRequested ? "local" : "disabled",
      error: null,
      lastEvent: null,
      transcript: null,
    });
    this.corrections = new Map();
    this.localMode = localRequested ? "local" : "disabled";

    try {
      if (localRequested) {
        this.stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        this.ownsStream = true;
        this.localSession = new LocalTranscriptionSession(
          this.options.localTranscription as LocalProviderOptions,
          (update) => this.submitLocalDraft(update),
        );
        this.pcmCapture = new PcmAudioCapture(
          this.stream,
          (frame) => this.enqueueFrame(frame),
          {
            frameMs: this.options.localFrameMs ?? 100,
          },
        );
      }

      const token = (await this.client.sdkTransport.config.credentials?.getAccessToken?.()) ?? "";
      const { ReliableAudioRecorder } = await import("./index");
      const recorder = new ReliableAudioRecorder({
        sessionId: recording.id,
        accessToken: token,
        refreshToken: "",
        primaryUrl: this.client.sdkTransport.webSocketBaseUrl,
        fallbackUrl: this.client.sdkTransport.baseUrl,
        codec: this.options.codec,
        channels: this.options.channels,
        timesliceMs: this.options.timesliceMs,
        mediaStream: this.stream ?? undefined,
        transport: this.client.sdkTransport,
        onChunkAcked: (sequence, channel) => this.onAck(sequence, channel ?? 0),
        onSyncComplete: () => {
          this.synced = true;
        },
        onEvent: (event) => this.onServerEvent(event),
        onError: (error) => this.update({ error: error.message }),
      });
      this.recorder = recorder;
      await recorder.start();
      if (this.pcmCapture !== null) {
        try {
          await this.pcmCapture.start();
        } catch (error) {
          await this.fallbackToServer(
            error instanceof Error ? error.message : String(error),
          );
        }
      }
      const maxLagMs = this.options.maxLocalLagMs ?? 5000;
      if (this.localMode === "local") {
        this.lagTimer = setInterval(() => {
          if (this.localMode !== "local") return;
          if (this.oldestFrameAt !== null && Date.now() - this.oldestFrameAt > maxLagMs) {
            void this.fallbackToServer("local transcription fell behind");
          }
        }, Math.min(250, Math.max(50, Math.floor(maxLagMs / 4))));
      }
    } catch (error) {
      this.clearTimers();
      const pcm = this.pcmCapture;
      this.pcmCapture = null;
      await pcm?.stop().catch(() => undefined);
      await this.localSession?.close().catch(() => undefined);
      this.localSession = null;
      const recorder = this.recorder;
      this.recorder = null;
      if (recorder !== null) {
        try {
          await recorder.stop();
        } catch {
          // Best-effort teardown after a failed start.
        }
        recorder.destroy();
      }
      this.stopOwnedStream();
      this.localMode = "disabled";
      try {
        await this.client.delete(recording.id);
      } catch {
        // The recording may not have been persisted; retain the original failure.
      }
      const message = error instanceof Error ? error.message : String(error);
      this.update({
        status: "error",
        recordingId: null,
        snapshot: null,
        error: message,
      });
      throw error;
    }
  }

  public async stop(): Promise<RecordingSnapshot> {
    if (this.state.status !== "recording" && this.state.status !== "error") {
      if (this.state.snapshot !== null) return this.state.snapshot;
      throw new Error("live recording has not started");
    }
    if (this.stopping) throw new Error("live recording is already stopping");
    this.stopping = true;
    this.update({ status: "stopping", error: null });
    this.clearTimers();
    const pcm = this.pcmCapture;
    this.pcmCapture = null;
    await pcm?.stop().catch(() => undefined);
    this.frameQueue = [];
    this.oldestFrameAt = null;
    // Flush the trailing local window before delivery drains so final drafts
    // can still be sent as remaining chunk acknowledgements arrive.
    await this.localSession?.close().catch(() => undefined);
    try {
      await this.recorder?.stop();
      if (!this.synced) {
        throw new Error(
          "live audio did not fully sync; local durable data was preserved for resume",
        );
      }
      const recordingId = this.state.recordingId;
      if (recordingId === null) throw new Error("recording id missing");
      await this.client.finalize(recordingId);
      const snapshot = await this.client.get(recordingId);
      this.update({ status: "done", snapshot });
      return snapshot;
    } catch (error) {
      this.update({
        status: "error",
        error: error instanceof Error ? error.message : String(error),
      });
      throw error;
    } finally {
      this.stopping = false;
      this.localSession = null;
      this.recorder = null;
      this.stopOwnedStream();
    }
  }

  /** Manually ask the server to take over live transcription. */
  public requestServerTranscription(): void {
    if (this.localMode === "local") {
      void this.fallbackToServer("requested by caller");
      return;
    }
    this.pendingServerTranscription = true;
    this.flushControls();
  }

  private async fallbackToServer(reason: string): Promise<void> {
    if (this.localMode !== "local") return;
    this.localMode = "fallback";
    if (this.lagTimer !== null) clearInterval(this.lagTimer);
    this.lagTimer = null;
    this.update({ localTranscription: "fallback", error: reason });
    this.clearFramePump();
    const pcm = this.pcmCapture;
    this.pcmCapture = null;
    await pcm?.stop().catch(() => undefined);
    await this.localSession?.close().catch(() => undefined);
    this.localSession = null;
    this.pendingServerTranscription = true;
    this.flushControls();
  }

  private enqueueFrame(frame: LocalPcmFrame): void {
    if (this.localMode !== "local" || this.state.status !== "recording") return;
    this.frameQueue.push(frame);
    if (this.oldestFrameAt === null) this.oldestFrameAt = Date.now();
    void this.pumpFrames();
  }

  private async pumpFrames(): Promise<void> {
    if (this.pumping) return;
    this.pumping = true;
    try {
      while (
        this.frameQueue.length > 0 &&
        this.localMode === "local" &&
        this.localSession !== null
      ) {
        const frame = this.frameQueue.shift()!;
        try {
          await this.localSession.transcribeFrame(frame);
        } catch (error) {
          await this.fallbackToServer(
            error instanceof Error ? error.message : String(error),
          );
          return;
        }
        if (this.frameQueue.length === 0) this.oldestFrameAt = null;
      }
    } finally {
      this.pumping = false;
    }
  }

  private submitLocalDraft(update: LocalTranscriptUpdate): void {
    if (this.localMode !== "local" || update.draftId === undefined) return;
    const draft: ClientDraft = {
      draft_id: update.draftId,
      revision: update.revision,
      stream_id: update.streamId ?? 0,
      channel_index: update.channelIndex ?? 0,
      start_ms: update.startMs,
      end_ms: update.endMs,
      text: update.text,
    };
    if (this.recorder?.sendControl({ type: "draft", draft }) === true) return;
    this.pendingDrafts.set(update.draftId, draft);
    this.scheduleDraftFlush();
  }

  private onAck(sequence: number, channel: number): void {
    if (channel !== 0) return;
    if (sequence > this.highestAcked) {
      this.highestAcked = sequence;
      const timeslice = this.options.timesliceMs ?? 250;
      const committedMs = Math.max(0, this.highestAcked * timeslice);
      this.localSession?.setCommittedMs(committedMs);
    }
    this.flushControls();
  }

  private onServerEvent(event: Record<string, unknown>): void {
    this.update({ lastEvent: event });
    this.applyTranscriptEvent(event);
    this.options.onEvent?.(event);
    if (
      event.type === "transcript" ||
      event.type === "transcription_source" ||
      event.type === "closed"
    ) {
      void this.refreshSnapshot();
    }
  }

  private applyTranscriptEvent(event: Record<string, unknown>): void {
    if (event.type === "transcript" && isTranscript(event.transcript)) {
      this.setTranscript(event.transcript);
      return;
    }
    if (event.type === "correction" && isCorrectionEvent(event)) {
      this.applyCorrection(event);
      return;
    }
    if (event.type !== "event") return;
    const data = event.data;
    if (event.event_type === "transcript" && typeof data === "object" && data !== null) {
      const transcript = (data as Record<string, unknown>).transcript;
      if (isTranscript(transcript)) this.setTranscript(transcript);
    } else if (event.event_type === "correction" && isCorrectionEvent(data)) {
      this.applyCorrection(data);
    }
  }

  private setTranscript(transcript: Transcript): void {
    let next = transcript;
    for (const correction of this.corrections.values()) {
      next = applyCorrection(next, correction);
    }
    this.update({ transcript: next });
  }

  private applyCorrection(correction: CorrectionEvent): void {
    const key = correction.window_id ?? JSON.stringify(correction);
    if (this.corrections.has(key)) return;
    this.corrections.set(key, correction);
    const current = this.state.transcript;
    if (current === null) return;
    this.update({ transcript: applyCorrection(current, correction) });
  }

  /** Returns the current server transcript with corrections applied. */
  public getTranscript(): Transcript | null {
    return this.state.transcript;
  }

  private async refreshSnapshot(): Promise<void> {
    const id = this.state.recordingId;
    if (id === null) return;
    try {
      const snapshot = await this.client.get(id);
      this.update({ snapshot });
    } catch {
      // Best-effort state refresh.
    }
  }

  private scheduleDraftFlush(): void {
    if (this.draftTimer !== null) return;
    this.draftTimer = setTimeout(() => {
      this.draftTimer = null;
      this.flushControls();
    }, 250);
  }

  private flushControls(): void {
    if (this.recorder === null) return;
    for (const [draftId, draft] of this.pendingDrafts) {
      if (this.recorder.sendControl({ type: "draft", draft })) {
        this.pendingDrafts.delete(draftId);
      }
    }
    if (this.pendingServerTranscription) {
      if (this.recorder.sendControl({ type: "server_transcription" })) {
        this.pendingServerTranscription = false;
      }
    }
    if (this.pendingDrafts.size > 0 || this.pendingServerTranscription) {
      this.scheduleDraftFlush();
    }
  }

  private clearFramePump(): void {
    this.frameQueue = [];
    this.oldestFrameAt = null;
  }

  private clearTimers(): void {
    if (this.lagTimer !== null) clearInterval(this.lagTimer);
    if (this.draftTimer !== null) clearTimeout(this.draftTimer);
    this.lagTimer = null;
    this.draftTimer = null;
  }

  private stopOwnedStream(): void {
    if (this.stream !== null && this.ownsStream) {
      for (const track of this.stream.getTracks()) track.stop();
    }
    this.stream = null;
    this.ownsStream = false;
  }

  private update(patch: Partial<LiveRecordingState>): void {
    this.state = { ...this.state, ...patch };
    for (const listener of this.listeners) listener(this.state);
  }
}
