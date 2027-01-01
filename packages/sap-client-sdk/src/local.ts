/** Opt-in on-device transcription registry, provider interfaces, and draft gating. */

import type { CredentialProvider } from "./transport";

export type LocalLanguage = string;

export interface LocalModelDescriptor {
  id: string;
  name: string;
  languages: string[];
  detectsLanguage: boolean;
  sizeBytes?: number;
  license: string;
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
  sha256: string;
  sizeBytes: number;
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

/** Pinned asset lists mirror `config/on-device-models.json`; keep them in sync. */
export const PINNED_MODEL_FILES: Readonly<Record<string, readonly PinnedModelFile[]>> = {
  "cactus-whistle": [
    {
      name: "whistle.cact",
      sha256: "b6e02f048568ac5d01a2042556c658061e699acbc0aa2a1439f52f3d461dffeb",
      sizeBytes: 16_919_407,
    },
  ],
  "moonshine-tiny": [
    {
      name: "adapter.ort",
      sha256: "22ecc949e146c49667fda28d102d4e30749a107dc88a396292aa8f277ef1347c",
      sizeBytes: 1_319_664,
    },
    {
      name: "cross_kv.ort",
      sha256: "143a36667b8d05fd9d04e8c337b7ee121f37ef299aea6b3d82bdb3d3401950b4",
      sizeBytes: 1_287_544,
    },
    {
      name: "decoder_kv.ort",
      sha256: "8852553f312adb6c9aa4d17418015049b30f412209ee569d336548c0044627de",
      sizeBytes: 32_583_720,
    },
    {
      name: "encoder.ort",
      sha256: "a8414e1a5dedf9f2093d7680601dd8a9b0433e7020260eafe0e370ead91134ca",
      sizeBytes: 7_675_440,
    },
    {
      name: "frontend.ort",
      sha256: "271a563251f11e6311949530f8025ed4d345c5d69d4ac1efa74093779927d636",
      sizeBytes: 8_324_920,
    },
    {
      name: "streaming_config.json",
      sha256: "74fe5ddebd63b17caf59e8a3b18c17547ff7bce1642050edbb1c3962674f8950",
      sizeBytes: 509,
    },
    {
      name: "tokenizer.bin",
      sha256: "6884b35fd6377d4c4d32336a0bc152f36b64d1e45b6503683cdc238250a8472d",
      sizeBytes: 249_974,
    },
  ],
  "moonshine-small": [
    {
      name: "adapter.ort",
      sha256: "c665f742364febad597cc9ac1e0b341ffbee0e24a1466e2f3bde95e6e4771762",
      sizeBytes: 2_870_368,
    },
    {
      name: "cross_kv.ort",
      sha256: "e2d3417144e9514055ebfefe8dcc4c0a55a55adcb8530435844c75c53e352bf6",
      sizeBytes: 5_356_536,
    },
    {
      name: "decoder_kv.ort",
      sha256: "1a05465b1dd955858dfcbee039c0020fb5dd982b0f5094c34e61735d518d771b",
      sizeBytes: 81_878_600,
    },
    {
      name: "encoder.ort",
      sha256: "2d4d973e91e8aca08c51e7e7efa28a46ab265b63d809d5294d18b86bcd85b993",
      sizeBytes: 44_148_576,
    },
    {
      name: "frontend.ort",
      sha256: "d1be8145bc9ef3e8625bb7bcb7a5b2930eeb828c91d6c1897bc215d7de6f2b93",
      sizeBytes: 30_984_520,
    },
    {
      name: "streaming_config.json",
      sha256: "26f02b6afb22d60871a5efd85c3d38e569cc0ddb6c5eb6e93d3260152ae8a47a",
      sizeBytes: 512,
    },
    {
      name: "tokenizer.bin",
      sha256: "6884b35fd6377d4c4d32336a0bc152f36b64d1e45b6503683cdc238250a8472d",
      sizeBytes: 249_974,
    },
  ],
  "parakeet-v3": [
    {
      name: "encoder-model.int4.onnx",
      sha256: "df4f1e5ff7a3af4e9d4b7078055164b11005e5d8a4c100e67f583c23975f7a31",
      sizeBytes: 390_929_172,
    },
    {
      name: "decoder_joint-model.int8.onnx",
      sha256: "eea7483ee3d1a30375daedc8ed83e3960c91b098812127a0d99d1c8977667a70",
      sizeBytes: 18_202_004,
    },
    {
      name: "vocab.txt",
      sha256: "d58544679ea4bc6ac563d1f545eb7d474bd6cfa467f0a6e2c1dc1c7d37e3c35d",
      sizeBytes: 93_939,
    },
  ],
};

export function builtInModels(): LocalModelDescriptor[] {
  // Matches nvidia/parakeet-tdt-0.6b-v3's 25 European languages.
  const parakeetLanguages = [
    "en",
    "es",
    "fr",
    "de",
    "bg",
    "hr",
    "cs",
    "da",
    "nl",
    "et",
    "fi",
    "el",
    "hu",
    "it",
    "lv",
    "lt",
    "mt",
    "pl",
    "pt",
    "ro",
    "sk",
    "sl",
    "sv",
    "ru",
    "uk",
  ];
  return [
    {
      id: "cactus-whistle",
      name: "Cactus Whistle",
      languages: ["en", "fr", "es", "de", "it", "nl", "pl"],
      detectsLanguage: true,
      sizeBytes: 16_919_407,
      license: "Apache-2.0",
      capabilities: { fast: true, streaming: true },
      load: (context) => loadCactusWhistle(context.assets, loaderOptions(context)),
    },
    {
      id: "moonshine-tiny",
      name: "Moonshine Tiny Streaming",
      languages: ["en"],
      detectsLanguage: false,
      sizeBytes: 51_441_771,
      license: "MIT",
      capabilities: { fast: true, streaming: true },
      load: (context) => loadMoonshineModel("tiny", context.assets, loaderOptions(context)),
    },
    {
      id: "moonshine-small",
      name: "Moonshine Small Streaming",
      languages: ["en"],
      detectsLanguage: false,
      sizeBytes: 165_489_086,
      license: "MIT",
      capabilities: { high: true, streaming: true },
      load: (context) => loadMoonshineModel("small", context.assets, loaderOptions(context)),
    },
    {
      id: "parakeet-v3",
      name: "NVIDIA Parakeet TDT 0.6B v3",
      languages: parakeetLanguages,
      detectsLanguage: true,
      sizeBytes: 409_225_115,
      license: "CC-BY-4.0",
      capabilities: { high: true, streaming: false, webgpu: true },
      load: (context) => loadParakeetModel(context.assets, loaderOptions(context)),
    },
  ];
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
  return {
    async url(path: string): Promise<string> {
      throw new Error(`model '${model.id}' requires an asset resolver for ${path}`);
    },
  };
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

const DEFAULT_MODEL_CACHE_NAME = "sap-models-v1";

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted !== true) return;
  if (signal.reason !== undefined) throw signal.reason;
  throw new DOMException("The operation was aborted.", "AbortError");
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

async function verifyModelAssetBytes(
  bytes: Uint8Array,
  expectedSha256?: string,
  expectedSize?: number,
): Promise<void> {
  if (expectedSize !== undefined && bytes.byteLength !== expectedSize) {
    throw new Error(
      `model asset size mismatch: expected ${expectedSize} bytes, got ${bytes.byteLength}`,
    );
  }
  if (expectedSha256 !== undefined) {
    const actual = await sha256Hex(bytes);
    if (actual.toLowerCase() !== expectedSha256.toLowerCase()) {
      throw new Error(
        `model asset checksum mismatch: expected ${expectedSha256}, got ${actual}`,
      );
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

async function fetchModelAssetBytes(
  fetchImpl: typeof fetch,
  url: string,
  headers: Record<string, string>,
  request: ModelAssetRequestOptions,
  modelId: string,
  file: string,
): Promise<ArrayBuffer> {
  const signal = request.signal;
  const cacheName = request.cacheName ?? DEFAULT_MODEL_CACHE_NAME;
  const cache = request.cache === false ? null : await openModelCache(cacheName);
  if (cache !== null) {
    try {
      const cached = await cache.match(url);
      if (cached !== undefined) {
        const buffer = await cached.arrayBuffer();
        try {
          await verifyModelAssetBytes(
            new Uint8Array(buffer),
            request.expectedSha256,
            request.expectedSize,
          );
          request.onProgress?.(buffer.byteLength, buffer.byteLength);
          return buffer;
        } catch {
          await cache.delete(url).catch(() => undefined);
        }
      }
    } catch {
      // Cache Storage failures fall back to the network.
    }
  }
  throwIfAborted(signal);
  const response = await fetchImpl(url, { headers, signal });
  if (!response.ok) {
    const error = new Error(
      `model asset ${modelId}/${file} request failed with HTTP ${response.status}`,
    );
    error.name = response.status === 401 || response.status === 403 ? "NotAllowedError" : "Error";
    throw error;
  }
  const headerLength = Number.parseInt(response.headers.get("content-length") ?? "", 10);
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
          chunks.push(value);
          loaded += value.byteLength;
          request.onProgress?.(loaded, total);
        }
      }
    } catch (error) {
      await reader.cancel().catch(() => undefined);
      throw error;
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
  await verifyModelAssetBytes(new Uint8Array(buffer), request.expectedSha256, request.expectedSize);
  if (cache !== null) {
    try {
      await cache.put(
        url,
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
