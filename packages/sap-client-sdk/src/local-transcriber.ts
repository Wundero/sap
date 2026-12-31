/** Client-only transcription API: prefetch models and create local transcribers. */

import {
  PINNED_MODEL_FILES,
  LocalModelRegistry,
  createDirectAssetResolver,
  downloadModelAssets,
  type BuiltInLoaderOptions,
  type DirectAssetResolverOptions,
  type LocalModelAssetResolver,
  type LocalPcmFrame,
  type LocalTranscriptUpdate,
  type LocalTranscriptWord,
  type LocalTranscriberInstance,
  type LocalTranscriptionMode,
  type ModelDownloadProgress,
  type PinnedModelFile,
} from "./local-engine";
import type { TinyAsrBackend } from "./tinyasr-protocol";
import { planTinyAsrFiles } from "./tinyasr";

export const LOCAL_MODEL_DEFAULT_ID = "tinyasr";

export interface LocalModelSelection {
  /** Registry model id; defaults to tinyasr where it covers the language. */
  model?: string;
  /** Language code, or "auto" to detect with tinylid. */
  language?: string;
  /** Languages tinylid may choose from when language is "auto". */
  expectedLanguages?: readonly string[];
}

export interface LocalModelAssetOptions {
  /** Override model asset retrieval (defaults to pinned direct public-host downloads). */
  assets?: LocalModelAssetResolver;
  /** Options for the default direct public-host resolver. */
  direct?: DirectAssetResolverOptions;
  fetch?: typeof fetch;
  baseUrl?: string | readonly string[];
  mirrors?: readonly string[];
  cache?: boolean;
  cacheName?: string;
}

export interface PrefetchSelection extends LocalModelSelection {
  /** Same model/language options as createLocalTranscriber; terms do not affect downloads. */
  terms?: readonly string[];
  onProgress?: (progress: ModelDownloadProgress) => void;
  signal?: AbortSignal;
}

export interface PrefetchOptions extends LocalModelAssetOptions {
  registry?: LocalModelRegistry;
  onProgress?: (progress: ModelDownloadProgress) => void;
  signal?: AbortSignal;
  /** Disable pinned checksum checks (test seam). Defaults to true. */
  validateChecksums?: boolean;
}

export interface PrefetchResult {
  modelId: string;
  language?: string;
  files: string[];
  bytes: number;
}

export interface LocalTranscribeOptions {
  signal?: AbortSignal;
  /** Receives each partial/final/end-of-turn update as it is produced. */
  onUpdate?: (update: LocalTranscriptUpdate) => void;
  /** Override the recognition language for this call (defaults to the transcriber language). */
  language?: string;
  /** Additional context terms for this call (for example an always-on wake phrase). */
  terms?: readonly string[];
}

export interface LocalTranscriptionResult {
  text: string;
  words: LocalTranscriptWord[];
  language?: string;
  endOfTurn?: boolean;
  endOfTurnProbability?: number;
  updates: LocalTranscriptUpdate[];
}

export type LocalTranscriberAudio =
  | Float32Array
  | {
      samples: Float32Array;
      sampleRate?: number;
    };

export interface LocalTranscriber {
  readonly modelId: string;
  readonly language: string;
  transcribe(
    audio: LocalTranscriberAudio,
    options?: LocalTranscribeOptions,
  ): Promise<LocalTranscriptionResult>;
  transcribeStream(
    frames: AsyncIterable<LocalPcmFrame>,
    options?: LocalTranscribeOptions,
  ): AsyncIterable<LocalTranscriptUpdate>;
  /** Audio retained from the most recent call when retainAudio was requested. */
  getAudio(): Float32Array | undefined;
  close(): Promise<void>;
}

export interface LocalTranscriberOptions extends LocalModelSelection, LocalModelAssetOptions {
  terms?: readonly string[];
  /** "full" (default), "live", or "live-then-full". */
  mode?: LocalTranscriptionMode;
  /** Keep the most recent transcription audio in memory (dropped on close). */
  retainAudio?: boolean;
  registry?: LocalModelRegistry;
  onProgress?: (progress: ModelDownloadProgress) => void;
  signal?: AbortSignal;
  validateChecksums?: boolean;
  threads?: number;
  beam?: number;
  lowCpu?: boolean;
  autoDetectMs?: number;
  wasmBaseUrl?: string | URL;
  loadRuntimeAsset?: (name: string) => Promise<ArrayBuffer>;
  worker?: boolean;
  workerUrl?: string | URL;
  createBackend?: BuiltInLoaderOptions["createBackend"];
  tinyAsrBackend?: TinyAsrBackend;
  /** Additional built-in loader options (window sizes, runtime adapters, etc.). */
  loadOptions?: Record<string, unknown>;
}

