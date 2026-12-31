/** Phonon 31M on-device speech synthesizer built on the optional phonon-tts runtime. */

import {
  createDirectAssetResolver,
  ModelAssetError,
  type DirectAssetResolverOptions,
  type LocalModelAssetResolver,
  type ModelDownloadProgress,
} from "./local-engine";
import {
  MODEL_CATALOG,
  catalogAssetLicense,
  type ModelCatalogAsset,
  type ModelCatalogEntry,
  type ModelCatalogVoice,
} from "./model-catalog";
import {
  SpeechSynthesisError,
  speechAbortError,
  streamSpeechSentences,
  throwIfSpeechAborted,
  type SpeechChunk,
  type SpeechCleanupConfig,
  type SpeechStreamOptions,
  type SpeechSynthesizer,
  type VoiceInfo,
} from "./speech";

export const PHONON_MODEL_ID = "phonon-31m";

export interface PhononRuntime {
  PhononTTS: {
    load(options: Record<string, unknown>): Promise<PhononTtsHandle>;
  };
}

export interface PhononTtsHandle {
  readonly sampleRate: number;
  readonly voices?: string[];
  readonly languages?: string[];
  stream(
    text: string,
    options?: { voice?: string; signal?: AbortSignal },
  ): AsyncIterable<Float32Array>;
  dispose?(): void;
}

export interface PhononLoaderOptions {
  signal?: AbortSignal;
  onDownloadProgress?: (progress: ModelDownloadProgress) => void;
  cache?: boolean;
  cacheName?: string;
  /**
   * Skip the loader's extra checksum re-verification (test seam). The default
   * #187 direct resolver still verifies catalog hashes/sizes. Defaults to true.
   */
  validateChecksums?: boolean;
  /** Override the generated catalog (test/custom model seam). */
  catalog?: readonly ModelCatalogEntry[];
  /** Override direct resolver options (mirrors, fetch, etc.). */
  resolver?: DirectAssetResolverOptions;
  /** Pre-resolved model asset resolver, for example a proxy or test double. */
  assets?: LocalModelAssetResolver;
  /** Injectable phonon-tts module (test seam or custom bundler). */
  runtime?: PhononRuntime;
  /** Generation device. Defaults to `"cpu"`; WebGPU must be requested explicitly. */
  device?: "cpu" | "webgpu" | "auto";
  quant?: "q8" | "f32";
  threads?: number | "auto";
  rewrites?: string;
  conditions?: Record<string, string | number>;
  workerUrl?: string | URL;
  wasmUrl?: string | URL;
  threadsWasmUrl?: string | URL;
  simdWasmUrl?: string | URL;
  threadsSimdWasmUrl?: string | URL;
  language?: string;
  voice?: string;
  cleanup?: SpeechCleanupConfig;
}

export function normalizeSpeechLanguage(language: string): string {
  return language.trim().toLowerCase().replace(/_/g, "-").split("-")[0] ?? "";
}

function findEntry(catalog: readonly ModelCatalogEntry[]): ModelCatalogEntry {
  const entry = catalog.find((model) => model.id === PHONON_MODEL_ID);
  if (entry === undefined) {
    throw new SpeechSynthesisError(
      `model catalog is missing built-in speech model '${PHONON_MODEL_ID}'`,
      { code: "unknown_model", model: PHONON_MODEL_ID },
    );
  }
  return entry;
}

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (subtle === undefined) {
    throw new SpeechSynthesisError("cryptography unavailable for speech model verification", {
      code: "synthesis_failed",
      model: PHONON_MODEL_ID,
    });
  }
  const digest = await subtle.digest("SHA-256", bytes as unknown as BufferSource);
  let hex = "";
  for (const value of new Uint8Array(digest)) hex += value.toString(16).padStart(2, "0");
  return hex;
}

