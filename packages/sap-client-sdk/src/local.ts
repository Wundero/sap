/** Opt-in on-device transcription registry, provider interfaces, and draft gating. */

import type { CredentialProvider } from "./transport";
import {
  MODEL_CATALOG,
  catalogModel,
  type ModelCatalogAsset,
  type ModelCatalogEntry,
} from "./model-catalog";

export type LocalLanguage = string;

export interface LocalModelDescriptor {
  id: string;
  name: string;
  languages: string[];
  detectsLanguage: boolean;
  sizeBytes?: number;
  license: string;
  attribution?: string;
  licenseUrl?: string;
  capabilities: {
    fast?: boolean;
    high?: boolean;
    streaming: boolean;
    webgpu?: boolean;
  };
  /** Loader invoked lazily when this model is selected for a recording. */
  load?: (context: LocalModelLoadContext) => Promise<LocalTranscriberInstance>;
}

export interface LocalModelLoadContext {
  language?: string;
  assets: LocalModelAssetResolver;
  options?: Record<string, unknown>;
  /** Cancels model downloads and runtime setup. */
  signal?: AbortSignal;
  /** Receives aggregated download progress across the model's files. */
  onDownloadProgress?: (progress: ModelDownloadProgress) => void;
}

/** Download progress for a model file or an entire model. */
export interface ModelDownloadProgress {
  modelId: string;
  /** File currently being downloaded, or the last file for cached completions. */
  file: string;
  /** Bytes downloaded for the current file. */
  loaded: number;
  /** Expected bytes for the current file, when known. */
  total?: number;
  /** Bytes downloaded across all files of the model. */
  bytesLoaded: number;
  /** Expected bytes across all files, when every size is known. */
  bytesTotal?: number;
  /** Fraction of the whole model in `[0, 1]`, when bytesTotal is known. */
  fraction?: number;
  filesLoaded: number;
  filesTotal: number;
}

/** Per-request options accepted by asset resolvers. */
export interface ModelAssetRequestOptions {
  signal?: AbortSignal;
  onProgress?: (loaded: number, total: number | undefined) => void;
  expectedSha256?: string;
  expectedSize?: number;
  /** Use Cache Storage when available. Defaults to true. */
  cache?: boolean;
  /** Override the Cache Storage bucket name. */
  cacheName?: string;
  modelId?: string;
  file?: string;
}

export interface LocalModelAssetResolver {
  /** Return a URL or bytes for a model file. Proxy mode returns server URLs. */
  url(path: string): Promise<string>;
  bytes?(path: string, options?: ModelAssetRequestOptions): Promise<ArrayBuffer>;
}

/** One pinned model asset with its immutable integrity metadata. */
export interface PinnedModelFile {
  name: string;
  /** SHA-256 of the bytes returned by loaders (unpacked bytes for gzip assets). */
  sha256: string;
  /** Byte size of the bytes returned by loaders. */
  sizeBytes: number;
  compression?: "gzip";
  downloadName?: string;
  /** SHA-256 and size of the downloaded archive for compressed assets. */
  downloadSha256?: string;
  downloadSizeBytes?: number;
}

export interface BuiltInLoaderOptions {
  signal?: AbortSignal;
  onDownloadProgress?: (progress: ModelDownloadProgress) => void;
  cache?: boolean;
  cacheName?: string;
  /** Maximum audio per engine window. Long recordings are split at this length. */
  windowMs?: number;
  /** Minimum new audio before emitting a provisional window update. */
  minUpdateMs?: number;
  /** Injectable runtime module (test seam or custom bundler). */
  runtime?: unknown;
  /** Parakeet backend override; defaults to WebGPU when available. */
  backend?: "webgpu" | "wasm";
  /** Optional ONNX Runtime Web WASM asset directory for self-hosted Parakeet. */
  wasmPaths?: string;
  /** Override WebGPU capability detection (test seam). */
  hasWebGpu?: boolean;
  /** Disable pinned checksum checks (test seam). Defaults to true. */
  validateChecksums?: boolean;
}

export interface LocalPcmFrame {
  /** Mono 16 kHz floating-point samples in [-1, 1]. */
  samples: Float32Array;
  sampleRate: 16_000;
  startMs: number;
  endMs: number;
  streamId: number;
  channelIndex: number;
}

export interface LocalTranscriptUpdate {
  /** Stable per-range id; updates with the same id replace one another. */
  draftId?: string;
  /** Monotonic revision for the draft id. */
  revision?: number;
  text: string;
  startMs: number;
  endMs: number;
  final?: boolean;
  streamId?: number;
  channelIndex?: number;
  /** Language detected or requested for this update, when the model reports one. */
  language?: string;
}

export interface LocalTranscriptionInput {
  frames: AsyncIterable<LocalPcmFrame>;
  language?: string;
  signal?: AbortSignal;
  /**
   * Finalize buffered audio when the frame iterable ends. Defaults to true for
   * batch callers; streaming callers pass false and call `flush()` on their
   * provider instance when the session ends.
   */
  finalizeOnEnd?: boolean;
}

export interface LocalTranscriberInstance {
  /** Produce provisional/final text updates for incoming PCM frames. */
  transcribe(input: LocalTranscriptionInput): AsyncIterable<LocalTranscriptUpdate>;
  /** Emit final updates for buffered audio in a streaming session. */
  flush?(): AsyncIterable<LocalTranscriptUpdate>;
  close?(): void | Promise<void>;
}

export interface LocalProviderOptions {
  /** Local registry id or custom provider id. */
  modelId?: string;
  language?: string;
  profile?: "fast" | "high";
  /** Override model loading for custom providers. */
  provider?: LocalTranscriberInstance | (() => Promise<LocalTranscriberInstance>);
  registry?: LocalModelRegistry;
  assets?: LocalModelAssetResolver;
  loadOptions?: Record<string, unknown>;
  /** Override WebGPU capability detection (test seam). */
  hasWebGpu?: boolean;
  /** Cancels model downloads and runtime setup. */
  signal?: AbortSignal;
  /** Receives aggregated progress while a built-in model downloads. */
  onDownloadProgress?: (progress: ModelDownloadProgress) => void;
}

export type SegmentTranscriberFn = (
  pcm: Float32Array,
  context: { sampleRate: number; startMs: number; endMs: number; language?: string },
) => string | Promise<string>;

export type StreamTranscriberFn = (
  frames: AsyncIterable<LocalPcmFrame>,
  options: { language?: string; signal?: AbortSignal },
) => AsyncIterable<LocalTranscriptUpdate>;

/** Adapts a simple chunk/segment function to the provider instance contract. */
export function fromSegmentFunction(fn: SegmentTranscriberFn): LocalTranscriberInstance {
  return {
    async *transcribe(input) {
      const samples: number[] = [];
      let startMs: number | undefined;
      let endMs = 0;
      let streamId = 0;
      let channelIndex = 0;
      for await (const frame of input.frames) {
        if (input.signal?.aborted) return;
        startMs ??= frame.startMs;
        endMs = frame.endMs;
        streamId = frame.streamId;
        channelIndex = frame.channelIndex;
        samples.push(...frame.samples);
      }
      if (startMs === undefined) return;
      const text = await fn(Float32Array.from(samples), {
        sampleRate: 16_000,
        startMs,
        endMs,
        language: input.language,
      });
      if (text.trim().length > 0) {
        yield { text, startMs, endMs, final: true, streamId, channelIndex };
      }
    },
  };
}

/** Adapts a streaming frame iterator to the provider instance contract. */
export function fromStreamFunction(fn: StreamTranscriberFn): LocalTranscriberInstance {
  return {
    transcribe(input) {
      return fn(input.frames, { language: input.language, signal: input.signal });
    },
  };
}

