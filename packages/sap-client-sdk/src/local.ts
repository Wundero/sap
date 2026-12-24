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
}

export interface LocalModelAssetResolver {
  /** Return a URL or bytes for a model file. Proxy mode returns server URLs. */
  url(path: string): Promise<string>;
  bytes?(path: string): Promise<ArrayBuffer>;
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
}

export interface LocalTranscriptionInput {
  frames: AsyncIterable<LocalPcmFrame>;
  language?: string;
  signal?: AbortSignal;
}

export interface LocalTranscriberInstance {
  /** Produce provisional/final text updates for incoming PCM frames. */
  transcribe(input: LocalTranscriptionInput): AsyncIterable<LocalTranscriptUpdate>;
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

export function builtInModels(): LocalModelDescriptor[] {
  const parakeetLanguages = [
    "en",
    "fr",
    "es",
    "de",
    "ar",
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
      sizeBytes: 16_900_000,
      license: "Apache-2.0",
      capabilities: { fast: true, streaming: true },
      load: ({ assets }) => loadCactusWhistle(assets),
    },
    {
      id: "moonshine-tiny",
      name: "Moonshine Tiny Streaming",
      languages: ["en", "es"],
      detectsLanguage: false,
      sizeBytes: 41_900_000,
      license: "MIT",
      capabilities: { fast: true, streaming: true },
      load: ({ assets }) => loadMoonshineModel("tiny", assets),
    },
    {
      id: "moonshine-small",
      name: "Moonshine Small Streaming",
      languages: ["en", "es"],
      detectsLanguage: false,
      license: "MIT",
      capabilities: { high: true, streaming: true },
      load: ({ assets }) => loadMoonshineModel("small", assets),
    },
    {
      id: "parakeet-v3",
      name: "NVIDIA Parakeet TDT 0.6B v3",
      languages: parakeetLanguages,
      detectsLanguage: true,
      sizeBytes: 409_000_000,
      license: "CC-BY-4.0",
      capabilities: { high: true, streaming: false, webgpu: true },
      load: ({ assets }) => loadParakeetModel(assets),
    },
  ];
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
    try {
      await this.consume(
        instance.transcribe({ frames: singleFrame(frame), language: this.options.language }),
      );
    } catch (error) {
      if (!(await this.fallbackToFastModel())) throw error;
      const fallback = this.instance!;
      await this.consume(
        fallback.transcribe({ frames: singleFrame(frame), language: this.options.language }),
      );
    }
  }

  public async transcribeFrames(frames: AsyncIterable<LocalPcmFrame>): Promise<void> {
    const instance = await this.load();
    await this.consume(instance.transcribe({ frames, language: this.options.language }));
  }

  public async close(): Promise<void> {
    await this.instance?.close?.();
    this.instance = null;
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
}

export type ProxyAssetResolverConfig = typeof fetch | ProxyAssetResolverOptions;

/** Server-proxied model asset resolver; keeps CSP locked down and caches server-side. */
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
  return {
    url(path: string): Promise<string> {
      return Promise.resolve(
        `${root}/v1/models/${encodeURIComponent(modelId)}/files/${encodeURIComponent(path)}`,
      );
    },
    async bytes(path: string): Promise<ArrayBuffer> {
      const response = await fetchImpl(
        `${root}/v1/models/${encodeURIComponent(modelId)}/files/${encodeURIComponent(path)}`,
        { headers: await requestHeaders() },
      );
      if (!response.ok) throw new Error(`model asset request failed with HTTP ${response.status}`);
      return response.arrayBuffer();
    },
  };
}

/**
 * Runtime loaders are intentionally thin because browser model packages evolve.
 * They are dynamic imports so no model runtime is pulled into the core bundle.
 */
