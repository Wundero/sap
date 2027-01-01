/** Moonshine/Kokoro multilingual on-device speech synthesizer. */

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
import { normalizeSpeechLanguage } from "./phonon";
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

export const MOONSHINE_MODEL_ID = "moonshine";
const MOONSHINE_SAMPLE_RATE = 24_000;

export interface MoonshineTextToSpeech {
  language(code: string): this;
  voice(id: string): this;
  assets(assets: Map<string, Uint8Array>): this;
  load(): Promise<this>;
  synthesize(text: string): { audio: Float32Array; sampleRate: number };
  /**
   * Browser worker host created by the pinned runtime during load(). When
   * present, synthesis runs off the main thread; Node/main-thread builds fall
   * back to synthesize().
   */
  workerHost?: {
    synthesize(text: string): Promise<{ audio: Float32Array; sampleRate: number }>;
  };
  close(): void;
}

export interface MoonshineRuntime {
  TextToSpeech: new () => MoonshineTextToSpeech;
}

export interface MoonshineLoaderOptions {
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
  /** Injectable moonshine-wasm module (test seam or custom bundler). */
  runtime?: MoonshineRuntime;
  language?: string;
  voice?: string;
  cleanup?: SpeechCleanupConfig;
}

interface MoonshineSelection {
  language: string;
  voice: ModelCatalogVoice;
  files: ModelCatalogAsset[];
}

function findEntry(catalog: readonly ModelCatalogEntry[]): ModelCatalogEntry {
  const entry = catalog.find((model) => model.id === MOONSHINE_MODEL_ID);
  if (entry === undefined) {
    throw new SpeechSynthesisError(
      `model catalog is missing built-in speech model '${MOONSHINE_MODEL_ID}'`,
      { code: "unknown_model", model: MOONSHINE_MODEL_ID },
    );
  }
  return entry;
}