/** Adapts an AsyncIterable<ArrayBufferLike> or ReadableStream<ArrayBufferLike> to a provider. */
export function fromPcmStream(
  fn: (stream: ReadableStream<ArrayBufferLike>) => AsyncIterable<LocalTranscriptUpdate> | string | Promise<string>,
): LocalTranscriberInstance {
  return {
    async *transcribe(input) {
      const queue: ArrayBufferLike[] = [];
      let ended = false;
      let wake: (() => void) | null = null;
      let firstMs: number | undefined;
      let lastMs = 0;
      let streamId = 0;
      let channelIndex = 0;
      const readerTask = (async () => {
        for await (const frame of input.frames) {
          firstMs ??= frame.startMs;
          lastMs = frame.endMs;
          streamId = frame.streamId;
          channelIndex = frame.channelIndex;
          // Convert frame samples to little-endian 16-bit PCM for custom adapters.
          const pcm = new Int16Array(frame.samples.length);
          for (let index = 0; index < frame.samples.length; index++) {
            pcm[index] = Math.max(-32768, Math.min(32767, Math.round(frame.samples[index]! * 32767)));
          }
          queue.push(pcm.buffer);
          const notify = wake as (() => void) | null;
          wake = null;
          notify?.();
        }
        ended = true;
        const notify = wake as (() => void) | null;
        notify?.();
      })();
      const stream = new ReadableStream<ArrayBufferLike>({
        async pull(controller) {
          while (queue.length === 0 && !ended) {
            await new Promise<void>((resolve) => {
              wake = resolve;
            });
          }
          if (queue.length > 0) controller.enqueue(queue.shift()!);
          else controller.close();
        },
      });
      const result = fn(stream);
      if (typeof result === "string" || result instanceof Promise) {
        const text = await result;
        await readerTask;
        if (typeof text === "string" && firstMs !== undefined) {
          yield {
            text,
            startMs: firstMs,
            endMs: lastMs,
            final: true,
            streamId,
            channelIndex,
          };
        }
        return;
      }
      for await (const update of result) yield update;
      await readerTask;
    },
  };
}

/** Detects whether a usable WebGPU adapter is available in this runtime. */
export async function detectWebGpuCapability(): Promise<boolean> {
  const navigatorWithGpu = globalThis.navigator as
    | { gpu?: { requestAdapter?: () => Promise<unknown> } }
    | undefined;
  const requestAdapter = navigatorWithGpu?.gpu?.requestAdapter;
  if (typeof requestAdapter !== "function") return false;
  try {
    return (await requestAdapter.call(navigatorWithGpu!.gpu)) !== null;
  } catch {
    return false;
  }
}

export interface RegistrySelection {
  model: LocalModelDescriptor;
  language?: string;
  unknownLanguage: boolean;
}

export class LocalModelRegistry {
  private readonly models = new Map<string, LocalModelDescriptor>();

  public constructor(models: LocalModelDescriptor[] = builtInModels()) {
    for (const model of models) this.register(model);
  }

  public register(model: LocalModelDescriptor): void {
    this.models.set(model.id, model);
  }

  public list(): LocalModelDescriptor[] {
    return [...this.models.values()];
  }

  public get(id: string): LocalModelDescriptor | undefined {
    return this.models.get(id);
  }

  public select(options: {
    modelId?: string;
    language?: string;
    profile?: "fast" | "high";
    hasWebGpu?: boolean;
  }): RegistrySelection {
    if (options.modelId !== undefined) {
      const model = this.models.get(options.modelId);
      if (model === undefined) {
        throw new Error(`unknown local transcription model '${options.modelId}'`);
      }
      return {
        model,
        language: options.language,
        unknownLanguage: options.language === undefined,
      };
    }
    const profile = options.profile ?? "fast";
    const language = options.language;
    const unknownLanguage = language === undefined;
    if (unknownLanguage) {
      return { model: this.get("cactus-whistle")!, language, unknownLanguage };
    }
    const candidates = this.list().filter(
      (model) => model.languages.includes(language) || model.languages.includes(language.split("-")[0]!),
    );
    const preferred =
      profile === "high"
        ? options.hasWebGpu
          ? (candidates.find((model) => model.id === "parakeet-v3") ??
            candidates.find((model) => model.capabilities.high))
          : (candidates.find((model) => model.id === "moonshine-small") ??
            candidates.find((model) => model.capabilities.high))
        : (candidates.find(
            (model) => model.capabilities.fast && model.id !== "cactus-whistle",
          ) ?? candidates.find((model) => model.capabilities.fast));
    const selected =
      preferred ??
      candidates.find((model) => model.id === "cactus-whistle") ??
      this.get("cactus-whistle")!;
    return { model: selected, language, unknownLanguage };
  }
}

function toPinnedModelFile(asset: ModelCatalogAsset): PinnedModelFile {
  if (
    asset.compression === "gzip" &&
    asset.runtimeSha256 !== undefined &&
    asset.runtimeSizeBytes !== undefined
  ) {
    return {
      name: asset.name,
      sha256: asset.runtimeSha256,
      sizeBytes: asset.runtimeSizeBytes,
      compression: "gzip",
      ...(asset.downloadName === undefined ? {} : { downloadName: asset.downloadName }),
      downloadSha256: asset.sha256,
      downloadSizeBytes: asset.sizeBytes,
    };
  }
  return { name: asset.name, sha256: asset.sha256, sizeBytes: asset.sizeBytes };
}

/** Pinned asset metadata derived from the generated catalog (`config/*.json`). */
export const PINNED_MODEL_FILES: Readonly<Record<string, readonly PinnedModelFile[]>> =
  Object.fromEntries(
    MODEL_CATALOG.map((entry) => [entry.id, entry.files.map(toPinnedModelFile)]),
  );

const BUILT_IN_MODEL_IDS = [
  "cactus-whistle",
  "moonshine-tiny",
  "moonshine-small",
  "parakeet-v3",
] as const;

const BUILT_IN_MODEL_LOADERS: Readonly<
  Record<
    (typeof BUILT_IN_MODEL_IDS)[number],
    Pick<LocalModelDescriptor, "capabilities" | "load">
  >
> = {
  "cactus-whistle": {
    capabilities: { fast: true, streaming: true },
    load: (context) => loadCactusWhistle(context.assets, loaderOptions(context)),
  },
  "moonshine-tiny": {
    capabilities: { fast: true, streaming: true },
    load: (context) => loadMoonshineModel("tiny", context.assets, loaderOptions(context)),
  },
  "moonshine-small": {
    capabilities: { high: true, streaming: true },
    load: (context) => loadMoonshineModel("small", context.assets, loaderOptions(context)),
  },
  "parakeet-v3": {
    capabilities: { high: true, streaming: false, webgpu: true },
    load: (context) => loadParakeetModel(context.assets, loaderOptions(context)),
  },
};

export function builtInModels(): LocalModelDescriptor[] {
  return BUILT_IN_MODEL_IDS.map((id) => {
    const entry = catalogModel(id);
    if (entry === undefined) throw new Error(`model catalog is missing built-in model '${id}'`);
    const loader = BUILT_IN_MODEL_LOADERS[id];
    return {
      id: entry.id,
      name: entry.name,
      languages: [...(entry.languages ?? [])],
      detectsLanguage: entry.detectsLanguage ?? false,
      sizeBytes: entry.files.reduce((sum, file) => sum + file.sizeBytes, 0),
      license: entry.license,
      ...(entry.attribution === undefined ? {} : { attribution: entry.attribution }),
      ...(entry.licenseUrl === undefined ? {} : { licenseUrl: entry.licenseUrl }),
      capabilities: loader.capabilities,
      load: loader.load,
    };
  });
}

function loaderOptions(context: LocalModelLoadContext): BuiltInLoaderOptions {
  const extra = (context.options ?? {}) as Partial<BuiltInLoaderOptions>;
  return {
    ...extra,
    ...(context.signal === undefined ? {} : { signal: context.signal }),
    ...(context.onDownloadProgress === undefined
      ? {}
      : { onDownloadProgress: context.onDownloadProgress }),
  };
}

/** A local transcription session tied to a recording; drafts are emitted only once committed. */
export class LocalTranscriptionSession {
  private readonly listeners = new Set<(update: LocalTranscriptUpdate) => void>();
  private instance: LocalTranscriberInstance | null = null;
  private readonly attemptedModels = new Set<string>();
  private committedMs = 0;
  private readonly pending: LocalTranscriptUpdate[] = [];
  private readonly revisions = new Map<string, number>();
  private readonly rangeDraftIds = new Map<string, string>();

  public constructor(
    private readonly options: LocalProviderOptions = {},
    private readonly onDraft?: (update: LocalTranscriptUpdate) => void | Promise<void>,
  ) {}

