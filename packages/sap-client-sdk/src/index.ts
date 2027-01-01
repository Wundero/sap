/**
 * sap-client-sdk: `ReliableAudioRecorder` — browser audio capture with OPFS
 * durability and dual-path (WebSocket + HTTP fallback) delivery.
 *
 * Re-exports the public types and the service-worker registration helpers so
 * callers get a single entry point.
 */

import { AudioCapture, MultiChannelAudioCapture, mimeTypeForCodec, splitChannels } from "./capture";
import { DeliveryManager } from "./delivery";
import { encodeFrame, FRAME_AUDIO, FRAME_EOS } from "./framing";
import { createStorage, frameKey } from "./opfs-store";
import type { OPFSStore } from "./opfs-store";
import { registerServiceWorker, unregisterServiceWorker } from "./sw-register";
import type {
  DeliveryPath,
  RecorderState,
  ReliableAudioRecorderConfig,
} from "./types";

export { AudioCapture, mimeTypeForCodec, MultiChannelAudioCapture, splitChannels } from "./capture";
export type { CaptureOptions } from "./capture";
export { DeliveryManager } from "./delivery";
export type { DeliveryConfig, DeliveryManagerOptions } from "./delivery";
export {
  encodeFrame,
  decodeFrame,
  FRAME_AUDIO,
  FRAME_EOS,
  FRAME_HAS_CHANNEL,
  FRAME_HEADER_SIZE,
  FRAME_HEADER_SIZE_WITH_CHANNEL,
} from "./framing";
export type { DecodedFrame } from "./framing";
export { createStorage, frameKey } from "./opfs-store";
export type { OPFSStore, StoreState, PendingChunk } from "./opfs-store";
export { registerServiceWorker, unregisterServiceWorker } from "./sw-register";
export { DeliveryError } from "./types";
export { SdkTransport, SdkRequestError } from "./transport";
export { AsyncJobsClient, SpeakersClient } from "./clients";
export type { AsyncJob, Speaker } from "./clients";
export type { ClientConfig, CredentialProvider } from "./transport";
export { RecordingsClient, RecordingObserver, RecordingUploader } from "./recordings";
export { LiveRecordingController } from "./live";
export { createVoiceSession } from "./voice";
export { createLocalVoiceTranscriber } from "./voice-local";
export { createServerVoiceTranscriber } from "./voice-server";
export { VoiceSessionError } from "./voice-types";
export type { VoiceSession } from "./voice";
export type { ServerVoiceTranscriberOptions } from "./voice-server";
export type {
  PushToTalkActivation,
  VoiceBackchannelEvent,
  VoiceErrorCode,
  VoiceInterruptedEvent,
  VoiceInterruptedReason,
  VoiceMediaDevices,
  VoiceMetrics,
  VoiceMode,
  VoicePcmCapture,
  VoicePcmFrame,
  VoiceScheduler,
  VoiceSpeakOptions,
  VoiceSpeechResult,
  VoiceSessionEventMap,
  VoiceSessionOptions,
  VoiceSessionState,
  VoiceState,
  VoiceStateChangeEvent,
  VoiceTranscriber,
  VoiceTranscriberAudio,
  VoiceTranscribeOptions,
  VoiceTranscriptEvent,
  VoiceTranscriptUpdate,
  VoiceTranscriptionResult,
  VoiceTurnEvent,
  VoiceVisibility,
  VoiceWakeEvent,
  VoiceWakeEventReason,
  VoiceWakeOutcome,
  VoiceWakeStatus,
} from "./voice-types";
export { applyCorrection, isTranscript, isCorrectionEvent } from "./transcript";
export type {
  CorrectionEvent,
  CorrectionKind,
  CorrectionSpan,
  FlagReason,
  LanguageEvidence,
  LanguageSource,
  Transcript,
  TranscriptEchoInfo,
  TranscriptSpeechDisagreement,
  TranscriptUtterance,
  TranscriptWord,
} from "./transcript";
export type { LiveRecordingOptions, LiveRecordingState, LocalTranscriptionMode } from "./live";
export { LinearResampler, PcmAudioCapture } from "./pcm-capture";
export type { PcmCaptureOptions } from "./pcm-capture";
export type {
  ChannelSpeakers,
  ClientDraft,
  CreateRecordingRequest,
  DelegatedGrantRequest,
  FindReplaceEntry,
  KeytermEntry,
  KeytermMatch,
  ModelProvenance,
  ModelPurpose,
  ModelStatus,
  TranscribePolicy,
  RecordingEvent,
  RecordingList,
  RecordingMessage,
  RecordingObserverState,
  RecordingPart,
  RecordingSnapshot,
  RecordingSource,
  RecordingSummary,
  RecordingUploadOptions,
  RecordingUploadState,
  RecordingUploaderOptions,
  RecordingsClientOptions,
  TrackRef,
  TrackRelationship,
  TranscriptSpeaker,
} from "./recordings";
export {
  encodeUploadFrame,
  decodeUploadFrame,
  uploadFrameFromLocalFrame,
  UPLOAD_HEADER_SIZE,
  sha256,
  hex,
} from "./upload-frame";
export type { DecodedUploadFrame, UploadFrameInput } from "./upload-frame";
export {
  LocalModelRegistry,
  LocalTranscriptionSession,
  PINNED_MODEL_FILES,
  ModelAssetError,
  builtInModels,
  fromPcmStream,
  fromSegmentFunction,
  fromStreamFunction,
  createDirectAssetResolver,
  createProxyAssetResolver,
  detectWebGpuCapability,
  loadCactusWhistle,
  loadMoonshineModel,
  loadParakeetModel,
  requestPersistentModelStorage,
} from "./local";
export type {
  BuiltInLoaderOptions,
  DirectAssetResolverConfig,
  DirectAssetResolverOptions,
  LocalModelAssetResolver,
  LocalModelDescriptor,
  ModelAssetErrorCode,
  ModelAssetErrorInit,
  ProxyAssetResolverConfig,
  ProxyAssetResolverOptions,
  LocalModelLoadContext,
  LocalPcmFrame,
  LocalProviderOptions,
  LocalTranscriptUpdate,
  LocalTranscriberInstance,
  LocalTranscriptionInput,
  ModelAssetRequestOptions,
  ModelDownloadProgress,
  PinnedModelFile,
  SegmentTranscriberFn,
  StreamTranscriberFn,
} from "./local";
export {
  SpeechPlayer,
  SpeechSynthesisError,
  cleanSpeechText,
  decodeWavPcm,
  encodeWavPcm,
  licenseAllowsCommercialUse,
  resolveSpeechCleanup,
  splitSpeechSentences,
  streamSpeechSentences,
} from "./speech";
export type {
  AudioBufferLike,
  AudioBufferSourceLike,
  AudioContextLike,
  AudioParamLike,
  DecodedWav,
  GainNodeLike,
  PlaybackState,
  SpeechChunk,
  SpeechCleanupConfig,
  SpeechCleanupOptions,
  SpeechErrorCode,
  SpeechPlayerOptions,
  SpeechPlayerSnapshot,
  SpeechPlayOptions,
  SpeechStreamOptions,
  SpeechSynthesisErrorInit,
  SpeechSynthesizer,
  VoiceInfo,
} from "./speech";
export {
  PHONON_MODEL_ID,
  loadPhononSynthesizer,
  normalizeSpeechLanguage,
  phononAssetLicenses,
  prefetchPhonon,
} from "./phonon";
export type {
  PhononLoaderOptions,
  PhononRuntime,
  PhononTtsHandle,
} from "./phonon";
export {
  MOONSHINE_MODEL_ID,
  loadMoonshineSynthesizer,
  moonshineAssetLicenses,
  prefetchMoonshine,
} from "./moonshine";
export type {
  MoonshineLoaderOptions,
  MoonshineRuntime,
  MoonshineTextToSpeech,
} from "./moonshine";
export {
  SpeechRegistry,
  builtInSpeechEngines,
  createSpeechRegistry,
  speechModelMetadata,
} from "./local-speech";
export type {
  SpeechEngineDescriptor,
  SpeechLoadContext,
  SpeechPrefetchContext,
  SpeechPrefetchOptions,
  SpeechRegistryOptions,
  SpeechSelection,
  SpeechSelectOptions,
} from "./local-speech";
export {
  BROWSER_SPEECH_PRIVACY_CAVEAT,
  createBrowserSpeechSynthesizer,
} from "./browser-speech";
export type {
  BrowserSpeechOptions,
  BrowserSpeechSynthesisLike,
  BrowserSpeechVoiceLike,
  BrowserUtteranceConstructor,
  BrowserUtteranceLike,
} from "./browser-speech";
export { SERVER_SPEECH_LICENSE, createServerSynthesizer } from "./server-speech";
export type { ServerSpeechOptions } from "./server-speech";
export {
  MODEL_CATALOG,
  catalogAsset,
  catalogAssetLicense,
  catalogModel,
} from "./model-catalog";
export type {
  ModelCatalogAsset,
  ModelCatalogEntry,
  ModelCatalogLicense,
  ModelCatalogVoice,
} from "./model-catalog";
export type {
  AudioCodec,
  DeliveryErrorCode,
  DeliveryPath,
  FallbackState,
  RecorderState,
  ReliableAudioRecorderConfig,
} from "./types";