async function sha256Hex(bytes: Uint8Array): Promise<string> {
  const subtle = globalThis.crypto?.subtle;
  if (subtle === undefined) {
    throw new SpeechSynthesisError("cryptography unavailable for speech model verification", {
      code: "synthesis_failed",
      model: MOONSHINE_MODEL_ID,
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
  modelId: string,
  options: MoonshineLoaderOptions,
): Promise<void> {
  if (options.validateChecksums === false) return;
  if (bytes.byteLength !== asset.sizeBytes) {
    throw new ModelAssetError(
      `model asset size mismatch for ${modelId}/${asset.name}: expected ${asset.sizeBytes} bytes, got ${bytes.byteLength}`,
      { code: "size_mismatch", modelId, file: asset.name },
    );
  }
  const digest = await sha256Hex(bytes);
  if (digest.toLowerCase() !== asset.sha256.toLowerCase()) {
    throw new ModelAssetError(
      `model asset checksum mismatch for ${modelId}/${asset.name}: expected ${asset.sha256}, got ${digest}`,
      { code: "checksum_mismatch", modelId, file: asset.name },
    );
  }
}

function resolverOptionsFor(options: MoonshineLoaderOptions): DirectAssetResolverOptions {
  return {
    ...options.resolver,
    ...(options.cache === undefined ? {} : { cache: options.cache }),
    ...(options.cacheName === undefined ? {} : { cacheName: options.cacheName }),
    ...(options.catalog === undefined ? {} : { catalog: options.catalog }),
  };
}

function resolveAssets(
  entry: ModelCatalogEntry,
  options: MoonshineLoaderOptions,
): LocalModelAssetResolver {
  if (options.assets !== undefined) return options.assets;
  return createDirectAssetResolver(entry.id, resolverOptionsFor(options));
}

function resolveSelection(
  entry: ModelCatalogEntry,
  requestedLanguage: string | undefined,
  requestedVoice: string | undefined,
): MoonshineSelection {
  const languages = entry.languages ?? [];
  const voices = entry.voices ?? [];
  let voice: ModelCatalogVoice | undefined;
  if (requestedVoice !== undefined) {
    voice = voices.find((candidate) => candidate.id === requestedVoice);
    if (voice === undefined) {
      throw new SpeechSynthesisError(
        `speech model '${entry.id}' has no voice '${requestedVoice}'`,
        { code: "unsupported_voice", model: entry.id, voice: requestedVoice },
      );
    }
  }
  const language =
    requestedLanguage !== undefined
      ? normalizeSpeechLanguage(requestedLanguage)
      : voice !== undefined
        ? normalizeSpeechLanguage(voice.language)
        : normalizeSpeechLanguage(languages[0] ?? "fr");
  const languageRequest = requestedLanguage ?? language;
  if (!languages.some((entryLanguage) => normalizeSpeechLanguage(entryLanguage) === language)) {
    throw new SpeechSynthesisError(
      `speech model '${entry.id}' does not support language '${languageRequest}'`,
      { code: "unsupported_language", model: entry.id, language: languageRequest },
    );
  }
  if (voice === undefined) {
    const defaultVoice =
      entry.defaultVoice === undefined
        ? undefined
        : voices.find((candidate) => candidate.id === entry.defaultVoice);
    voice =
      (defaultVoice !== undefined &&
      normalizeSpeechLanguage(defaultVoice.language) === language
        ? defaultVoice
        : undefined) ??
      voices.find((candidate) => normalizeSpeechLanguage(candidate.language) === language);
    if (voice === undefined) {
      throw new SpeechSynthesisError(
        `speech model '${entry.id}' has no voice for language '${language}'`,
        { code: "unsupported_voice", model: entry.id, language },
      );
    }
  } else if (normalizeSpeechLanguage(voice.language) !== language) {
    throw new SpeechSynthesisError(
      `voice '${voice.id}' speaks '${voice.language}', not '${languageRequest}'`,
      {
        code: "unsupported_voice",
        model: entry.id,
        voice: voice.id,
        language: languageRequest,
      },
    );
  }

  const needed = new Map<string, ModelCatalogAsset>();
  const add = (asset: ModelCatalogAsset): void => {
    needed.set(asset.name, asset);
  };
  for (const file of entry.files) {
    if (file.role === "model") add(file);
    if (
      file.role === "pronunciation" &&
      file.language !== undefined &&
      normalizeSpeechLanguage(file.language) === language
    ) {
      add(file);
    }
  }
  if (!entry.files.some((file) => file.role === "model")) {
    throw new SpeechSynthesisError(
      `speech model '${entry.id}' has no shared model assets`,
      { code: "synthesis_failed", model: entry.id },
    );
  }
  if (voice.file !== undefined) {
    const voiceFile = entry.files.find((file) => file.name === voice.file);
    if (voiceFile === undefined) {
      throw new SpeechSynthesisError(
        `speech model '${entry.id}' is missing asset '${voice.file}' for voice '${voice.id}'`,
        { code: "synthesis_failed", model: entry.id, voice: voice.id },
      );
    }
    add(voiceFile);
  }
  return { language, voice, files: [...needed.values()] };
}

async function fetchMoonshineFiles(
  entry: ModelCatalogEntry,
  options: MoonshineLoaderOptions,
  files: readonly ModelCatalogAsset[],
): Promise<Map<string, Uint8Array>> {
  const assets = resolveAssets(entry, options);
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
          {
            code: "http_error",
            status: response.status,
            modelId: entry.id,
            file: asset.name,
          },
        );
      }
      buffer = await response.arrayBuffer();
    }
    throwIfSpeechAborted(options.signal);
    const bytes = new Uint8Array(buffer);
    await verifyAssetBytes(bytes, asset, entry.id, options);
    result.set(asset.name, bytes);
    report(bytes.byteLength, bytes.byteLength, index + 1);
    completedBytes += bytes.byteLength;
  }
  return result;
}