  public subscribe(listener: (update: LocalTranscriptUpdate) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  /** Lazily loads the selected model; safe to call multiple times. */
  public async load(): Promise<LocalTranscriberInstance> {
    if (this.instance !== null) return this.instance;
    if (this.options.provider !== undefined) {
      this.instance =
        typeof this.options.provider === "function"
          ? await this.options.provider()
          : this.options.provider;
      return this.instance;
    }
    const registry = this.options.registry ?? new LocalModelRegistry();
    const hasWebGpu = this.options.hasWebGpu ?? (await detectWebGpuCapability());
    const selection = registry.select({
      modelId: this.options.modelId,
      language: this.options.language,
      profile: this.options.profile,
      hasWebGpu,
    });
    try {
      this.instance = await this.loadSelection(selection);
      return this.instance;
    } catch (error) {
      if (this.options.signal?.aborted === true) throw error;
      const fallback = await this.loadFastFallback(registry, hasWebGpu);
      if (fallback !== null) return fallback;
      throw error;
    }
  }

  /** Try the fast model once after a model load or runtime failure. */
  public async fallbackToFastModel(): Promise<boolean> {
    if (this.options.provider !== undefined) return false;
    const registry = this.options.registry ?? new LocalModelRegistry();
    const hasWebGpu = this.options.hasWebGpu ?? (await detectWebGpuCapability());
    const selection = this.selectFastFallback(registry, hasWebGpu);
    if (selection === null) return false;
    const previous = this.instance;
    this.instance = null;
    await previous?.close?.();
    try {
      this.instance = await this.loadSelection(selection);
      return true;
    } catch {
      this.instance = null;
      return false;
    }
  }

  private selectFastFallback(
    registry: LocalModelRegistry,
    hasWebGpu: boolean,
  ): RegistrySelection | null {
    const selection = registry.select({
      language: this.options.language,
      profile: "fast",
      hasWebGpu,
    });
    return this.attemptedModels.has(selection.model.id) ? null : selection;
  }

  private async loadFastFallback(
    registry: LocalModelRegistry,
    hasWebGpu: boolean,
  ): Promise<LocalTranscriberInstance | null> {
    const selection = this.selectFastFallback(registry, hasWebGpu);
    if (selection === null) return null;
    try {
      this.instance = await this.loadSelection(selection);
      return this.instance;
    } catch {
      return null;
    }
  }

  private async loadSelection(selection: RegistrySelection): Promise<LocalTranscriberInstance> {
    const model = selection.model;
    if (model.load === undefined) {
      throw new Error(`local model '${model.id}' has no runtime loader configured`);
    }
    this.attemptedModels.add(model.id);
    return model.load({
      language: selection.language,
      assets: this.options.assets ?? directAssetsResolver(model),
      options: this.options.loadOptions,
      signal: this.options.signal,
      onDownloadProgress: this.options.onDownloadProgress,
    });
  }

  public setCommittedMs(ms: number): void {
    if (ms <= this.committedMs) return;
    this.committedMs = ms;
    while (this.pending.length > 0 && this.pending[0]!.endMs <= this.committedMs) {
      const update = this.pending.shift()!;
      void this.emit(update);
    }
  }

  /** Feed one PCM segment/frame through the loaded provider. */
  public async transcribeFrame(frame: LocalPcmFrame): Promise<void> {
    const instance = await this.load();
    const input = () => ({
      frames: singleFrame(frame),
      language: this.options.language,
      finalizeOnEnd: false,
    });
    try {
      await this.consume(instance.transcribe(input()));
    } catch (error) {
      if (!(await this.fallbackToFastModel())) throw error;
      const fallback = this.instance!;
      await this.consume(fallback.transcribe(input()));
    }
  }

  public async transcribeFrames(frames: AsyncIterable<LocalPcmFrame>): Promise<void> {
    const instance = await this.load();
    await this.consume(instance.transcribe({ frames, language: this.options.language }));
  }

  public async close(): Promise<void> {
    const instance = this.instance;
    if (instance === null) return;
    this.instance = null;
    try {
      if (instance.flush !== undefined) await this.consume(instance.flush());
    } finally {
      await instance.close?.();
    }
  }

  private async consume(updates: AsyncIterable<LocalTranscriptUpdate>): Promise<void> {
    for await (const raw of updates) {
      const update = this.normalize(raw);
      if (update.endMs <= this.committedMs) await this.emit(update);
      else this.pending.push(update);
    }
  }

  private normalize(raw: LocalTranscriptUpdate): LocalTranscriptUpdate {
    const rangeKey = `${raw.streamId ?? 0}:${raw.channelIndex ?? 0}:${raw.startMs}:${raw.endMs}`;
    let draftId = raw.draftId;
    if (draftId === undefined) {
      draftId = this.rangeDraftIds.get(rangeKey);
      if (draftId === undefined) {
        draftId = crypto.randomUUID();
        this.rangeDraftIds.set(rangeKey, draftId);
      }
    }
    const revision = raw.revision ?? (this.revisions.get(draftId) ?? 0) + 1;
    if (revision <= (this.revisions.get(draftId) ?? 0)) return { ...raw, text: "" };
    this.revisions.set(draftId, revision);
    return { ...raw, draftId, revision };
  }

  private async emit(update: LocalTranscriptUpdate): Promise<void> {
    if (update.text.trim().length === 0) return;
    for (const listener of this.listeners) listener(update);
    await this.onDraft?.(update);
  }
}

async function* singleFrame(frame: LocalPcmFrame): AsyncIterable<LocalPcmFrame> {
  yield frame;
}

function directAssetsResolver(model: LocalModelDescriptor): LocalModelAssetResolver {
  let resolver: LocalModelAssetResolver | undefined;
  const resolve = (): LocalModelAssetResolver => {
    resolver ??= createDirectAssetResolver(model.id);
    return resolver;
  };
  return {
    async url(path: string): Promise<string> {
      return resolve().url(path);
    },
    async bytes(path: string, options?: ModelAssetRequestOptions): Promise<ArrayBuffer> {
      return resolve().bytes!(path, options);
    },
  };
}

/** Error codes raised while resolving or downloading a model asset. */
export type ModelAssetErrorCode =
  | "unknown_asset"
  | "not_found"
  | "rate_limited"
  | "unauthorized"
  | "http_error"
  | "network"
  | "offline"
  | "checksum_mismatch"
  | "size_mismatch"
  | "decompression_failed";

export interface ModelAssetErrorInit {
  code: ModelAssetErrorCode;
  status?: number;
  modelId?: string;
  file?: string;
  retryAfterMs?: number;
  cause?: unknown;
}

/** Typed model asset download error with actionable status and retry metadata. */
export class ModelAssetError extends Error {
  public readonly code: ModelAssetErrorCode;
  public readonly status?: number;
  public readonly modelId?: string;
  public readonly file?: string;
  public readonly retryAfterMs?: number;

  public constructor(message: string, init: ModelAssetErrorInit) {
    super(message, init.cause === undefined ? undefined : { cause: init.cause });
    this.name = init.code === "unauthorized" ? "NotAllowedError" : "ModelAssetError";
    this.code = init.code;
    this.status = init.status;
    this.modelId = init.modelId;
    this.file = init.file;
    this.retryAfterMs = init.retryAfterMs;
  }
}

export interface ProxyAssetResolverOptions {
  /** Injectable fetch implementation. */
  fetch?: typeof fetch;
  /** Credential provider used to authenticate model reads. */
  credentials?: CredentialProvider;
  /** Static or dynamic additional request headers. */
  headers?: Record<string, string> | (() => Record<string, string> | Promise<Record<string, string>>);
  /** Cache verified model files in Cache Storage. Default true. */
  cache?: boolean;
  /** Cache Storage bucket name. Defaults to `sap-models-v1`. */
  cacheName?: string;
}

export type ProxyAssetResolverConfig = typeof fetch | ProxyAssetResolverOptions;

export interface DirectAssetResolverOptions {
  /** Injectable fetch implementation. */
  fetch?: typeof fetch;
  /** Replace pinned hosts with a custom base URL or ordered list of base URLs. */
  baseUrl?: string | readonly string[];
  /** Fallback mirrors tried after the pinned/base URL fails. `{file}` is optional. */
  mirrors?: readonly string[];
  /** Cache verified model files in Cache Storage. Default true. */
  cache?: boolean;
  /** Cache Storage bucket name. Defaults to `sap-models-v1`. */
  cacheName?: string;
  /** Opt in to `navigator.storage.persist()` on first use. Default false. */
  persist?: boolean;
  /** Maximum polite retries for HTTP 429 per source. Default 3. */
  maxRetries?: number;
  /** Base delay for HTTP 429 retries when Retry-After is absent. Default 1000 ms. */
  retryDelayMs?: number;
  /** Injectable abortable sleep (test seam). */
  sleep?: (ms: number, signal?: AbortSignal) => Promise<void>;
  /** Override the generated catalog (test/custom model seam). */
  catalog?: readonly ModelCatalogEntry[];
}

export type DirectAssetResolverConfig = typeof fetch | DirectAssetResolverOptions;

const DEFAULT_MODEL_CACHE_NAME = "sap-models-v1";

function abortError(signal?: AbortSignal): unknown {
  return signal?.reason !== undefined
    ? signal.reason
    : new DOMException("The operation was aborted.", "AbortError");
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted === true) throw abortError(signal);
}