async function verifyAssetBytes(
  bytes: Uint8Array,
  asset: ModelCatalogAsset,
  options: PhononLoaderOptions,
): Promise<void> {
  if (options.validateChecksums === false) return;
  if (bytes.byteLength !== asset.sizeBytes) {
    throw new ModelAssetError(
      `model asset size mismatch for ${PHONON_MODEL_ID}/${asset.name}: expected ${asset.sizeBytes} bytes, got ${bytes.byteLength}`,
      { code: "size_mismatch", modelId: PHONON_MODEL_ID, file: asset.name },
    );
  }
  const digest = await sha256Hex(bytes);
  if (digest.toLowerCase() !== asset.sha256.toLowerCase()) {
    throw new ModelAssetError(
      `model asset checksum mismatch for ${PHONON_MODEL_ID}/${asset.name}: expected ${asset.sha256}, got ${digest}`,
      { code: "checksum_mismatch", modelId: PHONON_MODEL_ID, file: asset.name },
    );
  }
}

function resolverOptionsFor(options: PhononLoaderOptions): DirectAssetResolverOptions {
  return {
    ...options.resolver,
    ...(options.cache === undefined ? {} : { cache: options.cache }),
    ...(options.cacheName === undefined ? {} : { cacheName: options.cacheName }),
    ...(options.catalog === undefined ? {} : { catalog: options.catalog }),
  };
}

function resolveAssets(options: PhononLoaderOptions): LocalModelAssetResolver {
  if (options.assets !== undefined) return options.assets;
  return createDirectAssetResolver(PHONON_MODEL_ID, resolverOptionsFor(options));
}

function phononFilesFor(
  entry: ModelCatalogEntry,
  quant: "q8" | "f32",
): { weightName: string; files: ModelCatalogAsset[] } {
  if (quant !== "q8" && quant !== "f32") {
    throw new SpeechSynthesisError(`unsupported speech quant '${String(quant)}'`, {
      code: "synthesis_failed",
      model: entry.id,
    });
  }
  const weightName =
    quant === "q8"
      ? entry.files.find((file) => file.name === "model.q8.gguf")?.name
      : entry.files.find((file) => file.name === "model.safetensors")?.name;
  if (weightName === undefined) {
    throw new SpeechSynthesisError(
      `speech model '${entry.id}' has no pinned ${quant} weights`,
      { code: "synthesis_failed", model: entry.id },
    );
  }
  const voiceFiles = new Set(
    (entry.voices ?? [])
      .map((voice) => voice.file)
      .filter((file): file is string => file !== undefined),
  );
  const files = entry.files.filter(
    (file) =>
      file.name === "config.json" ||
      file.name === "tokenizer.json" ||
      file.name === weightName ||
      voiceFiles.has(file.name),
  );
  return { weightName, files };
}

async function fetchPhononFiles(
  entry: ModelCatalogEntry,
  options: PhononLoaderOptions,
  files: readonly ModelCatalogAsset[] = entry.files,
): Promise<Map<string, Uint8Array>> {
  const assets = resolveAssets(options);
  const validate = options.validateChecksums ?? true;
  const bytesTotal = files.reduce((sum, file) => sum + file.sizeBytes, 0);
  let completedBytes = 0;
  const result = new Map<string, Uint8Array>();
  for (let index = 0; index < files.length; index++) {
    throwIfSpeechAborted(options.signal);
    const asset = files[index]!;
    const report = (
      loaded: number,
      total: number | undefined,
      filesDone: number,
    ): void => {
      const bytesLoaded = completedBytes + loaded;
      options.onDownloadProgress?.({
        modelId: entry.id,
        file: asset.name,
        loaded,
        ...(total === undefined ? {} : { total }),
        bytesLoaded,
        bytesTotal,
        fraction: bytesTotal === 0 ? 1 : Math.min(1, bytesLoaded / bytesTotal),
        filesLoaded: filesDone,
        filesTotal: files.length,
      });
    };
    report(0, asset.sizeBytes, index);
    const request = {
      signal: options.signal,
      onProgress: (loaded: number, total: number | undefined) => report(loaded, total, index),
      ...(validate ? { expectedSha256: asset.sha256, expectedSize: asset.sizeBytes } : {}),
      modelId: entry.id,
      file: asset.name,
    };
    let buffer: ArrayBuffer;
    if (assets.bytes !== undefined) {
      buffer = await assets.bytes(asset.name, request);
    } else {
      const url = await assets.url(asset.name);
      const response = await fetch(url, { signal: options.signal });
      if (!response.ok) {
        throw new ModelAssetError(
          `model asset ${entry.id}/${asset.name} request failed with HTTP ${response.status}`,
          { code: "http_error", status: response.status, modelId: entry.id, file: asset.name },
        );
      }
      buffer = await response.arrayBuffer();
    }
    throwIfSpeechAborted(options.signal);
    const bytes = new Uint8Array(buffer);
    await verifyAssetBytes(bytes, asset, options);
    result.set(asset.name, bytes);
    report(bytes.byteLength, bytes.byteLength, index + 1);
    completedBytes += bytes.byteLength;
  }
  return result;
}