function voiceInfo(entry: ModelCatalogEntry, voice: ModelCatalogVoice): VoiceInfo {
  const license = {
    license: voice.license,
    attribution: voice.attribution,
    ...(voice.licenseUrl === undefined ? {} : { licenseUrl: voice.licenseUrl }),
  };
  return {
    id: voice.id,
    name: voice.name,
    language: voice.language,
    license: license.license,
    attribution: license.attribution,
    ...(license.licenseUrl === undefined ? {} : { licenseUrl: license.licenseUrl }),
    ...(voice.provisional === true ? { provisional: true } : {}),
  };
}

/** Download and verify Moonshine model/voice/pronunciation files without starting the runtime. */
export async function prefetchMoonshine(options: MoonshineLoaderOptions = {}): Promise<void> {
  const entry = findEntry(options.catalog ?? MODEL_CATALOG);
  const selection = resolveSelection(entry, options.language, options.voice);
  await fetchMoonshineFiles(entry, options, selection.files);
}

async function importMoonshineRuntime(): Promise<MoonshineRuntime> {
  // Keep the optional runtime out of the SDK bundle so its worker/WASM assets stay
  // beside the installed package (same pattern as the ASR and Phonon loaders).
  const specifier = "@moonshine-ai/moonshine-wasm";
  return (await import(/* webpackIgnore: true */ /* @vite-ignore */ specifier)) as MoonshineRuntime;
}