function isAbortedError(error: unknown): boolean {
  return (
    typeof error === "object" &&
    error !== null &&
    (error as { name?: unknown }).name === "AbortError"
  );
}

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (subtle === undefined) {
    throw new Error("cryptography unavailable for model checksum verification");
  }
  const digest = await subtle.digest("SHA-256", bytes as unknown as BufferSource);
  let hex = "";
  for (const value of new Uint8Array(digest)) hex += value.toString(16).padStart(2, "0");
  return hex;
}

interface VerifyModelAssetOptions {
  label?: string;
  context?: string;
  modelId?: string;
  file?: string;
  plainError?: boolean;
}

async function verifyModelAssetBytes(
  bytes: Uint8Array,
  expectedSha256?: string,
  expectedSize?: number,
  options: VerifyModelAssetOptions = {},
): Promise<void> {
  const label = options.label ?? "model asset";
  const suffix = options.context === undefined ? "" : ` for ${options.context}`;
  const errorContext = {
    ...(options.modelId === undefined ? {} : { modelId: options.modelId }),
    ...(options.file === undefined ? {} : { file: options.file }),
  };
  const sizeMessage =
    options.plainError === true
      ? `${label} size mismatch: expected ${expectedSize} bytes, got ${bytes.byteLength}`
      : `${label} size mismatch${suffix}: expected ${expectedSize} bytes, got ${bytes.byteLength}`;
  if (expectedSize !== undefined && bytes.byteLength !== expectedSize) {
    throw options.plainError === true
      ? new Error(sizeMessage)
      : new ModelAssetError(sizeMessage, { code: "size_mismatch", ...errorContext });
  }
  if (expectedSha256 !== undefined) {
    const actual = await sha256Hex(bytes);
    if (actual.toLowerCase() !== expectedSha256.toLowerCase()) {
      const message = options.plainError === true
        ? `${label} checksum mismatch: expected ${expectedSha256}, got ${actual}`
        : `${label} checksum mismatch${suffix}: expected ${expectedSha256}, got ${actual}`;
      throw options.plainError === true
        ? new Error(message)
        : new ModelAssetError(message, { code: "checksum_mismatch", ...errorContext });
    }
  }
}

async function openModelCache(cacheName: string): Promise<Cache | null> {
  try {
    const storage = globalThis.caches;
    if (storage === undefined) return null;
    return await storage.open(cacheName);
  } catch {
    return null;
  }
}

function parseRetryAfter(value: string | null): number | undefined {
  if (value === null || value.trim().length === 0) return undefined;
  const seconds = Number(value.trim());
  if (Number.isFinite(seconds) && seconds >= 0) {
    return Math.min(seconds * 1000, 60_000);
  }
  const date = Date.parse(value);
  if (!Number.isNaN(date)) return Math.min(Math.max(0, date - Date.now()), 60_000);
  return undefined;
}

function abortableSleep(ms: number, signal?: AbortSignal): Promise<void> {
  if (ms <= 0) {
    try {
      throwIfAborted(signal);
      return Promise.resolve();
    } catch (error) {
      return Promise.reject(error);
    }
  }
  return new Promise<void>((resolve, reject) => {
    if (signal?.aborted === true) {
      reject(abortError(signal));
      return;
    }
    let timer: ReturnType<typeof setTimeout> | undefined;
    const onAbort = (): void => {
      if (timer !== undefined) clearTimeout(timer);
      reject(abortError(signal));
    };
    timer = setTimeout(() => {
      signal?.removeEventListener("abort", onAbort);
      resolve();
    }, ms);
    signal?.addEventListener("abort", onAbort, { once: true });
  });
}

async function decompressGzipAsset(bytes: Uint8Array, label: string): Promise<Uint8Array> {
  const Decompression = globalThis.DecompressionStream;
  if (typeof Decompression !== "function") {
    throw new ModelAssetError(
      `gzip decompression is unavailable for model asset ${label}`,
      { code: "decompression_failed" },
    );
  }
  try {
    const stream = new Blob([Uint8Array.from(bytes)])
      .stream()
      .pipeThrough(new Decompression("gzip"));
    const buffer = await new Response(stream).arrayBuffer();
    return new Uint8Array(buffer);
  } catch (error) {
    throw new ModelAssetError(
      `failed to decompress gzip model asset ${label}: ${
        error instanceof Error ? error.message : String(error)
      }`,
      { code: "decompression_failed", cause: error },
    );
  }
}

interface ModelAssetTransport {
  direct?: boolean;
  cacheKey?: string;
  fetchInit?: RequestInit;
  beforeNetwork?: () => void;
}