function voiceInfo(entry: ModelCatalogEntry, voice: ModelCatalogVoice): VoiceInfo {
  const catalogVoiceLicense = {
    license: voice.license,
    attribution: voice.attribution,
    ...(voice.licenseUrl === undefined ? {} : { licenseUrl: voice.licenseUrl }),
  };
  return {
    id: voice.id,
    name: voice.name,
    language: voice.language,
    license: catalogVoiceLicense.license,
    attribution: catalogVoiceLicense.attribution,
    ...(catalogVoiceLicense.licenseUrl === undefined
      ? {}
      : { licenseUrl: catalogVoiceLicense.licenseUrl }),
    ...(voice.provisional === true ? { provisional: true } : {}),
  };
}

function defaultVoiceFor(entry: ModelCatalogEntry): ModelCatalogVoice {
  const voices = entry.voices ?? [];
  if (voices.length === 0) {
    throw new SpeechSynthesisError(`speech model '${entry.id}' has no pinned voices`, {
      code: "unsupported_voice",
      model: entry.id,
    });
  }
  const selected =
    entry.defaultVoice === undefined
      ? voices[0]!
      : voices.find((voice) => voice.id === entry.defaultVoice);
  if (selected === undefined) {
    throw new SpeechSynthesisError(
      `speech model '${entry.id}' has no voice '${entry.defaultVoice}'`,
      { code: "unsupported_voice", model: entry.id, voice: entry.defaultVoice },
    );
  }
  return selected;
}

function voiceById(
  entry: ModelCatalogEntry,
  voiceId: string | undefined,
): ModelCatalogVoice | undefined {
  if (voiceId === undefined) return defaultVoiceFor(entry);
  return entry.voices?.find((voice) => voice.id === voiceId);
}

/** Download and verify Phonon model/voice files into the resolver cache without loading the runtime. */
export async function prefetchPhonon(options: PhononLoaderOptions = {}): Promise<void> {
  const entry = findEntry(options.catalog ?? MODEL_CATALOG);
  if (options.language !== undefined) {
    const requested = normalizeSpeechLanguage(options.language);
    if (!(entry.languages ?? []).some((language) => normalizeSpeechLanguage(language) === requested)) {
      throw new SpeechSynthesisError(
        `speech model '${entry.id}' does not support language '${options.language}'`,
        { code: "unsupported_language", model: entry.id, language: options.language },
      );
    }
  }
  if (options.voice !== undefined) {
    const voice = voiceById(entry, options.voice);
    if (voice === undefined) {
      throw new SpeechSynthesisError(
        `speech model '${entry.id}' has no voice '${options.voice}'`,
        { code: "unsupported_voice", model: entry.id, voice: options.voice },
      );
    }
    if (options.language !== undefined) {
      const requested = normalizeSpeechLanguage(options.language);
      if (normalizeSpeechLanguage(voice.language) !== requested) {
        throw new SpeechSynthesisError(
          `voice '${voice.id}' speaks '${voice.language}', not '${options.language}'`,
          { code: "unsupported_voice", model: entry.id, voice: voice.id, language: options.language },
        );
      }
    }
  }
  const { files } = phononFilesFor(entry, options.quant ?? "q8");
  await fetchPhononFiles(entry, options, files);
}

async function importPhononRuntime(): Promise<PhononRuntime> {
  // Keep the optional runtime out of the SDK bundle so its worker assets stay
  // beside the installed package (same pattern as the ASR runtime loaders).
  const specifier = "phonon-tts";
  return (await import(/* webpackIgnore: true */ /* @vite-ignore */ specifier)) as PhononRuntime;
}

function blobUrlFor(bytes: Uint8Array): string {
  if (typeof URL.createObjectURL !== "function") {
    throw new SpeechSynthesisError("blob URLs are unavailable for on-device speech assets", {
      code: "synthesis_failed",
      model: PHONON_MODEL_ID,
    });
  }
  return URL.createObjectURL(new Blob([bytes.slice()]));
}