/** Default service worker script path (served from the origin root). */
const DEFAULT_SW_SCRIPT_URL = "/sw.js";

/** Derive an HTTP base URL from a WebSocket URL (for the auth-refresh endpoint). */
function httpBaseForWs(url: string): string {
  return url.replace(/^ws/, "http");
}

/**
 * A resilient browser audio recorder.
 *
 * Capture is timesliced via `MediaRecorder`; each chunk is framed, appended to
 * an OPFS-backed durable store, and delivered through a WebSocket primary path
 * with automatic HTTP fallback. Chunks survive tab crashes and browser restarts
 * and are replayed by the service worker until the server acknowledges them.
 */
export class ReliableAudioRecorder {
  private readonly config: ReliableAudioRecorderConfig;
  private readonly store: OPFSStore;
  private capture: AudioCapture | null = null;
  private multiCapture: MultiChannelAudioCapture | null = null;
  private delivery: DeliveryManager | null = null;

  private channels = 1;
  private nextSeqByChannel: number[] = [];
  private eosSeqByChannel: number[] = [];
  private highestAckedByChannel: number[] = [];
  private totalChunksCaptured = 0;
  private totalChunksAcked = 0;
  private capturing = false;
  private synced = false;
  private pendingCapture: Promise<void> = Promise.resolve();