async function fetchModelAssetBytes(
  fetchImpl: typeof fetch,
  url: string,
  headers: Record<string, string>,
  request: ModelAssetRequestOptions,
  modelId: string,
  file: string,
  transport: ModelAssetTransport = {},
): Promise<ArrayBuffer> {
  const signal = request.signal;
  const context = `${modelId}/${file}`;
  const cacheName = request.cacheName ?? DEFAULT_MODEL_CACHE_NAME;
  const cacheKey = transport.cacheKey ?? url;
  const cache = request.cache === false ? null : await openModelCache(cacheName);
  throwIfAborted(signal);
  if (cache !== null) {
    try {
      const cached = await cache.match(cacheKey);
      if (cached !== undefined) {
        const buffer = await cached.arrayBuffer();
        try {
          await verifyModelAssetBytes(
            new Uint8Array(buffer),
            request.expectedSha256,
            request.expectedSize,
            transport.direct === true
              ? { context, modelId, file }
              : { plainError: true },
          );
          request.onProgress?.(buffer.byteLength, buffer.byteLength);
          return buffer;
        } catch {
          await cache.delete(cacheKey).catch(() => undefined);
        }
      }
    } catch {
      // Cache Storage failures fall back to the network.
    }
  }
  throwIfAborted(signal);
  transport.beforeNetwork?.();
  let response: Response;
  try {
    response = await fetchImpl(url, {
      ...transport.fetchInit,
      ...(Object.keys(headers).length === 0 ? {} : { headers }),
      signal,
    });
  } catch (error) {
    if (signal?.aborted === true) throw abortError(signal);
    if (error instanceof ModelAssetError || isAbortedError(error)) throw error;
    if (transport.direct !== true) throw error;
    const detail = error instanceof Error ? error.message : String(error);
    throw new ModelAssetError(
      `model asset ${context} network request failed: ${detail}; check connectivity or configure a mirror`,
      { code: "network", modelId, file, cause: error },
    );
  }
  if (!response.ok) {
    const status = response.status;
    if (transport.direct !== true) {
      const error = new Error(
        `model asset ${modelId}/${file} request failed with HTTP ${status}`,
      );
      error.name =
        status === 401 || status === 403 ? "NotAllowedError" : "Error";
      throw error;
    }
    if (status === 404) {
      throw new ModelAssetError(
        `model asset ${context} was not found (HTTP 404); check the model catalog or configure a mirror`,
        { code: "not_found", status, modelId, file },
      );
    }
    if (status === 429) {
      const retryAfterMs = parseRetryAfter(response.headers.get("retry-after"));
      throw new ModelAssetError(
        `model asset ${context} was rate limited (HTTP 429); retry later or configure a mirror`,
        {
          code: "rate_limited",
          status,
          modelId,
          file,
          ...(retryAfterMs === undefined ? {} : { retryAfterMs }),
        },
      );
    }
    throw new ModelAssetError(
      `model asset ${context} request failed with HTTP ${status}`,
      {
        code: status === 401 || status === 403 ? "unauthorized" : "http_error",
        status,
        modelId,
        file,
      },
    );
  }
  const sizeMismatch = (actual: number): Error => {
    if (transport.direct === true) {
      return new ModelAssetError(
        `model asset size mismatch for ${context}: expected ${request.expectedSize} bytes, got ${actual}`,
        { code: "size_mismatch", modelId, file },
      );
    }
    return new Error(
      `model asset size mismatch: expected ${request.expectedSize} bytes, got ${actual}`,
    );
  };
  const headerLength = Number.parseInt(response.headers.get("content-length") ?? "", 10);
  if (
    request.expectedSize !== undefined &&
    Number.isFinite(headerLength) &&
    headerLength > request.expectedSize
  ) {
    await response.body?.cancel().catch(() => undefined);
    throw sizeMismatch(headerLength);
  }
  const total =
    Number.isFinite(headerLength) && headerLength > 0 ? headerLength : request.expectedSize;
  let buffer: ArrayBuffer;
  if (response.body === null) {
    buffer = await response.arrayBuffer();
    request.onProgress?.(buffer.byteLength, total);
  } else {
    const reader = response.body.getReader();
    const chunks: Uint8Array[] = [];
    let loaded = 0;
    try {
      for (;;) {
        throwIfAborted(signal);
        const { done, value } = await reader.read();
        if (done) break;
        if (value !== undefined) {
          loaded += value.byteLength;
          if (request.expectedSize !== undefined && loaded > request.expectedSize) {
            await reader.cancel().catch(() => undefined);
            throw sizeMismatch(loaded);
          }
          chunks.push(value);
          request.onProgress?.(loaded, total);
        }
      }
    } catch (error) {
      await reader.cancel().catch(() => undefined);
      if (signal?.aborted === true) throw abortError(signal);
      if (
        transport.direct !== true ||
        error instanceof ModelAssetError ||
        isAbortedError(error)
      ) {
        throw error;
      }
      const detail = error instanceof Error ? error.message : String(error);
      throw new ModelAssetError(
        `model asset ${context} download failed: ${detail}; check connectivity or configure a mirror`,
        { code: "network", modelId, file, cause: error },
      );
    }
    const bytes = new Uint8Array(loaded);
    let offset = 0;
    for (const chunk of chunks) {
      bytes.set(chunk, offset);
      offset += chunk.byteLength;
    }
    buffer = bytes.buffer;
  }
  throwIfAborted(signal);
  await verifyModelAssetBytes(
    new Uint8Array(buffer),
    request.expectedSha256,
    request.expectedSize,
    transport.direct === true ? { context, modelId, file } : { plainError: true },
  );
  if (cache !== null) {
    try {
      await cache.put(
        cacheKey,
        new Response(buffer.slice(0), {
          headers: { "Content-Type": "application/octet-stream" },
        }),
      );
    } catch {
      // Cache Storage quota or availability is best-effort.
    }
  }
  return buffer;
}

/** Opt in to persistent browser storage for cached model files. */
export async function requestPersistentModelStorage(): Promise<boolean> {
  const navigatorLike = globalThis.navigator as
    | { storage?: { persist?: () => Promise<boolean> } }
    | undefined;
  const storage = navigatorLike?.storage;
  if (storage === undefined || typeof storage.persist !== "function") {
    return false;
  }
  const persist = storage.persist;
  try {
    return (await persist.call(storage)) === true;
  } catch {
    return false;
  }
}

function findCatalogAsset(
  entry: ModelCatalogEntry,
  path: string,
): ModelCatalogAsset | undefined {
  return entry.files.find((file) => {
    if (file.name === path || file.downloadName === path) return true;
    try {
      return new URL(file.url).pathname.endsWith(`/${path}`);
    } catch {
      return false;
    }
  });
}

function mirrorAssetUrl(baseUrl: string, asset: ModelCatalogAsset): string {
  const file = asset.downloadName ?? asset.name;
  const base = baseUrl.replace(/\/+$/, "");
  if (base.includes("{file}")) {
    return base.replaceAll("{file}", encodeURIComponent(file));
  }
  return `${base}/${encodeURIComponent(file)}`;
}

/** Direct public-host model asset resolver; sends no sap credentials or custom headers. */
export function createDirectAssetResolver(
  modelId: string,
  config: DirectAssetResolverConfig = globalThis.fetch,
): LocalModelAssetResolver {
  const options: DirectAssetResolverOptions =
    typeof config === "function" ? { fetch: config } : config;
  const fetchImpl = options.fetch ?? globalThis.fetch;
  const catalog = options.catalog ?? MODEL_CATALOG;
  const entry = catalog.find((model) => model.id === modelId);
  if (entry === undefined) {
    throw new ModelAssetError(`unknown direct-download model '${modelId}'`, {
      code: "unknown_asset",
      modelId,
    });
  }
  let persistPromise: Promise<boolean> | undefined;
  const sourceUrlsFor = (asset: ModelCatalogAsset): string[] => {
    const customBase =
      typeof options.baseUrl === "string"
        ? [options.baseUrl]
        : options.baseUrl !== undefined && options.baseUrl.length > 0
          ? [...options.baseUrl]
          : [];
    const urls =
      customBase.length > 0
        ? customBase.map((base) => mirrorAssetUrl(base, asset))
        : [asset.url];
    for (const mirror of options.mirrors ?? []) {
      urls.push(mirrorAssetUrl(mirror, asset));
    }
    return [...new Set(urls)];
  };
  const requireAsset = (path: string): ModelCatalogAsset => {
    const asset = findCatalogAsset(entry, path);
    if (asset !== undefined) return asset;
    throw new ModelAssetError(
      `model '${modelId}' has no catalog asset '${path}'`,
      { code: "unknown_asset", modelId, file: path },
    );
  };
  return {
    async url(path: string): Promise<string> {
      const asset = requireAsset(path);
      return sourceUrlsFor(asset)[0]!;
    },
    async bytes(path: string, request: ModelAssetRequestOptions = {}): Promise<ArrayBuffer> {
      const asset = requireAsset(path);
      const signal = request.signal;
      throwIfAborted(signal);
      if (options.persist === true) {
        persistPromise ??= requestPersistentModelStorage();
        await persistPromise;
        throwIfAborted(signal);
      }
      const maxRetries = Math.max(0, Math.floor(options.maxRetries ?? 3));
      const retryDelayMs = Math.max(0, options.retryDelayMs ?? 1000);
      const sleep = options.sleep ?? abortableSleep;
      const callerOnProgress = request.onProgress;
      const runtimeSize = asset.runtimeSizeBytes;
      const reportProgress =
        callerOnProgress === undefined
          ? undefined
          : asset.compression === "gzip" && runtimeSize !== undefined
            ? (loaded: number, total: number | undefined): void => {
                const compressedTotal =
                  total !== undefined && total > 0 ? total : asset.sizeBytes;
                const mapped =
                  compressedTotal > 0
                    ? Math.min(runtimeSize, Math.round((loaded / compressedTotal) * runtimeSize))
                    : 0;
                callerOnProgress(mapped, runtimeSize);
              }
            : callerOnProgress;
      const baseRequest: ModelAssetRequestOptions = {
        ...request,
        cache: request.cache ?? options.cache,
        cacheName: request.cacheName ?? options.cacheName,
        expectedSha256: asset.sha256,
        expectedSize: asset.sizeBytes,
        ...(reportProgress === undefined ? {} : { onProgress: reportProgress }),
      };
      const transport: ModelAssetTransport = {
        direct: true,
        cacheKey: asset.url,
        fetchInit: { credentials: "omit", mode: "cors" },
        beforeNetwork: () => {
          const online = (globalThis.navigator as { onLine?: boolean } | undefined)?.onLine;
          if (online === false) {
            throw new ModelAssetError(
              `model asset ${modelId}/${path} cannot be downloaded offline and is not in Cache Storage; reconnect or configure a mirror`,
              { code: "offline", modelId, file: path },
            );
          }
        },
      };
      let raw: ArrayBuffer | undefined;
      let lastError: unknown;
      for (const sourceUrl of sourceUrlsFor(asset)) {
        let attempt = 0;
        for (;;) {
          throwIfAborted(signal);
          try {
            raw = await fetchModelAssetBytes(
              fetchImpl,
              sourceUrl,
              {},
              baseRequest,
              modelId,
              path,
              transport,
            );
            break;
          } catch (error) {
            if (signal?.aborted === true) throw abortError(signal);
            if (isAbortedError(error)) throw error;
            if (
              error instanceof ModelAssetError &&
              error.code === "rate_limited" &&
              attempt < maxRetries
            ) {
              const delayMs = error.retryAfterMs ?? retryDelayMs * 2 ** attempt;
              attempt += 1;
              await sleep(delayMs, signal);
              continue;
            }
            lastError = error;
            break;
          }
        }
        if (raw !== undefined) break;
      }
      if (raw === undefined) {
        if (lastError instanceof Error) throw lastError;
        throw new ModelAssetError(`model asset ${modelId}/${path} could not be downloaded`, {
          code: "network",
          modelId,
          file: path,
        });
      }
      let bytes: Uint8Array = new Uint8Array(raw);
      if (asset.compression === "gzip") {
        if (asset.runtimeSha256 === undefined || asset.runtimeSizeBytes === undefined) {
          throw new ModelAssetError(
            `model asset ${modelId}/${path} catalog is missing unpacked checksum metadata`,
            { code: "decompression_failed", modelId, file: path },
          );
        }
        bytes = await decompressGzipAsset(bytes, `${modelId}/${path}`);
        await verifyModelAssetBytes(
          bytes,
          asset.runtimeSha256,
          asset.runtimeSizeBytes,
          { label: "model asset unpacked", context: `${modelId}/${path}`, modelId, file: path },
        );
      }
      if (request.expectedSha256 !== undefined || request.expectedSize !== undefined) {
        await verifyModelAssetBytes(
          bytes,
          request.expectedSha256,
          request.expectedSize,
          { context: `${modelId}/${path}`, modelId, file: path },
        );
      }
      throwIfAborted(signal);
      return bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer;
    },
  };
}