/** Load the pinned Moonshine/Kokoro synthesizer after verifying and caching its assets. */
export async function loadMoonshineSynthesizer(
  options: MoonshineLoaderOptions = {},
): Promise<SpeechSynthesizer> {
  const entry = findEntry(options.catalog ?? MODEL_CATALOG);
  const selection = resolveSelection(entry, options.language, options.voice);
  const downloaded = await fetchMoonshineFiles(entry, options, selection.files);
  throwIfSpeechAborted(options.signal);
  let runtime = options.runtime;
  if (runtime === undefined) runtime = await importMoonshineRuntime();
  const Ctor = runtime.TextToSpeech;
  if (typeof Ctor !== "function") {
    throw new SpeechSynthesisError(
      `Moonshine runtime did not expose TextToSpeech for '${entry.id}'`,
      { code: "synthesis_failed", model: entry.id },
    );
  }
  let handle: MoonshineTextToSpeech | undefined;
  const dispose = (): void => {
    if (handle === undefined) return;
    const current = handle;
    handle = undefined;
    try {
      current.close();
    } catch {
      // Cleanup of a failed or already-closed runtime is best effort.
    }
  };
  let closed = false;
  const closeController = new AbortController();
  const closedError = (): SpeechSynthesisError =>
    new SpeechSynthesisError(`speech synthesizer '${entry.id}' is closed`, {
      code: "closed",
      model: entry.id,
    });
  const awaitWhileOpen = <T>(promise: Promise<T>): Promise<T> => {
    if (closed) return Promise.reject(closedError());
    return new Promise<T>((resolve, reject) => {
      const onClose = (): void => reject(closedError());
      closeController.signal.addEventListener("abort", onClose, { once: true });
      promise.then(
        (value) => {
          closeController.signal.removeEventListener("abort", onClose);
          resolve(value);
        },
        (error: unknown) => {
          closeController.signal.removeEventListener("abort", onClose);
          reject(error);
        },
      );
    });
  };
  try {
    const instance = new Ctor();
    handle = instance;
    instance
      .language(selection.language)
      .voice(selection.voice.id)
      .assets(new Map(downloaded));
    downloaded.clear();
    await instance.load();
    throwIfSpeechAborted(options.signal);
    const languages = [...(entry.languages ?? [])];
    const voices = (entry.voices ?? []).map((voice) => voiceInfo(entry, voice));
    const selectedVoice = selection.voice;
    const synthesizer: SpeechSynthesizer & {
      readonly modelId: string;
      readonly license: string;
      readonly attribution: string;
      readonly licenseUrl?: string;
      readonly provisional?: boolean;
      readonly defaultVoice: string;
    } = {
      modelId: entry.id,
      license: entry.license,
      attribution: entry.attribution,
      ...(entry.licenseUrl === undefined ? {} : { licenseUrl: entry.licenseUrl }),
      ...(entry.provisional === true ? { provisional: true } : {}),
      defaultVoice: selectedVoice.id,
      languages,
      voices,
      sampleRate: MOONSHINE_SAMPLE_RATE,
      async *stream(
        text: string | AsyncIterable<string>,
        streamOptions: SpeechStreamOptions = {},
      ): AsyncGenerator<SpeechChunk> {
        if (closed) throw closedError();
        const language =
          streamOptions.language === undefined
            ? selection.language
            : normalizeSpeechLanguage(streamOptions.language);
        if (!languages.some((entryLanguage) => normalizeSpeechLanguage(entryLanguage) === language)) {
          throw new SpeechSynthesisError(
            `speech model '${entry.id}' does not support language '${streamOptions.language}'`,
            { code: "unsupported_language", model: entry.id, language: streamOptions.language },
          );
        }
        if (language !== selection.language) {
          throw new SpeechSynthesisError(
            `speech synthesizer '${entry.id}' was loaded for language '${selection.language}', not '${streamOptions.language}'`,
            {
              code: "unsupported_language",
              model: entry.id,
              language: streamOptions.language,
            },
          );
        }
        const voice =
          streamOptions.voice === undefined
            ? selectedVoice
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
        if (voice.id !== selectedVoice.id) {
          throw new SpeechSynthesisError(
            `speech synthesizer '${entry.id}' was loaded with voice '${selectedVoice.id}', not '${voice.id}'`,
            {
              code: "unsupported_voice",
              model: entry.id,
              voice: voice.id,
              language,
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
          if (closed || handle === undefined) throw closedError();
          let result: { audio: Float32Array; sampleRate: number };
          try {
            const worker = handle.workerHost;
            result =
              worker !== undefined
                ? await awaitWhileOpen(worker.synthesize(sentence))
                : handle.synthesize(sentence);
          } catch (error) {
            if (streamOptions.signal?.aborted === true) throw speechAbortError(streamOptions.signal);
            if (closed || handle === undefined) throw closedError();
            throw new SpeechSynthesisError(
              `speech synthesis failed for '${entry.id}/${voice.id}'`,
              { code: "synthesis_failed", model: entry.id, voice: voice.id, cause: error },
            );
          }
          throwIfSpeechAborted(streamOptions.signal);
          if (closed || handle === undefined) throw closedError();
          if (result.audio.length === 0) continue;
          const textId = String(sentenceIndex++);
          yield {
            audio: result.audio,
            sampleRate: result.sampleRate > 0 ? result.sampleRate : MOONSHINE_SAMPLE_RATE,
            text: sentence,
            textId,
          };
        }
      },
      async close(): Promise<void> {
        if (closed) return;
        closed = true;
        closeController.abort();
        dispose();
      },
    };
    return synthesizer;
  } catch (error) {
    dispose();
    if (options.signal?.aborted === true) throw speechAbortError(options.signal);
    throw error;
  }
}

/** Licence/attribution/source metadata for pinned Moonshine assets. */
export function moonshineAssetLicenses(
  catalog: readonly ModelCatalogEntry[] = MODEL_CATALOG,
): Array<{
  file: string;
  role?: string;
  language?: string;
  license: string;
  attribution: string;
  licenseUrl?: string;
  source?: string;
}> {
  const entry = findEntry(catalog);
  return entry.files.map((file) => ({
    file: file.name,
    ...(file.role === undefined ? {} : { role: file.role }),
    ...(file.language === undefined ? {} : { language: file.language }),
    ...catalogAssetLicense(entry, file),
  }));
}