  public constructor(config: ReliableAudioRecorderConfig) {
    this.config = config;
    this.store = config.opfsStore ?? createStorage();
  }

  /** Start capture and delivery. Resolves once capture has begun. */
  public async start(): Promise<void> {
    if (this.capturing) return;

    void registerServiceWorker(DEFAULT_SW_SCRIPT_URL).catch(() => {
      // Service worker registration is best-effort; delivery still works.
    });

    const stream =
      this.config.mediaStream ??
      (await navigator.mediaDevices.getUserMedia({ audio: true }));
    const mimeType = mimeTypeForCodec(this.config.codec ?? "opus");
    const requested = Math.max(1, Math.floor(this.config.channels ?? 1));
    const streams = requested > 1 ? splitChannels(stream, requested) : [stream];
    this.channels = streams.length;
    this.nextSeqByChannel = Array.from({ length: this.channels }, () => 0);
    this.eosSeqByChannel = Array.from({ length: this.channels }, () => -1);
    this.highestAckedByChannel = Array.from({ length: this.channels }, () => -1);

    const options = { timesliceMs: this.config.timesliceMs ?? 250, mimeType };
    if (this.channels > 1) {
      this.multiCapture = new MultiChannelAudioCapture(
        streams,
        (blob, channelIndex) => void this.onChunk(blob, channelIndex),
        options,
      );
    } else {
      this.capture = new AudioCapture(
        streams[0],
        (blob) => void this.onChunk(blob, 0),
        options,
      );
    }

    this.delivery = new DeliveryManager(
      {
        sessionId: this.config.sessionId,
        accessToken: this.config.accessToken,
        primaryUrl: this.config.primaryUrl,
        fallbackUrl: this.config.fallbackUrl,
        fetch: this.config.transport?.fetch.bind(this.config.transport),
        getHeaders: this.config.transport
          ? () => this.config.transport!.headers()
          : undefined,
        openWebSocket: this.config.transport
          ? (url) => this.config.transport!.openWebSocket(url)
          : undefined,
        fallbackFailureThreshold: this.config.fallbackFailureThreshold,
        shouldFallback: this.config.shouldFallback,
        primaryRecoveryIntervalMs: this.config.primaryRecoveryIntervalMs,
        refreshAccessToken: () => this.refreshAccessToken(),
        opfsStore: this.store,
        onAck: (watermark, channel) => this.onAck(watermark, channel ?? 0),
        onPathChanged: (path) => this.config.onPathChanged?.(path),
        onError: (error) => this.config.onError?.(error),
        onEvent: (event) => this.config.onEvent?.(event),
      },
      this.config.deliveryManagerOptions,
    );

    await this.delivery.start();
    if (this.multiCapture !== null) {
      await this.multiCapture.start();
    } else {
      await this.capture?.start();
    }
    this.capturing = true;
  }