/** Server-proxied model asset resolver; keeps CSP locked down and caches client-side. */
export function createProxyAssetResolver(
  baseUrl: string,
  modelId: string,
  config: ProxyAssetResolverConfig = globalThis.fetch,
): LocalModelAssetResolver {
  const options: ProxyAssetResolverOptions =
    typeof config === "function" ? { fetch: config } : config;
  const fetchImpl = options.fetch ?? globalThis.fetch;
  const root = baseUrl.replace(/\/+$/, "");
  const requestHeaders = async (): Promise<Record<string, string>> => {
    const headers: Record<string, string> = {};
    if (options.credentials?.getHeaders !== undefined) {
      Object.assign(headers, await options.credentials.getHeaders());
    }
    let token: string | undefined;
    if (options.credentials?.getAccessToken !== undefined) {
      token = await options.credentials.getAccessToken();
    }
    if (token && headers.Authorization === undefined && headers.authorization === undefined) {
      headers.Authorization = `Bearer ${token}`;
    }
    if (typeof options.headers === "function") {
      Object.assign(headers, await options.headers());
    } else if (options.headers !== undefined) {
      Object.assign(headers, options.headers);
    }
    return headers;
  };
  const assetUrl = (path: string): string =>
    `${root}/v1/models/${encodeURIComponent(modelId)}/files/${encodeURIComponent(path)}`;
  return {
    url(path: string): Promise<string> {
      return Promise.resolve(assetUrl(path));
    },
    async bytes(path: string, request: ModelAssetRequestOptions = {}): Promise<ArrayBuffer> {
      return fetchModelAssetBytes(
        fetchImpl,
        assetUrl(path),
        await requestHeaders(),
        {
          ...request,
          cache: request.cache ?? options.cache,
          cacheName: request.cacheName ?? options.cacheName,
        },
        modelId,
        path,
      );
    },
  };
}

async function downloadModelAssets(
  assets: LocalModelAssetResolver,
  modelId: string,
  files: readonly PinnedModelFile[],
  options: BuiltInLoaderOptions,
): Promise<Map<string, Uint8Array>> {
  const validate = options.validateChecksums ?? true;
  const bytesTotal = files.every((file) => file.sizeBytes !== undefined)
    ? files.reduce((sum, file) => sum + file.sizeBytes, 0)
    : undefined;
  const result = new Map<string, Uint8Array>();
  let completedBytes = 0;
  for (let index = 0; index < files.length; index++) {
    const file = files[index]!;
    throwIfAborted(options.signal);
    const report = (
      loaded: number,
      total: number | undefined,
      filesDone: number,
    ): void => {
      const bytesLoaded = completedBytes + loaded;
      const knownTotal = bytesTotal;
      options.onDownloadProgress?.({
        modelId,
        file: file.name,
        loaded,
        ...(total === undefined ? {} : { total }),
        bytesLoaded,
        ...(knownTotal === undefined ? {} : { bytesTotal: knownTotal }),
        ...(knownTotal === undefined
          ? {}
          : { fraction: knownTotal === 0 ? 1 : Math.min(1, bytesLoaded / knownTotal) }),
        filesLoaded: filesDone,
        filesTotal: files.length,
      });
    };
    report(0, file.sizeBytes, index);
    let buffer: ArrayBuffer;
    const request: ModelAssetRequestOptions = {
      signal: options.signal,
      onProgress: (loaded, total) => report(loaded, total, index),
      ...(validate
        ? { expectedSha256: file.sha256, expectedSize: file.sizeBytes }
        : {}),
      ...(options.cache === undefined ? {} : { cache: options.cache }),
      ...(options.cacheName === undefined ? {} : { cacheName: options.cacheName }),
      modelId,
      file: file.name,
    };
    if (assets.bytes !== undefined) {
      buffer = await assets.bytes(file.name, request);
    } else {
      const url = await assets.url(file.name);
      buffer = await fetchModelAssetBytes(
        globalThis.fetch,
        url,
        {},
        request,
        modelId,
        file.name,
      );
    }
    throwIfAborted(options.signal);
    const bytes = new Uint8Array(buffer);
    if (validate) {
      await verifyModelAssetBytes(bytes, file.sha256, file.sizeBytes);
    }
    result.set(file.name, bytes);
    report(bytes.byteLength, bytes.byteLength, index + 1);
    completedBytes += bytes.byteLength;
  }
  return result;
}

interface PcmWindowState {
  chunks: Float32Array[];
  sampleCount: number;
  startMs: number;
  draftId: string;
  revision: number;
  lastEmitSamples: number;
  language?: string;
}

interface WindowTranscriptionContext {
  startMs: number;
  endMs: number;
  language?: string;
}

type WindowProcessor = (
  samples: Float32Array,
  context: WindowTranscriptionContext,
) => Promise<{ text: string; language?: string }>;

function concatSamples(chunks: readonly Float32Array[], sampleCount: number): Float32Array {
  if (chunks.length === 1 && chunks[0]!.length === sampleCount) return chunks[0]!;
  const samples = new Float32Array(sampleCount);
  let offset = 0;
  for (const chunk of chunks) {
    samples.set(chunk, offset);
    offset += chunk.length;
  }
  return samples;
}

function resetWindowState(state: PcmWindowState, startMs: number): void {
  state.chunks = [];
  state.sampleCount = 0;
  state.startMs = startMs;
  state.draftId = crypto.randomUUID();
  state.revision = 0;
  state.lastEmitSamples = 0;
}