function directResolverConfig(options: LocalModelAssetOptions): DirectAssetResolverOptions {
  return {
    ...options.direct,
    ...(options.fetch === undefined ? {} : { fetch: options.fetch }),
    ...(options.baseUrl === undefined ? {} : { baseUrl: options.baseUrl }),
    ...(options.mirrors === undefined ? {} : { mirrors: options.mirrors }),
    ...(options.cache === undefined ? {} : { cache: options.cache }),
    ...(options.cacheName === undefined ? {} : { cacheName: options.cacheName }),
  };
}

function resolveAssets(
  modelId: string,
  options: LocalModelAssetOptions,
): LocalModelAssetResolver {
  if (options.assets !== undefined) return options.assets;
  let resolver: LocalModelAssetResolver | undefined;
  const resolve = (): LocalModelAssetResolver => {
    resolver ??= createDirectAssetResolver(modelId, directResolverConfig(options));
    return resolver;
  };
  return {
    async url(path) {
      return resolve().url(path);
    },
    async bytes(path, request) {
      return resolve().bytes!(path, request);
    },
  };
}

function abortError(signal?: AbortSignal): unknown {
  return signal?.reason !== undefined
    ? signal.reason
    : new DOMException("The operation was aborted.", "AbortError");
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted === true) throw abortError(signal);
}

/**
 * Download the files createLocalTranscriber would use for one or more model/language
 * selections, with aggregated progress and cancellation. Prefetched files stay in
 * Cache Storage and are reused offline by later transcriptions.
 */
export async function prefetchModels(
  selection: PrefetchSelection | readonly PrefetchSelection[],
  options: PrefetchOptions = {},
): Promise<PrefetchResult[]> {
  const registry = options.registry ?? new LocalModelRegistry();
  const selections = Array.isArray(selection) ? [...selection] : [selection as PrefetchSelection];
  const results: PrefetchResult[] = [];
  for (const item of selections) {
    const signal = item.signal ?? options.signal;
    throwIfAborted(signal);
    const model = registry.select({
      modelId: item.model,
      language: item.language,
    });
    const assets = resolveAssets(model.model.id, options);
    let files: readonly PinnedModelFile[];
    if (model.model.id === "tinyasr") {
      files = planTinyAsrFiles(
        {
          language: item.language,
          ...(item.expectedLanguages === undefined
            ? {}
            : { expectedLanguages: item.expectedLanguages }),
        },
        true,
      ).files;
    } else {
      files = PINNED_MODEL_FILES[model.model.id] ?? [];
    }
    if (files.length === 0) {
      throw new Error(`local model '${model.model.id}' has no pinned files to prefetch`);
    }
    const progress = (entry: ModelDownloadProgress): void => {
      item.onProgress?.(entry);
      if (options.onProgress !== undefined && options.onProgress !== item.onProgress) {
        options.onProgress(entry);
      }
    };
    const downloaded = await downloadModelAssets(assets, model.model.id, files, {
      signal,
      onDownloadProgress: progress,
      cache: options.cache,
      cacheName: options.cacheName,
      validateChecksums: options.validateChecksums,
      ...(item.language === undefined ? {} : { language: item.language }),
      ...(item.expectedLanguages === undefined
        ? {}
        : { expectedLanguages: [...item.expectedLanguages] }),
    });
    let bytes = 0;
    for (const value of downloaded.values()) bytes += value.byteLength;
    results.push({
      modelId: model.model.id,
      ...(model.language === undefined ? {} : { language: model.language }),
      files: files.map((file) => file.name),
      bytes,
    });
  }
  return results;
}