export async function loadMoonshineModel(
  model: "tiny" | "small",
  assets: LocalModelAssetResolver,
): Promise<LocalTranscriberInstance> {
  const moduleName = "@moonshine-ai/moonshine-wasm";
  const runtime = (await import(/* webpackIgnore: true */ /* @vite-ignore */ moduleName)) as {
    Transcriber?: {
      load?: (options: Record<string, unknown>) => Promise<unknown>;
      loadFromUrls?: (urls: Record<string, string>, options?: Record<string, unknown>) => Promise<unknown>;
    };
  };
  const urls: Record<string, string> = {};
  for (const file of [
    "frontend.ort",
    "frontend.model.ort",
    "frontend.weights.ort",
    "encoder.ort",
    "adapter.ort",
    "cross_kv.ort",
    "decoder_kv.ort",
    "streaming_config.json",
    "tokenizer.bin",
  ]) {
    urls[file] = await assets.url(file);
  }
  const transcriber = runtime.Transcriber?.loadFromUrls
    ? await runtime.Transcriber.loadFromUrls(urls, { modelArch: model })
    : await runtime.Transcriber?.load?.({ model: `model/${model}`, assets: urls });
  if (transcriber === undefined) throw new Error("Moonshine runtime did not expose a loader");
  return adapterFromExternalTranscriber(transcriber);
}

export async function loadParakeetModel(
  assets: LocalModelAssetResolver,
): Promise<LocalTranscriberInstance> {
  const moduleName = "parakeet.js";
  const runtime = (await import(/* webpackIgnore: true */ /* @vite-ignore */ moduleName)) as {
    fromUrls?: (options: Record<string, unknown>) => Promise<{
      transcribe?: (pcm: Float32Array, sampleRate: number, options?: Record<string, unknown>) => Promise<{ utterance_text?: string; text?: string }>;
      transcribeLongAudio?: (pcm: Float32Array, sampleRate: number) => Promise<{ text?: string }>;
    }>;
  };
  if (!runtime.fromUrls) throw new Error("parakeet.js runtime did not expose fromUrls");
  const model = await runtime.fromUrls({
    encoderUrl: await assets.url("encoder-model.int4.onnx"),
    decoderUrl: await assets.url("decoder_joint-model.int8.onnx"),
    tokenizerUrl: await assets.url("vocab.txt"),
    preprocessorBackend: "js",
    backend: "webgpu",
  });
  return {
    async *transcribe(input) {
      for await (const frame of input.frames) {
        const result = (await model.transcribe?.(frame.samples, 16000)) ?? {};
        const text = result.utterance_text ?? result.text ?? "";
        if (text.trim()) yield { text, startMs: frame.startMs, endMs: frame.endMs };
      }
    },
  };
}

export async function loadCactusWhistle(
  assets: LocalModelAssetResolver,
): Promise<LocalTranscriberInstance> {
  const moduleName = "@cactus-compute/cactus";
  const runtime = (await import(/* webpackIgnore: true */ /* @vite-ignore */ moduleName)) as Record<string, unknown>;
  // The Cactus browser engine exposes platform-specific entry points. Resolve
  // the conventional Whisper/transcribe function when present, otherwise fail
  // clearly so automatic fallback to server live transcription can run.
  const transcribe = (runtime.transcribe ?? (runtime.Whistle as Record<string, unknown> | undefined)?.transcribe) as
    | ((audio: Float32Array, options?: Record<string, unknown>) => Promise<{ text?: string; language?: string }> | { text?: string; language?: string })
    | undefined;
  const modelUrl = await assets.url("whistle.cact");
  return {
    async *transcribe(input) {
      if (typeof transcribe !== "function") {
        throw new Error("Cactus Whistle runtime has no transcribe entry point");
      }
      for await (const frame of input.frames) {
        const result = await transcribe(frame.samples, { modelUrl, language: input.language });
        if (result.text?.trim()) {
          yield { text: result.text, startMs: frame.startMs, endMs: frame.endMs };
        }
      }
    },
  };
}

function adapterFromExternalTranscriber(transcriber: unknown): LocalTranscriberInstance {
  const candidate = transcriber as {
    transcribe?: (pcm: Float32Array, options?: Record<string, unknown>) => unknown;
    close?: () => void;
  };
  return {
    async *transcribe(input) {
      if (typeof candidate.transcribe !== "function") {
        throw new Error("model runtime did not expose transcribe");
      }
      for await (const frame of input.frames) {
        const result = await candidate.transcribe(frame.samples, { sampleRate: 16000 });
        const text =
          typeof result === "string"
            ? result
            : (result as { text?: string; utterance_text?: string } | undefined)?.text ??
              (result as { utterance_text?: string } | undefined)?.utterance_text ??
              "";
        if (text.trim()) yield { text, startMs: frame.startMs, endMs: frame.endMs };
      }
    },
    close() {
      candidate.close?.();
    },
  };
}