function createWindowedTranscriber(
  processor: WindowProcessor,
  options: { windowMs: number; minUpdateMs: number },
): LocalTranscriberInstance {
  const windowSamples = Math.max(1, Math.round((options.windowMs / 1000) * 16_000));
  const minUpdateSamples = Math.max(1, Math.round((options.minUpdateMs / 1000) * 16_000));
  const states = new Map<string, PcmWindowState>();
  const stateFor = (key: string, startMs: number): PcmWindowState => {
    let state = states.get(key);
    if (state === undefined) {
      state = {
        chunks: [],
        sampleCount: 0,
        startMs,
        draftId: crypto.randomUUID(),
        revision: 0,
        lastEmitSamples: 0,
      };
      states.set(key, state);
    }
    return state;
  };
  const updateFor = (
    state: PcmWindowState,
    result: { text: string; language?: string },
    context: { startMs: number; endMs: number; final: boolean; frame: LocalPcmFrame },
  ): LocalTranscriptUpdate => {
    state.revision += 1;
    return {
      draftId: state.draftId,
      revision: state.revision,
      text: result.text,
      startMs: context.startMs,
      endMs: context.endMs,
      final: context.final,
      streamId: context.frame.streamId,
      channelIndex: context.frame.channelIndex,
      ...(result.language !== undefined && result.language.length > 0
        ? { language: result.language }
        : {}),
    };
  };
  const finalizeStates = async function* (
    keys: Iterable<string>,
    fallbackLanguage: string | undefined,
    signal?: AbortSignal,
  ): AsyncGenerator<LocalTranscriptUpdate> {
    for (const key of keys) {
      if (signal?.aborted) return;
      const state = states.get(key);
      if (state === undefined || state.sampleCount === 0) continue;
      const parts = key.split(":");
      const frame: LocalPcmFrame = {
        samples: new Float32Array(0),
        sampleRate: 16_000,
        startMs: state.startMs,
        endMs: state.startMs + state.sampleCount / 16,
        streamId: Number(parts[0] ?? 0),
        channelIndex: Number(parts[1] ?? 0),
      };
      const samples = concatSamples(state.chunks, state.sampleCount);
      const endMs = state.startMs + state.sampleCount / 16;
      const result = await processor(samples, {
        startMs: state.startMs,
        endMs,
        language: state.language ?? fallbackLanguage,
      });
      if (signal?.aborted) return;
      if (result.text.trim().length > 0) {
        yield updateFor(state, result, {
          startMs: state.startMs,
          endMs,
          final: true,
          frame,
        });
      }
      resetWindowState(state, endMs);
    }
  };
  return {
    async *transcribe(input) {
      const touched = new Set<string>();
      for await (const frame of input.frames) {
        if (input.signal?.aborted) return;
        if (frame.samples.length === 0) continue;
        const key = `${frame.streamId}:${frame.channelIndex}`;
        touched.add(key);
        const state = stateFor(key, frame.startMs);
        state.language = input.language;
        let offset = 0;
        while (offset < frame.samples.length) {
          if (input.signal?.aborted) return;
          if (state.sampleCount === 0) state.startMs = frame.startMs + offset / 16;
          const space = windowSamples - state.sampleCount;
          const count = Math.min(space, frame.samples.length - offset);
          state.chunks.push(frame.samples.slice(offset, offset + count));
          state.sampleCount += count;
          offset += count;
          const endMs = state.startMs + state.sampleCount / 16;
          if (state.sampleCount >= windowSamples) {
            const samples = concatSamples(state.chunks, state.sampleCount);
            const result = await processor(samples, {
              startMs: state.startMs,
              endMs,
              language: input.language,
            });
            if (input.signal?.aborted) return;
            if (result.text.trim().length > 0) {
              yield updateFor(state, result, {
                startMs: state.startMs,
                endMs,
                final: true,
                frame,
              });
            }
            resetWindowState(state, endMs);
          } else if (
            state.sampleCount >= minUpdateSamples &&
            state.sampleCount - state.lastEmitSamples >= minUpdateSamples
          ) {
            const samples = concatSamples(state.chunks, state.sampleCount);
            const result = await processor(samples, {
              startMs: state.startMs,
              endMs,
              language: input.language,
            });
            if (input.signal?.aborted) return;
            state.lastEmitSamples = state.sampleCount;
            if (result.text.trim().length > 0) {
              yield updateFor(state, result, {
                startMs: state.startMs,
                endMs,
                final: false,
                frame,
              });
            }
          }
        }
      }
      if (input.finalizeOnEnd === false) return;
      yield* finalizeStates(touched, input.language, input.signal);
    },
    flush() {
      return finalizeStates(states.keys(), undefined);
    },
    close() {
      states.clear();
    },
  };
}

async function importRuntimeModule(specifier: string): Promise<unknown> {
  return (await import(/* webpackIgnore: true */ /* @vite-ignore */ specifier)) as unknown;
}

interface CactusWhistleSession {
  transcribe(
    audio: Float32Array,
    options?: { language?: string; wordTimestamps?: boolean },
  ): Promise<{ text?: string; language?: string }>;
  close?: () => void | Promise<void>;
}

interface CactusRuntime {
  createWhistle?: (options: Record<string, unknown>) => Promise<CactusWhistleSession>;
}

const WHISTLE_LANGUAGES = new Set(["en", "de", "fr", "es", "it", "nl", "pl"]);

function normalizeWhistleLanguage(language?: string): string | undefined {
  if (language === undefined) return undefined;
  const base = language.toLowerCase().split("-")[0]!;
  return WHISTLE_LANGUAGES.has(base) ? base : undefined;
}

export async function loadCactusWhistle(
  assets: LocalModelAssetResolver,
  options: BuiltInLoaderOptions = {},
): Promise<LocalTranscriberInstance> {
  const runtime = (options.runtime ??
    (await importRuntimeModule("cactus-needle/browser"))) as CactusRuntime;
  if (typeof runtime.createWhistle !== "function") {
    throw new Error("Cactus Whistle runtime did not expose createWhistle");
  }
  const files = await downloadModelAssets(
    assets,
    "cactus-whistle",
    PINNED_MODEL_FILES["cactus-whistle"]!,
    options,
  );
  const model = files.get("whistle.cact")!;
  files.clear();
  const whistle = await runtime.createWhistle({
    model,
    modelSha256: PINNED_MODEL_FILES["cactus-whistle"]![0]!.sha256,
    cache: options.cache ?? true,
    ...(options.signal === undefined ? {} : { abortSignal: options.signal }),
  });
  const windowed = createWindowedTranscriber(
    async (samples, context) => {
      const language = normalizeWhistleLanguage(context.language);
      const result = await whistle.transcribe(
        samples,
        language === undefined ? {} : { language },
      );
      return {
        text: result.text ?? "",
        ...(result.language === undefined ? {} : { language: result.language }),
      };
    },
    {
      windowMs: options.windowMs ?? 25_000,
      minUpdateMs: options.minUpdateMs ?? 1_000,
    },
  );
  let closed = false;
  return {
    transcribe(input) {
      if (closed) throw new Error("Cactus Whistle session is closed");
      return windowed.transcribe(input);
    },
    flush() {
      return windowed.flush!();
    },
    async close() {
      if (closed) return;
      closed = true;
      await windowed.close?.();
      await whistle.close?.();
    },
  };
}

interface MoonshineLine {
  id?: unknown;
  text?: string;
  startTime?: number;
  duration?: number;
  isComplete?: boolean;
}

interface MoonshineTranscript {
  lines?: readonly MoonshineLine[];
}

interface MoonshineStream {
  start?: () => void;
  addAudio(audio: Float32Array, sampleRate: number): void;
  transcribe(flags?: number): MoonshineTranscript;
  close?: () => void;
}

interface MoonshineTranscriber {
  createStream?: (options?: { updateInterval?: number }) => MoonshineStream;
  transcribe?: (audio: Float32Array, options?: { sampleRate?: number }) => MoonshineTranscript;
  close?: () => void;
}

interface MoonshineRuntime {
  ModelArch?: { TinyStreaming?: number; SmallStreaming?: number };
  TranscribeFlags?: { ForceUpdate?: number };
  Transcriber?: {
    load?: (options: Record<string, unknown>) => Promise<MoonshineTranscriber>;
  };
}