  /**
   * Stop capture. Resolves once the remaining chunks (including the per-channel
   * end-of-stream markers) are durably queued — not necessarily fully synced;
   * `onSyncComplete` fires separately when the server has acknowledged every
   * channel.
   */
  public async stop(): Promise<void> {
    if (!this.capturing) return;
    this.capturing = false;

    if (this.multiCapture !== null) {
      const finalByChannel = await this.multiCapture.stop();
      await this.pendingCapture;
      for (let channel = 0; channel < finalByChannel.length; channel++) {
        for (const blob of finalByChannel[channel]) {
          await this.appendFrame(await blob.arrayBuffer(), FRAME_AUDIO, channel);
        }
      }
    } else {
      const finalBlobs = await this.capture?.stop();
      await this.pendingCapture;
      if (finalBlobs !== undefined) {
        for (const blob of finalBlobs) {
          await this.appendFrame(await blob.arrayBuffer(), FRAME_AUDIO, 0);
        }
      }
    }

    for (let channel = 0; channel < this.channels; channel++) {
      this.eosSeqByChannel[channel] = await this.appendFrame(
        new ArrayBuffer(0),
        FRAME_EOS,
        channel,
      );
    }
    // A fast server ack can arrive before the EOS sequence assignment above completes.
    this.syncCompleteIfDone();

    await this.delivery?.stop();
    if (this.synced) await this.store.deleteSession();
  }

  /** Send a JSON control message on the primary WebSocket, when connected. */
  public sendControl(value: Record<string, unknown>): boolean {
    return this.delivery?.sendControl(value) ?? false;
  }

  /** Snapshot of current recorder state. */
  public getState(): RecorderState {
    const deliveryState = this.delivery?.getState() ?? {
      consecutiveFailures: 0,
      activePath: "primary" as DeliveryPath,
      pendingChunkCount: 0,
      highestAckedSequence: this.highestAckedByChannel[0] ?? -1,
    };
    return {
      capturing: this.capturing,
      deliveryPath: deliveryState.activePath,
      pendingChunkCount: deliveryState.pendingChunkCount,
      highestAckedSequence: deliveryState.highestAckedSequence,
      totalChunksCaptured: this.totalChunksCaptured,
      totalChunksAcked: this.totalChunksAcked,
      consecutiveFailures: deliveryState.consecutiveFailures,
    };
  }