function audioFrames(audio: LocalTranscriberAudio): AsyncIterable<LocalPcmFrame> {
  let samples: Float32Array;
  if (audio instanceof Float32Array) {
    samples = audio;
  } else {
    const sampleRate = audio.sampleRate ?? 16_000;
    if (sampleRate !== 16_000) {
      throw new Error(
        `local transcription expects 16 kHz mono audio, got ${sampleRate} Hz`,
      );
    }
    samples = audio.samples;
  }
  return (async function* () {
    const frameSamples = 1_600;
    for (let offset = 0; offset < samples.length; offset += frameSamples) {
      const chunk = samples.slice(offset, Math.min(samples.length, offset + frameSamples));
      yield {
        samples: chunk,
        sampleRate: 16_000 as const,
        startMs: Math.round((offset / 16_000) * 1000),
        endMs: Math.round(((offset + chunk.length) / 16_000) * 1000),
        streamId: 0,
        channelIndex: 0,
      };
    }
  })();
}

function concatAudio(chunks: readonly Float32Array[]): Float32Array | undefined {
  if (chunks.length === 0) return undefined;
  let total = 0;
  for (const chunk of chunks) total += chunk.length;
  const result = new Float32Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    result.set(chunk, offset);
    offset += chunk.length;
  }
  return result;
}

function wordsText(words: readonly LocalTranscriptWord[]): string {
  let text = "";
  for (const word of words) {
    if (text.length > 0 && word.join !== true) text += " ";
    text += word.text;
  }
  return text;
}

function collectResult(
  updates: readonly LocalTranscriptUpdate[],
): {
  text: string;
  words: LocalTranscriptWord[];
  language?: string;
  endOfTurn?: boolean;
  endOfTurnProbability?: number;
} {
  const finals = new Map<string, LocalTranscriptUpdate>();
  let generated = 0;
  let language: string | undefined;
  let endOfTurnProbability: number | undefined;
  for (const update of updates) {
    if (update.language !== undefined && update.language.length > 0) language = update.language;
    if (update.endOfTurn === true || update.kind === "end_of_turn") {
      endOfTurnProbability = update.endOfTurnProbability ?? endOfTurnProbability;
      continue;
    }
    if (update.replace === true) finals.clear();
    if (update.final === false || update.kind === "partial") continue;
    const key = update.draftId ?? `update-${generated++}`;
    finals.set(key, update);
  }
  const words: LocalTranscriptWord[] = [];
  const texts: string[] = [];
  for (const update of finals.values()) {
    if (update.words !== undefined && update.words.length > 0) {
      words.push(...update.words);
    } else if (update.text.trim().length > 0) {
      texts.push(update.text.trim());
    }
  }
  const wordsPart = words.length > 0 ? wordsText(words) : "";
  const text =
    wordsPart.length > 0 && texts.length > 0
      ? `${wordsPart} ${texts.join(" ")}`
      : wordsPart.length > 0
        ? wordsPart
        : texts.join(" ");
  return {
    text,
    words,
    ...(language === undefined ? {} : { language }),
    ...(endOfTurnProbability === undefined
      ? {}
      : {
          endOfTurn: endOfTurnProbability > 0.5,
          endOfTurnProbability,
        }),
  };
}

interface LocalTranscriberState {
  modelId: string;
  language: string;
  instance: LocalTranscriberInstance;
  retainAudio: boolean;
  retainedChunks: Float32Array[];
  closed: boolean;
}

