/** Server-proxy model assets and recording-gated local draft sessions. */

import type { CredentialProvider } from "./transport";
import {
  LocalModelRegistry,
  LocalTranscriberInstance,
  createDirectAssetResolver,
  detectWebGpuCapability,
  fetchModelAssetBytes,
  type LocalModelAssetResolver,
  type LocalModelDescriptor,
  type LocalPcmFrame,
  type LocalProviderOptions,
  type LocalTranscriptUpdate,
  type ModelAssetRequestOptions,
  type RegistrySelection,
} from "./local-engine";

export * from "./local-engine";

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
      if (this.options.modelId !== undefined) throw error;
      const fallback = await this.loadFastFallback(registry, hasWebGpu);
      if (fallback !== null) return fallback;
      throw error;
    }
  }

  /** Try the fast model once after a model load or runtime failure. */
  public async fallbackToFastModel(): Promise<boolean> {
    if (this.options.provider !== undefined || this.options.modelId !== undefined) return false;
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
    try {
      const selection = registry.select({
        language: this.options.language,
        profile: "fast",
        hasWebGpu,
        exclude: [...this.attemptedModels],
      });
      return this.attemptedModels.has(selection.model.id) ? null : selection;
    } catch {
      return null;
    }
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