  /** Pause capture without pausing delivery of already-captured chunks. */
  public pause(): void {
    this.capture?.pause();
    this.multiCapture?.pause();
  }

  /** Resume capture after a pause. */
  public resume(): void {
    this.capture?.resume();
    this.multiCapture?.resume();
  }

  /**
   * Destroy the recorder: stop capture and abort in-flight delivery. OPFS data
   * is preserved so the session can be recovered on a later `start()`.
   */
  public destroy(): void {
    this.capturing = false;
    if (this.capture !== null) {
      void this.capture.stop();
      this.capture = null;
    }
    if (this.multiCapture !== null) {
      void this.multiCapture.stop();
      this.multiCapture = null;
    }
    if (this.delivery !== null) {
      void this.delivery.stop();
      this.delivery = null;
    }
  }

  private onChunk(blob: Blob, channelIndex: number): void {
    const next = this.pendingCapture.then(async () => {
      await this.appendFrame(await blob.arrayBuffer(), FRAME_AUDIO, channelIndex);
    });
    this.pendingCapture = next.catch(() => undefined);
    void next;
  }

  private async appendFrame(
    payload: ArrayBuffer,
    flags: number,
    channelIndex: number,
  ): Promise<number> {
    const seq = this.nextSeqByChannel[channelIndex] ?? 0;
    this.nextSeqByChannel[channelIndex] = seq + 1;
    await this.store.appendChunk(
      encodeFrame(seq, payload, flags, channelIndex),
      frameKey(channelIndex, seq),
    );
    this.totalChunksCaptured += 1;
    this.config.onChunkQueued?.(seq, channelIndex === 0 ? undefined : channelIndex);
    this.delivery?.notifyChunkQueued();
    return seq;
  }

  private onAck(watermark: number, channel: number): void {
    const highest = watermark - 1;
    const previous = this.highestAckedByChannel[channel] ?? -1;
    for (let seq = previous + 1; seq <= highest; seq++) {
      this.config.onChunkAcked?.(seq, channel === 0 ? undefined : channel);
      this.totalChunksAcked += 1;
    }
    if (highest > previous) this.highestAckedByChannel[channel] = highest;
    this.syncCompleteIfDone();
  }

  private syncCompleteIfDone(): void {
    if (this.channels <= 0) return;
    for (let channel = 0; channel < this.channels; channel++) {
      const eos = this.eosSeqByChannel[channel] ?? -1;
      if (eos < 0) return;
      if ((this.highestAckedByChannel[channel] ?? -1) < eos) return;
    }
    this.syncComplete();
  }

  private syncComplete(): void {
    if (this.synced) return;
    this.synced = true;
    this.config.onSyncComplete?.();
    void unregisterServiceWorker().catch(() => {
      // Best-effort teardown; ignore registration errors.
    });
  }

  private async refreshAccessToken(): Promise<string> {
    const refresh = this.config.transport?.config.credentials?.refresh;
    if (refresh) {
      const token = await refresh();
      if (token) return token;
      const current = await this.config.transport?.config.credentials?.getAccessToken?.();
      if (current) return current;
    }
    const response = await fetch(`${httpBaseForWs(this.config.primaryUrl)}/v1/auth/refresh`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ refresh_token: this.config.refreshToken }),
    });
    if (!response.ok) {
      throw new Error(`token refresh failed with HTTP ${response.status}`);
    }
    const body: unknown = await response.json();
    if (typeof body !== "object" || body === null) {
      throw new Error("token refresh returned an invalid body");
    }
    const token = (body as Record<string, unknown>).access_token;
    if (typeof token !== "string" || token.length === 0) {
      throw new Error("token refresh returned no access_token");
    }
    return token;
  }
}