/** Load the pinned Phonon 31M synthesizer after verifying and caching its assets. */
export async function loadPhononSynthesizer(
  options: PhononLoaderOptions = {},
): Promise<SpeechSynthesizer> {
  const entry = findEntry(options.catalog ?? MODEL_CATALOG);
  const languages = [...(entry.languages ?? [])];
  const requestedLanguage =
    options.language === undefined ? (languages[0] ?? "en") : options.language;
  const normalizedLanguage = normalizeSpeechLanguage(requestedLanguage);
  if (!languages.some((language) => normalizeSpeechLanguage(language) === normalizedLanguage)) {
    throw new SpeechSynthesisError(
      `speech model '${entry.id}' does not support language '${requestedLanguage}'`,
      { code: "unsupported_language", model: entry.id, language: requestedLanguage },
    );
  }
  const selectedVoice = voiceById(entry, options.voice);
  if (selectedVoice === undefined) {
    throw new SpeechSynthesisError(
      `speech model '${entry.id}' has no voice '${options.voice}'`,
      { code: "unsupported_voice", model: entry.id, voice: options.voice },
    );
  }
  if (
    options.language !== undefined &&
    normalizeSpeechLanguage(selectedVoice.language) !== normalizedLanguage
  ) {
    throw new SpeechSynthesisError(
      `voice '${selectedVoice.id}' speaks '${selectedVoice.language}', not '${requestedLanguage}'`,
      {
        code: "unsupported_voice",
        model: entry.id,
        voice: selectedVoice.id,
        language: requestedLanguage,
      },
    );
  }
  const quant = options.quant ?? "q8";
  const { weightName, files: neededFiles } = phononFilesFor(entry, quant);
  const files = await fetchPhononFiles(entry, options, neededFiles);
  throwIfSpeechAborted(options.signal);
  const urls = new Map<string, string>();
  let handle: PhononTtsHandle | undefined;
  const revoke = (): void => {
    for (const url of urls.values()) URL.revokeObjectURL(url);
    urls.clear();
  };
  try {
    for (const [name, bytes] of files) {
      urls.set(name, blobUrlFor(bytes));
    }
    const configFile = entry.files.find((file) => file.name === "config.json");
    const tokenizerFile = entry.files.find((file) => file.name === "tokenizer.json");
    if (configFile === undefined || tokenizerFile === undefined || !files.has(weightName)) {
      throw new SpeechSynthesisError(
        `speech model '${entry.id}' needs config.json, tokenizer.json, and weights`,
        { code: "synthesis_failed", model: entry.id },
      );
    }
    const voices: Record<string, string> = {};
    for (const voice of entry.voices ?? []) {
      if (voice.file === undefined) continue;
      const url = urls.get(voice.file);
      if (url !== undefined) voices[voice.id] = url;
    }
    let runtime = options.runtime;
    if (runtime === undefined) runtime = await importPhononRuntime();
    const loadOptions: Record<string, unknown> = {
      lang: normalizedLanguage,
      quant,
      cache: false,
      device: options.device ?? "cpu",
      model: {
        weights: { [quant]: urls.get(weightName)! },
        tokenizer: urls.get(tokenizerFile.name)!,
        config: urls.get(configFile.name)!,
        voices,
        ...(selectedVoice.id === undefined ? {} : { defaultVoice: selectedVoice.id }),
      },
      voices: Object.keys(voices),
      ...(options.threads === undefined ? {} : { threads: options.threads }),
      ...(options.rewrites === undefined ? {} : { rewrites: options.rewrites }),
      ...(options.conditions === undefined ? {} : { conditions: options.conditions }),
      ...(options.workerUrl === undefined ? {} : { workerUrl: options.workerUrl }),
      ...(options.wasmUrl === undefined ? {} : { wasmUrl: options.wasmUrl }),
      ...(options.threadsWasmUrl === undefined ? {} : { threadsWasmUrl: options.threadsWasmUrl }),
      ...(options.simdWasmUrl === undefined ? {} : { simdWasmUrl: options.simdWasmUrl }),
      ...(options.threadsSimdWasmUrl === undefined
        ? {}
        : { threadsSimdWasmUrl: options.threadsSimdWasmUrl }),
    };
    const loadedHandle = await runtime.PhononTTS.load(loadOptions);
    handle = loadedHandle;
    throwIfSpeechAborted(options.signal);
    const synthesisVoices = (entry.voices ?? []).map((voice) => voiceInfo(entry, voice));
    // Respect an explicit loader/default voice, not only the catalog's first default.
    const defaultVoice = selectedVoice;
    let closed = false;
    const synthesizer: SpeechSynthesizer & {
      readonly modelId: string;
      readonly license: string;
      readonly attribution: string;
      readonly provisional?: boolean;
      readonly defaultVoice: string;
    } = {
      modelId: entry.id,
      license: entry.license,
      attribution: entry.attribution,
      ...(entry.provisional === true ? { provisional: true } : {}),
      defaultVoice: defaultVoice.id,
      languages,
      voices: synthesisVoices,
      sampleRate: loadedHandle.sampleRate > 0 ? loadedHandle.sampleRate : 24_000,
      async *stream(
        text: string | AsyncIterable<string>,
        streamOptions: SpeechStreamOptions = {},
      ): AsyncGenerator<SpeechChunk> {
        if (closed) {
          throw new SpeechSynthesisError(`speech synthesizer '${entry.id}' is closed`, {
            code: "closed",
            model: entry.id,
          });
        }
        const language =
          streamOptions.language === undefined
            ? normalizedLanguage
            : normalizeSpeechLanguage(streamOptions.language);
        if (!languages.some((entryLanguage) => normalizeSpeechLanguage(entryLanguage) === language)) {
          throw new SpeechSynthesisError(
            `speech model '${entry.id}' does not support language '${streamOptions.language}'`,
            { code: "unsupported_language", model: entry.id, language: streamOptions.language },
          );
        }
        const voice =
          streamOptions.voice === undefined
            ? defaultVoice
            : entry.voices?.find((entryVoice) => entryVoice.id === streamOptions.voice);
        if (voice === undefined) {
          throw new SpeechSynthesisError(
            `speech model '${entry.id}' has no voice '${streamOptions.voice}'`,
            { code: "unsupported_voice", model: entry.id, voice: streamOptions.voice },
          );
        }
        if (normalizeSpeechLanguage(voice.language) !== language) {
          throw new SpeechSynthesisError(
            `voice '${voice.id}' speaks '${voice.language}', not '${streamOptions.language ?? language}'`,
            {
              code: "unsupported_voice",
              model: entry.id,
              voice: voice.id,
              language: streamOptions.language ?? language,
            },
          );
        }
        const cleanup = streamOptions.cleanup ?? options.cleanup;
        let sentenceIndex = 0;
        for await (const sentence of streamSpeechSentences(text, {
          ...(cleanup === undefined ? {} : { cleanup }),
          ...(streamOptions.signal === undefined ? {} : { signal: streamOptions.signal }),
        })) {
          throwIfSpeechAborted(streamOptions.signal);
          const textId = String(sentenceIndex++);
          const stream = loadedHandle.stream(sentence, {
            voice: voice.id,
            ...(streamOptions.signal === undefined ? {} : { signal: streamOptions.signal }),
          });
          for await (const pcm of stream) {
            throwIfSpeechAborted(streamOptions.signal);
            if (pcm.length === 0) continue;
            yield {
              audio: pcm,
              sampleRate: loadedHandle.sampleRate > 0 ? loadedHandle.sampleRate : 24_000,
              text: sentence,
              textId,
            };
          }
        }
      },
      async close(): Promise<void> {
        if (closed) return;
        closed = true;
        loadedHandle.dispose?.();
      },
    };
    return synthesizer;
  } catch (error) {
    handle?.dispose?.();
    if (options.signal?.aborted === true) throw speechAbortError(options.signal);
    throw error;
  } finally {
    revoke();
  }
}

/** Licence metadata for the pinned Phonon model's files, for surfacing attribution. */
export function phononAssetLicenses(
  catalog: readonly ModelCatalogEntry[] = MODEL_CATALOG,
): Array<{ file: string; license: string; attribution: string; licenseUrl?: string }> {
  const entry = findEntry(catalog);
  return entry.files.map((file) => ({
    file: file.name,
    ...catalogAssetLicense(entry, file),
  }));
}