export async function loadMoonshineModel(
  model: "tiny" | "small",
  assets: LocalModelAssetResolver,
  options: BuiltInLoaderOptions = {},
): Promise<LocalTranscriberInstance> {
  const runtime = (options.runtime ??
    (await importRuntimeModule("@moonshine-ai/moonshine-wasm"))) as MoonshineRuntime;
  const Transcriber = runtime.Transcriber;
  if (typeof Transcriber?.load !== "function") {
    throw new Error("Moonshine runtime did not expose Transcriber.load");
  }
  const modelId = `moonshine-${model}`;
  const files = await downloadModelAssets(
    assets,
    modelId,
    PINNED_MODEL_FILES[modelId]!,
    options,
  );
  const modelArch =
    model === "tiny"
      ? (runtime.ModelArch?.TinyStreaming ?? 2)
      : (runtime.ModelArch?.SmallStreaming ?? 4);
  const transcriber = await Transcriber.load({
    files: Object.fromEntries(files),
    modelArch,
  });
  files.clear();
  const stream =
    typeof transcriber.createStream === "function"
      ? transcriber.createStream({ updateInterval: 0.5 })
      : null;
  stream?.start?.();
  const revisions = new Map<string, { revision: number; text: string; final: boolean }>();
  const collectLines = (
    transcript: MoonshineTranscript,
    frame: LocalPcmFrame,
  ): LocalTranscriptUpdate[] => {
    const updates: LocalTranscriptUpdate[] = [];
    for (const line of transcript.lines ?? []) {
      const text = typeof line.text === "string" ? line.text : "";
      if (text.trim().length === 0) continue;
      const startSeconds = typeof line.startTime === "number" ? line.startTime : 0;
      const durationSeconds = typeof line.duration === "number" ? line.duration : 0;
      const key = String(line.id ?? `${startSeconds}:${text}`);
      const final = line.isComplete === true;
      const previous = revisions.get(key);
      if (previous !== undefined && previous.text === text && previous.final === final) {
        continue;
      }
      const revision = (previous?.revision ?? 0) + 1;
      revisions.set(key, { revision, text, final });
      updates.push({
        draftId: `moonshine-${key}`,
        revision,
        text,
        startMs: Math.max(0, Math.round(startSeconds * 1000)),
        endMs: Math.max(0, Math.round((startSeconds + durationSeconds) * 1000)),
        final,
        streamId: frame.streamId,
        channelIndex: frame.channelIndex,
      });
    }
    return updates;
  };
  let lastFrame: LocalPcmFrame | null = null;
  let pendingForceUpdate = false;
  const forceUpdate = (signal?: AbortSignal): LocalTranscriptUpdate[] => {
    if (signal?.aborted || stream === null || lastFrame === null || !pendingForceUpdate) return [];
    pendingForceUpdate = false;
    const transcript = stream.transcribe(runtime.TranscribeFlags?.ForceUpdate ?? 1);
    return collectLines(transcript, lastFrame);
  };
  let closed = false;
  return {
    async *transcribe(input) {
      if (closed) throw new Error("Moonshine transcriber is closed");
      for await (const frame of input.frames) {
        if (input.signal?.aborted) return;
        lastFrame = frame;
        pendingForceUpdate = true;
        let transcript: MoonshineTranscript;
        if (stream !== null) {
          stream.addAudio(frame.samples, 16_000);
          transcript = stream.transcribe();
        } else if (typeof transcriber.transcribe === "function") {
          transcript = transcriber.transcribe(frame.samples, { sampleRate: 16_000 });
        } else {
          throw new Error("Moonshine runtime did not expose streaming or transcribe");
        }
        for (const update of collectLines(transcript, frame)) yield update;
      }
      if (input.finalizeOnEnd === false) return;
      for (const update of forceUpdate(input.signal)) yield update;
    },
    async *flush() {
      if (closed) return;
      for (const update of forceUpdate()) yield update;
    },
    close() {
      if (closed) return;
      closed = true;
      try {
        stream?.close?.();
      } finally {
        transcriber.close?.();
        revisions.clear();
      }
    },
  };
}

interface ParakeetResult {
  text?: string;
}

interface ParakeetSession {
  release?: () => void | Promise<void>;
}

interface ParakeetModelInstance {
  transcribeLongAudio(
    audio: Float32Array,
    sampleRate: number,
    options?: { returnTimestamps?: boolean; timeOffset?: number },
  ): Promise<ParakeetResult>;
  close?: () => void;
  dispose?: () => void;
  clearIncrementalCache?: () => void;
  resetMelCache?: () => void;
  encoderSession?: ParakeetSession;
  joinerSession?: ParakeetSession;
  decoderSession?: ParakeetSession;
}

interface ParakeetRuntime {
  fromUrls?: (options: Record<string, unknown>) => Promise<ParakeetModelInstance>;
}

export async function loadParakeetModel(
  assets: LocalModelAssetResolver,
  options: BuiltInLoaderOptions = {},
): Promise<LocalTranscriberInstance> {
  const runtime = (options.runtime ??
    (await importRuntimeModule("parakeet.js"))) as ParakeetRuntime;
  if (typeof runtime.fromUrls !== "function") {
    throw new Error("parakeet.js runtime did not expose fromUrls");
  }
  const files = await downloadModelAssets(
    assets,
    "parakeet-v3",
    PINNED_MODEL_FILES["parakeet-v3"]!,
    options,
  );
  const blobUrls: string[] = [];
  const blobUrl = (name: string): string => {
    const bytes = files.get(name);
    if (bytes === undefined) throw new Error(`parakeet model file '${name}' is missing`);
    const url = URL.createObjectURL(new Blob([Uint8Array.from(bytes)], { type: "application/octet-stream" }));
    blobUrls.push(url);
    return url;
  };
  const revokeBlobs = (): void => {
    for (const url of blobUrls.splice(0)) URL.revokeObjectURL(url);
  };
  let model: ParakeetModelInstance;
  try {
    const encoderUrl = blobUrl("encoder-model.int4.onnx");
    const decoderUrl = blobUrl("decoder_joint-model.int8.onnx");
    const tokenizerUrl = blobUrl("vocab.txt");
    files.clear();
    const hasWebGpu =
      options.backend === undefined
        ? (options.hasWebGpu ?? (await detectWebGpuCapability()))
        : options.backend === "webgpu";
    const requestedBackend = options.backend ?? (hasWebGpu ? "webgpu" : "wasm");
    const config = {
      encoderUrl,
      decoderUrl,
      tokenizerUrl,
      preprocessorBackend: "js",
      backend: requestedBackend === "webgpu" ? "webgpu-hybrid" : "wasm",
      ...(options.wasmPaths === undefined ? {} : { wasmPaths: options.wasmPaths }),
    };
    try {
      model = await runtime.fromUrls(config);
    } catch (error) {
      if (requestedBackend !== "webgpu") throw error;
      model = await runtime.fromUrls({ ...config, backend: "wasm" });
    }
  } catch (error) {
    revokeBlobs();
    throw error;
  }
  const windowed = createWindowedTranscriber(
    async (samples, context) => {
      const result = await model.transcribeLongAudio(samples, 16_000, {
        returnTimestamps: true,
        timeOffset: context.startMs / 1000,
      });
      return { text: result.text ?? "" };
    },
    {
      windowMs: options.windowMs ?? 25_000,
      minUpdateMs: options.minUpdateMs ?? 1_000,
    },
  );
  let closed = false;
  return {
    transcribe(input) {
      if (closed) throw new Error("Parakeet session is closed");
      return windowed.transcribe(input);
    },
    flush() {
      return windowed.flush!();
    },
    async close() {
      if (closed) return;
      closed = true;
      await windowed.close?.();
      try {
        model.close?.();
      } catch {
        // Ignore runtime cleanup errors while releasing the rest of the model.
      }
      try {
        model.dispose?.();
      } catch {
        // Ignore runtime cleanup errors while releasing sessions.
      }
      try {
        model.clearIncrementalCache?.();
        model.resetMelCache?.();
      } catch {
        // Mel cache cleanup is best-effort.
      }
      for (const session of [
        model.encoderSession,
        model.joinerSession,
        model.decoderSession,
      ]) {
        try {
          await session?.release?.();
        } catch {
          // Release all sessions even if one release rejects.
        }
      }
      revokeBlobs();
    },
  };
}