export async function createLocalTranscriber(
  options: LocalTranscriberOptions = {},
): Promise<LocalTranscriber> {
  const registry = options.registry ?? new LocalModelRegistry();
  const selection = registry.select({
    modelId: options.model,
    language: options.language,
  });
  throwIfAborted(options.signal);
  const assets = resolveAssets(selection.model.id, options);
  const loadOptions: BuiltInLoaderOptions = {
    ...(options.loadOptions as Partial<BuiltInLoaderOptions> | undefined),
    ...(selection.language === undefined ? {} : { language: selection.language }),
    ...(options.terms === undefined ? {} : { terms: [...options.terms] }),
    ...(options.mode === undefined ? {} : { mode: options.mode }),
    ...(options.expectedLanguages === undefined
      ? {}
      : { expectedLanguages: [...options.expectedLanguages] }),
    ...(options.threads === undefined ? {} : { threads: options.threads }),
    ...(options.beam === undefined ? {} : { beam: options.beam }),
    ...(options.lowCpu === undefined ? {} : { lowCpu: options.lowCpu }),
    ...(options.autoDetectMs === undefined ? {} : { autoDetectMs: options.autoDetectMs }),
    ...(options.wasmBaseUrl === undefined ? {} : { wasmBaseUrl: options.wasmBaseUrl }),
    ...(options.loadRuntimeAsset === undefined
      ? {}
      : { loadRuntimeAsset: options.loadRuntimeAsset }),
    ...(options.worker === undefined ? {} : { worker: options.worker }),
    ...(options.workerUrl === undefined ? {} : { workerUrl: options.workerUrl }),
    ...(options.createBackend === undefined ? {} : { createBackend: options.createBackend }),
    ...(options.tinyAsrBackend === undefined
      ? {}
      : { tinyAsrBackend: options.tinyAsrBackend }),
    ...(options.validateChecksums === undefined
      ? {}
      : { validateChecksums: options.validateChecksums }),
    ...(options.cache === undefined ? {} : { cache: options.cache }),
    ...(options.cacheName === undefined ? {} : { cacheName: options.cacheName }),
    ...(options.signal === undefined ? {} : { signal: options.signal }),
    ...(options.onProgress === undefined
      ? {}
      : { onDownloadProgress: options.onProgress }),
  };
  const instance = await selection.model.load?.({
    language: selection.language,
    assets,
    options: loadOptions as unknown as Record<string, unknown>,
    signal: options.signal,
    onDownloadProgress: options.onProgress,
  });
  if (instance === undefined) {
    throw new Error(`local model '${selection.model.id}' has no runtime loader configured`);
  }
  const state: LocalTranscriberState = {
    modelId: selection.model.id,
    language: selection.language ?? "auto",
    instance,
    retainAudio: options.retainAudio === true,
    retainedChunks: [],
    closed: false,
  };
  const wrapFrames = (
    frames: AsyncIterable<LocalPcmFrame>,
  ): AsyncIterable<LocalPcmFrame> =>
    (async function* () {
      for await (const frame of frames) {
        if (state.retainAudio) state.retainedChunks.push(frame.samples.slice());
        yield frame;
      }
    })();

  const transcribeStream = (
    frames: AsyncIterable<LocalPcmFrame>,
    callOptions: LocalTranscribeOptions = {},
  ): AsyncIterable<LocalTranscriptUpdate> =>
    (async function* () {
      if (state.closed) throw new Error("local transcriber is closed");
      throwIfAborted(callOptions.signal);
      if (state.retainAudio) state.retainedChunks = [];
      const wrapped = wrapFrames(frames);
      const language = callOptions.language ?? state.language;
      for await (const update of state.instance.transcribe({
        frames: wrapped,
        language,
        ...(callOptions.signal === undefined ? {} : { signal: callOptions.signal }),
        ...(callOptions.terms === undefined ? {} : { terms: [...callOptions.terms] }),
        finalizeOnEnd: true,
      })) {
        throwIfAborted(callOptions.signal);
        callOptions.onUpdate?.(update);
        yield update;
      }
    })();

  return {
    modelId: state.modelId,
    language: state.language,
    async transcribe(audio, callOptions = {}) {
      if (state.closed) throw new Error("local transcriber is closed");
      throwIfAborted(callOptions.signal);
      if (state.retainAudio) state.retainedChunks = [];
      const updates: LocalTranscriptUpdate[] = [];
      const frames = wrapFrames(audioFrames(audio));
      const language = callOptions.language ?? state.language;
      for await (const update of state.instance.transcribe({
        frames,
        language,
        ...(callOptions.signal === undefined ? {} : { signal: callOptions.signal }),
        ...(callOptions.terms === undefined ? {} : { terms: [...callOptions.terms] }),
        finalizeOnEnd: true,
      })) {
        throwIfAborted(callOptions.signal);
        updates.push(update);
        callOptions.onUpdate?.(update);
      }
      const result = collectResult(updates);
      return {
        ...result,
        ...(result.language === undefined && language !== "auto"
          ? { language }
          : {}),
        updates,
      };
    },
    transcribeStream,
    getAudio() {
      if (!state.retainAudio) return undefined;
      return concatAudio(state.retainedChunks);
    },
    async close() {
      if (state.closed) return;
      state.closed = true;
      state.retainedChunks = [];
      await state.instance.close?.();
    },
  };
}
