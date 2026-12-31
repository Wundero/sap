/** tinyasr worker loader, pack selection, tinylid auto-detection, and speech modes. */

import { catalogModel, type ModelCatalogPack } from "./model-catalog";
import {
  PINNED_MODEL_FILES,
  downloadModelAssets,
  type BuiltInLoaderOptions,
  type LocalModelAssetResolver,
  type LocalPcmFrame,
  type LocalTranscriptUpdate,
  type LocalTranscriptWord,
  type LocalTranscriberInstance,
  type LocalTranscriptionMode,
  type PinnedModelFile,
} from "./local-engine";
import {
  TinyAsrDirectBackend,
  TinyAsrWorkerBackend,
  type TinyAsrWorkerLike,
} from "./tinyasr-backend";
import type { TinyAsrEvent, TinyAsrWord } from "./tinyasr-engine";
import type { TinyAsrBackend } from "./tinyasr-protocol";

const TINYASR_MODEL_ID = "tinyasr";
const TINYASR_VAD_FILE = "silero_vad.onnx";
const TINYASR_LID_FILE = "tinylid.bin";
const TINYASR_ENGLISH_PACK = "en-ru-uk";

export interface TinyAsrPackSelection {
  packId: string;
  /** Runtime pack filename (for example `en-ru-uk.tzf`). */
  file: string;
  /** Canonical language code inside the pack (for example `en` or `no-Bokmål`). */
  modelLanguage: string;
  /** Language tag requested by the caller. */
  requested: string;
}

interface TinyAsrCatalogPack extends ModelCatalogPack {}

function tinyAsrPacks(): readonly TinyAsrCatalogPack[] {
  const entry = catalogModel(TINYASR_MODEL_ID);
  if (entry?.packs === undefined || entry.packs.length === 0) {
    throw new Error("tinyasr model catalog is missing pack metadata");
  }
  return entry.packs;
}

function tinyAsrAliases(): Readonly<Record<string, string>> {
  return catalogModel(TINYASR_MODEL_ID)?.aliases ?? {};
}

function normalizeLanguage(value: string): string {
  return value.trim().replace(/_/g, "-").toLowerCase();
}

function baseLanguage(value: string): string {
  return normalizeLanguage(value).split("-")[0]!;
}

function findPackForLanguage(language: string): TinyAsrPackSelection | null {
  for (const pack of tinyAsrPacks()) {
    const canonical = pack.languages.find(
      (candidate) => normalizeLanguage(candidate) === normalizeLanguage(language),
    );
    if (canonical !== undefined) {
      return {
        packId: pack.id,
        file: pack.file,
        modelLanguage: canonical,
        requested: language,
      };
    }
  }
  for (const pack of tinyAsrPacks()) {
    const canonical = pack.languages.find(
      (candidate) => baseLanguage(candidate) === baseLanguage(language),
    );
    if (canonical !== undefined) {
      return {
        packId: pack.id,
        file: pack.file,
        modelLanguage: canonical,
        requested: language,
      };
    }
  }
  return null;
}

/** Resolve one requested language (including aliases and base tags) to its tinyasr pack. */
export function resolveTinyAsrPack(language: string): TinyAsrPackSelection {
  const requested = language.trim();
  if (requested.length === 0) {
    throw new Error("tinyasr requires an explicit language or 'auto'");
  }
  const normalized = normalizeLanguage(requested);
  // Upstream uses en-ru-uk for English even though other packs also list English.
  if (baseLanguage(requested) === "en" && (!normalized.includes("-") || normalized.startsWith("en-"))) {
    const englishPack = tinyAsrPacks().find((pack) => pack.id === TINYASR_ENGLISH_PACK);
    const englishLanguage = englishPack?.languages.find(
      (candidate) => normalizeLanguage(candidate) === "en",
    );
    if (englishPack !== undefined && englishLanguage !== undefined) {
      return {
        packId: englishPack.id,
        file: englishPack.file,
        modelLanguage: englishLanguage,
        requested,
      };
    }
  }
  for (const [alias, target] of Object.entries(tinyAsrAliases())) {
    if (normalizeLanguage(alias) === normalized) {
      const match = findPackForLanguage(target);
      if (match !== null) return { ...match, requested };
    }
  }
  const match = findPackForLanguage(requested);
  if (match !== null) return match;
  const supported = tinyAsrSupportedLanguages().join(", ");
  throw new Error(
    `tinyasr does not support language '${requested}'; supported languages: ${supported}`,
  );
}

/** All language codes and aliases tinyasr packs support. */
export function tinyAsrSupportedLanguages(): string[] {
  const languages: string[] = [];
  for (const pack of tinyAsrPacks()) {
    for (const language of pack.languages) {
      if (!languages.includes(language)) languages.push(language);
    }
  }
  for (const alias of Object.keys(tinyAsrAliases())) {
    if (!languages.includes(alias)) languages.push(alias);
  }
  return languages;
}

/** True when tinyasr has a pinned pack for the language or alias. */
export function tinyAsrSupportsLanguage(language: string): boolean {
  const normalized = normalizeLanguage(language);
  if (normalized === "auto" || normalized.length === 0) return true;
  try {
    resolveTinyAsrPack(language);
    return true;
  } catch {
    return false;
  }
}

function pinnedTinyAsrFile(name: string): PinnedModelFile {
  const file = PINNED_MODEL_FILES[TINYASR_MODEL_ID]?.find((entry) => entry.name === name);
  if (file === undefined) {
    throw new Error(`tinyasr model catalog is missing pinned file '${name}'`);
  }
  return file;
}

function uniqueFiles(files: readonly PinnedModelFile[]): PinnedModelFile[] {
  const seen = new Set<string>();
  const result: PinnedModelFile[] = [];
  for (const file of files) {
    if (seen.has(file.name)) continue;
    seen.add(file.name);
    result.push(file);
  }
  return result;
}

export interface TinyAsrFilePlan {
  auto: boolean;
  /** Fixed language for explicit selections (also set for one expected language). */
  language?: string;
  /** Pack file selected for a fixed language. */
  packFile?: string;
  /** Files downloaded before recognition starts (or by prefetch). */
  files: PinnedModelFile[];
  /** Candidate languages passed to tinylid when auto-detecting. */
  candidates?: string[];
}

export interface TinyAsrSelectionOptions {
  language?: string;
  expectedLanguages?: readonly string[];
}

/**
 * Choose the same model files for prefetch and loading. With `includeAutoPacks`,
 * prefetch also downloads packs for explicit `expectedLanguages` so offline
 * auto-detection works for those languages.
 */
export function planTinyAsrFiles(
  options: TinyAsrSelectionOptions,
  includeAutoPacks = false,
): TinyAsrFilePlan {
  const raw = options.language?.trim();
  const isAuto = raw === undefined || raw.length === 0 || normalizeLanguage(raw) === "auto";
  if (!isAuto) {
    const pack = resolveTinyAsrPack(raw);
    return {
      auto: false,
      language: pack.modelLanguage,
      packFile: pack.file,
      files: uniqueFiles([
        pinnedTinyAsrFile(TINYASR_VAD_FILE),
        pinnedTinyAsrFile(pack.file),
      ]),
    };
  }
  const expected = uniqueLanguages(
    (options.expectedLanguages ?? []).map((language) => resolveTinyAsrPack(language)),
  );
  if (expected.length === 1) {
    const pack = expected[0]!;
    return {
      auto: false,
      language: pack.modelLanguage,
      packFile: pack.file,
      files: uniqueFiles([
        pinnedTinyAsrFile(TINYASR_VAD_FILE),
        pinnedTinyAsrFile(pack.file),
      ]),
    };
  }
  const files: PinnedModelFile[] = [
    pinnedTinyAsrFile(TINYASR_VAD_FILE),
    pinnedTinyAsrFile(TINYASR_LID_FILE),
  ];
  if (includeAutoPacks) {
    for (const pack of expected) files.push(pinnedTinyAsrFile(pack.file));
  }
  const candidates =
    expected.length > 0
      ? expected.map((pack) => pack.modelLanguage)
      : uniqueStrings(tinyAsrPacks().flatMap((pack) => [...pack.languages]));
  return { auto: true, files: uniqueFiles(files), candidates };
}

function uniqueStrings(values: readonly string[]): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const value of values) {
    if (seen.has(value)) continue;
    seen.add(value);
    result.push(value);
  }
  return result;
}

function uniqueLanguages(selections: readonly TinyAsrPackSelection[]): TinyAsrPackSelection[] {
  const seen = new Set<string>();
  const result: TinyAsrPackSelection[] = [];
  for (const selection of selections) {
    if (seen.has(selection.modelLanguage)) continue;
    seen.add(selection.modelLanguage);
    result.push(selection);
  }
  return result;
}

/** Files prefetchModels should download for a tinyasr selection. */
export function tinyAsrPrefetchFiles(options: TinyAsrSelectionOptions): PinnedModelFile[] {
  return planTinyAsrFiles(options, true).files;
}

// Resolve via a variable so bundlers that statically parse `new URL` (for
// example Next/Turbopack consuming workspace source) leave these runtime asset
// URLs alone; browser builds resolve them relative to the bundle at runtime.
function bundledAssetUrl(path: string): URL {
  const Url = globalThis.URL;
  return new Url(path, import.meta.url);
}

const DEFAULT_TINYASR_ASSET_BASE = bundledAssetUrl("../assets/tinyasr/");

function defaultRuntimeAssetLoader(baseUrl: string | URL = DEFAULT_TINYASR_ASSET_BASE) {
  return async (name: string): Promise<ArrayBuffer> => {
    const response = await fetch(new URL(name, baseUrl));
    if (!response.ok) {
      throw new Error(`tinyasr runtime asset '${name}' failed with HTTP ${response.status}`);
    }
    return response.arrayBuffer();
  };
}

async function loadValidatedWasm(
  loadAsset: (name: string) => Promise<ArrayBuffer>,
  prefix: "tinyasr" | "tinyasr-mt",
): Promise<{ bytes: ArrayBuffer; threaded: boolean }> {
  for (const variant of [`${prefix}-relaxed.wasm`, `${prefix}.wasm`]) {
    try {
      const bytes = await loadAsset(variant);
      if (WebAssembly.validate(bytes)) {
        return { bytes, threaded: prefix === "tinyasr-mt" };
      }
    } catch {
      // Try the plain build (or fall back from threaded to single-threaded).
    }
  }
  if (prefix === "tinyasr-mt") {
    return loadValidatedWasm(loadAsset, "tinyasr");
  }
  throw new Error(`tinyasr WebAssembly build '${prefix}' is unavailable or invalid`);
}

function wordsText(words: readonly TinyAsrWord[] | readonly LocalTranscriptWord[]): string {
  let text = "";
  for (const word of words) {
    if (text.length > 0 && word.join !== true) text += " ";
    text += word.text;
  }
  return text;
}

function toLocalWords(
  words: readonly TinyAsrWord[],
  offsetMs = 0,
): LocalTranscriptWord[] {
  return words.map((word) => ({
    text: word.text,
    startMs: offsetMs + Math.max(0, Math.round(word.start * 1000)),
    endMs: offsetMs + Math.max(0, Math.round(word.end * 1000)),
    ...(word.join === true ? { join: true } : {}),
  }));
}

function wordsRange(words: readonly LocalTranscriptWord[]): { startMs: number; endMs: number } {
  if (words.length === 0) return { startMs: 0, endMs: 0 };
  let startMs = Number.POSITIVE_INFINITY;
  let endMs = 0;
  for (const word of words) {
    startMs = Math.min(startMs, word.startMs);
    endMs = Math.max(endMs, word.endMs);
  }
  return { startMs: Number.isFinite(startMs) ? startMs : 0, endMs };
}

function concatChunks(chunks: readonly Float32Array[]): Float32Array {
  let total = 0;
  for (const chunk of chunks) total += chunk.length;
  const samples = new Float32Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    samples.set(chunk, offset);
    offset += chunk.length;
  }
  return samples;
}

function abortError(signal?: AbortSignal): unknown {
  return signal?.reason !== undefined
    ? signal.reason
    : new DOMException("The operation was aborted.", "AbortError");
}

function throwIfAborted(signal?: AbortSignal): void {
  if (signal?.aborted === true) throw abortError(signal);
}

interface ActiveTinyAsr {
  mode: LocalTranscriptionMode;
  auto: boolean;
  detected: boolean;
  requestedLanguage: string;
  language?: string;
  model?: number;
  session?: number;
  liveSegment: number;
  liveRevision: number;
  replaceCount: number;
  eouCount: number;
  filePieceIndex: number;
  audioChunks: Float32Array[];
  pendingAutoChunks: Float32Array[];
  lastDetectSamples: number;
  offsetMs: number;
  started: boolean;
  terms?: string[];
  frame?: LocalPcmFrame;
}

export async function loadTinyAsrModel(
  assets: LocalModelAssetResolver,
  options: BuiltInLoaderOptions = {},
): Promise<LocalTranscriberInstance> {
  const mode: LocalTranscriptionMode = options.mode ?? "full";
  const rawLanguage = options.language?.trim() || "auto";
  const plan = planTinyAsrFiles({
    language: rawLanguage,
    ...(options.expectedLanguages === undefined
      ? {}
      : { expectedLanguages: options.expectedLanguages }),
  });
  const requestedLanguage = plan.auto ? "auto" : plan.language!;
  const validate = options.validateChecksums ?? true;
  const downloadOptions = { ...options, validateChecksums: validate };
  const downloaded = await downloadModelAssets(
    assets,
    TINYASR_MODEL_ID,
    plan.files,
    downloadOptions,
  );
  const vadBytes = downloaded.get(TINYASR_VAD_FILE);
  if (vadBytes === undefined) {
    throw new Error("tinyasr VAD asset was not downloaded");
  }

  const isolated =
    typeof SharedArrayBuffer === "function" &&
    (globalThis as unknown as { crossOriginIsolated?: boolean }).crossOriginIsolated === true;
  const requestedThreads = Math.max(1, Math.floor(options.threads ?? 1));
  const threads = requestedThreads > 1 && isolated ? requestedThreads : 1;
  const loadRuntimeAsset =
    options.loadRuntimeAsset ?? defaultRuntimeAssetLoader(options.wasmBaseUrl);

  const createBackend = async (): Promise<TinyAsrBackend> => {
    if (options.tinyAsrBackend !== undefined) return options.tinyAsrBackend;
    if (options.createBackend !== undefined) {
      return options.createBackend({
        loadRuntimeAsset,
        threads,
        isolated,
        ...(options.wasmBaseUrl === undefined ? {} : { wasmBaseUrl: options.wasmBaseUrl }),
      });
    }
    const useWorker =
      options.worker === true ||
      (options.worker !== false &&
        typeof Worker === "function" &&
        typeof window !== "undefined");
    if (useWorker) {
      const wasm = await loadValidatedWasm(
        loadRuntimeAsset,
        threads > 1 ? "tinyasr-mt" : "tinyasr",
      );
      const initThreads = threads > 1 && wasm.threaded ? threads : 1;
      const fallbackWasm =
        initThreads > 1
          ? (await loadValidatedWasm(loadRuntimeAsset, "tinyasr")).bytes
          : undefined;
      const workerUrl = new URL(
        options.workerUrl ?? bundledAssetUrl("./tinyasr-worker.js"),
      );
      const worker = new Worker(workerUrl, { type: "module" }) as unknown as TinyAsrWorkerLike;
      const backend = new TinyAsrWorkerBackend(worker);
      try {
        await backend.init(wasm.bytes, initThreads, fallbackWasm);
        return backend;
      } catch (error) {
        await backend.close().catch(() => undefined);
        console.warn("tinyasr: Worker runtime unavailable, using direct engine", error);
        const singleWasm =
          wasm.threaded
            ? fallbackWasm ?? (await loadValidatedWasm(loadRuntimeAsset, "tinyasr")).bytes
            : wasm.bytes;
        const direct = new TinyAsrDirectBackend();
        await direct.init(singleWasm);
        return direct;
      }
    }
    const wasm = await loadValidatedWasm(loadRuntimeAsset, "tinyasr");
    const backend = new TinyAsrDirectBackend();
    await backend.init(wasm.bytes);
    return backend;
  };

  let initializedBackend: TinyAsrBackend | null = null;
  let loadedModel: { language: string; model: number } | null = null;
  let lid: number | null = null;

  try {
    initializedBackend = await createBackend();
    if (plan.auto) {
      const lidBytes = downloaded.get(TINYASR_LID_FILE);
      if (lidBytes === undefined) throw new Error("tinylid asset was not downloaded");
      lid = await initializedBackend.loadLid(lidBytes, vadBytes);
    } else {
      const packFile = plan.packFile!;
      const packBytes = downloaded.get(packFile);
      if (packBytes === undefined) throw new Error(`tinyasr pack '${packFile}' was not downloaded`);
      const loaded = await initializedBackend.loadModels(packBytes, vadBytes);
      loadedModel = {
        language: plan.language!,
        model: loaded.model,
      };
    }
  } catch (error) {
    await initializedBackend?.close().catch(() => undefined);
    throw error;
  }
  const backend = initializedBackend;

  let closed = false;
  let active: ActiveTinyAsr | null = null;
  let retainedChunks: Float32Array[] = [];

  const ensurePack = async (language: string, signal?: AbortSignal) => {
    const pack = resolveTinyAsrPack(language);
    if (loadedModel !== null && loadedModel.language === pack.modelLanguage) {
      return loadedModel;
    }
    throwIfAborted(signal);
    const files = await downloadModelAssets(
      assets,
      TINYASR_MODEL_ID,
      [pinnedTinyAsrFile(pack.file)],
      {
        ...downloadOptions,
        ...(signal === undefined ? {} : { signal }),
      },
    );
    const packBytes = files.get(pack.file);
    if (packBytes === undefined) throw new Error(`tinyasr pack '${pack.file}' was not downloaded`);
    const loaded = await backend.loadModels(packBytes, vadBytes);
    if (loadedModel !== null) {
      await backend.freeModel(loadedModel.model).catch(() => undefined);
    }
    loadedModel = { language: pack.modelLanguage, model: loaded.model };
    return loadedModel;
  };

  const termsFor = (state: ActiveTinyAsr): readonly string[] | undefined =>
    state.terms ?? options.terms;

  const ensureSession = async (state: ActiveTinyAsr) => {
    if (state.session !== undefined) return state.session;
    state.session = await backend.createSession(state.model!, state.language!, {
      beam: options.beam ?? 1,
      lowCpu: options.lowCpu === true,
      ...(termsFor(state) === undefined ? {} : { terms: [...termsFor(state)!] }),
    });
    return state.session;
  };

  const frameContext = (state: ActiveTinyAsr, frame?: LocalPcmFrame) => {
    const contextFrame = frame ?? state.frame;
    return {
      streamId: contextFrame?.streamId ?? 0,
      channelIndex: contextFrame?.channelIndex ?? 0,
      language: state.language,
    };
  };

  const mapSessionEvent = (
    state: ActiveTinyAsr,
    event: TinyAsrEvent,
    frame?: LocalPcmFrame,
  ): LocalTranscriptUpdate | null => {
    const base = frameContext(state, frame);
    switch (event.type) {
      case "partial": {
        const words = [...event.open, ...event.tail];
        const localWords = toLocalWords(words, state.offsetMs);
        const range = wordsRange(localWords);
        state.liveRevision += 1;
        return {
          draftId: `tinyasr-live-${state.liveSegment}`,
          revision: state.liveRevision,
          text: wordsText(words),
          startMs: range.startMs,
          endMs: range.endMs,
          final: false,
          kind: "partial",
          words: localWords,
          ...base,
        };
      }
      case "commit": {
        const localWords = toLocalWords(event.words, state.offsetMs);
        const range = wordsRange(localWords);
        state.liveRevision += 1;
        const update: LocalTranscriptUpdate = {
          draftId: `tinyasr-live-${state.liveSegment}`,
          revision: state.liveRevision,
          text: wordsText(event.words),
          startMs: range.startMs,
          endMs: range.endMs,
          final: true,
          kind: "commit",
          words: localWords,
          ...base,
        };
        state.liveSegment += 1;
        state.liveRevision = 0;
        return update;
      }
      case "replace": {
        const localWords = toLocalWords(event.words, state.offsetMs);
        const range = wordsRange(localWords);
        return {
          draftId: `tinyasr-replace-${state.replaceCount++}`,
          revision: 1,
          text: wordsText(event.words),
          startMs: range.startMs,
          endMs: range.endMs,
          final: true,
          kind: "replace",
          replace: true,
          words: localWords,
          ...base,
        };
      }
      case "eou":
        return {
          draftId: `tinyasr-eou-${state.eouCount++}`,
          revision: 1,
          text: "",
          startMs: state.offsetMs + Math.max(0, Math.round(event.at * 1000)),
          endMs: state.offsetMs + Math.max(0, Math.round(event.at * 1000)),
          final: false,
          kind: "end_of_turn",
          endOfTurn: true,
          endOfTurnProbability: event.p,
          ...base,
        };
      default:
        return null;
    }
  };

  const mapFilePiece = (
    state: ActiveTinyAsr,
    words: TinyAsrWord[],
    frame: LocalPcmFrame | undefined,
    replace: boolean,
  ): LocalTranscriptUpdate => {
    const localWords = toLocalWords(words, state.offsetMs);
    const range = wordsRange(localWords);
    return {
      draftId: `tinyasr-file-${state.filePieceIndex++}`,
      revision: 1,
      text: wordsText(words),
      startMs: range.startMs,
      endMs: range.endMs,
      final: true,
      kind: replace ? "replace" : "commit",
      ...(replace ? { replace: true } : {}),
      words: localWords,
      ...frameContext(state, frame),
    };
  };

  async function* runFilePass(
    state: ActiveTinyAsr,
    frame: LocalPcmFrame | undefined,
    replaceAll: boolean,
    signal?: AbortSignal,
  ): AsyncGenerator<LocalTranscriptUpdate> {
    const chunks = state.audioChunks;
    if (chunks.length === 0) {
      if (replaceAll) {
        const update = mapFilePiece(state, [], frame, true);
        yield update;
      }
      return;
    }
    const file = await backend.createFile(state.model!, state.language!, {
      beam: options.beam ?? 1,
      ...(termsFor(state) === undefined ? {} : { terms: [...termsFor(state)!] }),
    });
    let replaced = false;
    try {
      for (const chunk of chunks) {
        throwIfAborted(signal);
        const pieces = await backend.filePush(file, chunk);
        for (const words of pieces) {
          const replace = replaceAll && !replaced;
          replaced = true;
          const update = mapFilePiece(state, words, frame, replace);
          if (update.text.length > 0) yield update;
        }
      }
      throwIfAborted(signal);
      const tail = await backend.fileFinish(file);
      for (const words of tail) {
        const replace = replaceAll && !replaced;
        replaced = true;
        const update = mapFilePiece(state, words, frame, replace);
        if (update.text.length > 0) yield update;
      }
      if (replaceAll && !replaced) {
        yield mapFilePiece(state, [], frame, true);
      }
    } finally {
      await backend.freeFile(file).catch(() => undefined);
    }
  }

  async function* finalizeActive(
    state: ActiveTinyAsr,
    frame: LocalPcmFrame | undefined,
    signal?: AbortSignal,
  ): AsyncGenerator<LocalTranscriptUpdate> {
    if (!state.detected) {
      // Short auto-detected recordings may finish before the detection interval.
      const chunks = state.pendingAutoChunks;
      if (chunks.length > 0) {
        yield* detectAndStart(state, chunks, frame, signal);
      }
      if (!state.detected) {
        state.pendingAutoChunks = [];
        state.audioChunks = [];
        return;
      }
    }
    if (state.mode === "full") {
      yield* runFilePass(state, frame, false, signal);
    } else if (state.mode === "live") {
      if (state.session !== undefined) {
        const session = state.session;
        state.session = undefined;
        try {
          const events = await backend.sessionFinish(session);
          for (const event of events) {
            const update = mapSessionEvent(state, event, frame);
            if (update !== null) yield update;
          }
        } finally {
          await backend.freeSession(session).catch(() => undefined);
        }
      }
    } else {
      if (state.session !== undefined) {
        const session = state.session;
        state.session = undefined;
        try {
          const events = await backend.sessionFinish(session);
          for (const event of events) {
            const update = mapSessionEvent(state, event, frame);
            if (update !== null) yield update;
          }
        } finally {
          await backend.freeSession(session).catch(() => undefined);
        }
      }
      yield* runFilePass(state, frame, true, signal);
    }
    state.audioChunks = [];
    state.pendingAutoChunks = [];
  }

  async function* detectAndStart(
    state: ActiveTinyAsr,
    chunks: Float32Array[],
    frame: LocalPcmFrame | undefined,
    signal?: AbortSignal,
  ): AsyncGenerator<LocalTranscriptUpdate> {
    throwIfAborted(signal);
    const samples = concatChunks(chunks);
    const candidates = plan.candidates?.join(",");
    const prediction = await backend.detectLanguage(lid!, samples, candidates);
    if (prediction === null) return;
    const pack = resolveTinyAsrPack(prediction.language);
    const model = await ensurePack(pack.modelLanguage, signal);
    state.language = model.language;
    state.model = model.model;
    state.detected = true;
    state.pendingAutoChunks = [];
    if (state.mode === "full") {
      state.audioChunks.push(...chunks);
      return;
    }
    if (state.mode === "live-then-full") {
      state.audioChunks.push(...chunks);
    }
    const session = await ensureSession(state);
    for (const chunk of chunks) {
      throwIfAborted(signal);
      const events = await backend.sessionPush(session, chunk);
      for (const event of events) {
        const update = mapSessionEvent(state, event, frame);
        if (update !== null) yield update;
      }
    }
  }

  const autoDetectSamples = Math.max(
    400,
    Math.round(((options.autoDetectMs ?? 1_000) / 1000) * 16_000),
  );

  async function* pushFrame(
    state: ActiveTinyAsr,
    frame: LocalPcmFrame,
    signal?: AbortSignal,
  ): AsyncGenerator<LocalTranscriptUpdate> {
    const samples = frame.samples;
    if (samples.length === 0) return;
    if (!state.started) {
      state.offsetMs = frame.startMs;
      state.started = true;
    }
    state.frame = frame;
    if (!state.detected) {
      state.pendingAutoChunks.push(samples.slice());
      const pendingSamples = state.pendingAutoChunks.reduce((sum, chunk) => sum + chunk.length, 0);
      if (
        pendingSamples >= autoDetectSamples &&
        pendingSamples - state.lastDetectSamples >= autoDetectSamples / 2
      ) {
        state.lastDetectSamples = pendingSamples;
        yield* detectAndStart(state, state.pendingAutoChunks, frame, signal);
        if (!state.detected) return;
        // detectAndStart replayed the buffered chunks and cleared pendingAutoChunks.
        return;
      }
      return;
    }
    if (state.mode === "full") {
      state.audioChunks.push(samples.slice());
      return;
    }
    if (state.mode === "live-then-full") {
      state.audioChunks.push(samples.slice());
    }
    const session = await ensureSession(state);
    const events = await backend.sessionPush(session, samples);
    for (const event of events) {
      const update = mapSessionEvent(state, event, frame);
      if (update !== null) yield update;
    }
  }

  const releaseActive = async (state: ActiveTinyAsr | null): Promise<void> => {
    if (state?.session === undefined) return;
    const session = state.session;
    state.session = undefined;
    await backend.freeSession(session).catch(() => undefined);
  };

  const startActive = (language: string, terms?: readonly string[]): ActiveTinyAsr => {
    const auto = language === "auto";
    let modelLanguage: string | undefined;
    let model: number | undefined;
    if (!auto) {
      const pack = resolveTinyAsrPack(language);
      modelLanguage = pack.modelLanguage;
      if (loadedModel !== null && loadedModel.language === pack.modelLanguage) {
        model = loadedModel.model;
      }
    }
    return {
      mode,
      auto,
      detected: !auto,
      requestedLanguage: language,
      ...(modelLanguage === undefined ? {} : { language: modelLanguage }),
      ...(model === undefined ? {} : { model }),
      ...(terms === undefined ? {} : { terms: [...terms] }),
      liveSegment: 0,
      liveRevision: 0,
      replaceCount: 0,
      eouCount: 0,
      filePieceIndex: 0,
      audioChunks: [],
      pendingAutoChunks: [],
      lastDetectSamples: 0,
      offsetMs: 0,
      started: false,
    };
  };

  async function prepareActive(
    language: string,
    terms: readonly string[] | undefined,
    frame: LocalPcmFrame | undefined,
    signal?: AbortSignal,
  ): Promise<ActiveTinyAsr> {
    const state = startActive(language, terms);
    if (!state.auto && state.model === undefined) {
      const pack = resolveTinyAsrPack(language);
      const loaded = await ensurePack(pack.modelLanguage, signal);
      state.language = loaded.language;
      state.model = loaded.model;
    }
    if (frame !== undefined) state.frame = frame;
    return state;
  }

  return {
    transcribe(input) {
      return (async function* (): AsyncGenerator<LocalTranscriptUpdate> {
        if (closed) throw new Error("tinyasr transcriber is closed");
        if (input.signal?.aborted === true) throw abortError(input.signal);
        const inputLanguage = input.language?.trim();
        const effectiveLanguage =
          inputLanguage !== undefined && inputLanguage.length > 0 && normalizeLanguage(inputLanguage) !== "auto"
            ? inputLanguage
            : requestedLanguage;
        if (active === null) {
          active = await prepareActive(
            effectiveLanguage,
            input.terms,
            undefined,
            input.signal,
          );
        }
        try {
          for await (const frame of input.frames) {
            throwIfAborted(input.signal);
            if (options.retainAudio === true) retainedChunks.push(frame.samples.slice());
            yield* pushFrame(active, frame, input.signal);
          }
          if (input.finalizeOnEnd !== false) {
            const state = active;
            active = null;
            yield* finalizeActive(state, state.frame, input.signal);
          }
        } catch (error) {
          if (input.finalizeOnEnd !== false) {
            const state = active;
            active = null;
            await releaseActive(state);
          }
          throw error;
        }
      })();
    },
    flush() {
      return (async function* (): AsyncGenerator<LocalTranscriptUpdate> {
        if (closed) return;
        const state = active;
        active = null;
        if (state === null) return;
        yield* finalizeActive(state, state.frame);
      })();
    },
    getAudio() {
      if (options.retainAudio !== true || retainedChunks.length === 0) return undefined;
      return concatChunks(retainedChunks);
    },
    async close() {
      if (closed) return;
      closed = true;
      const state = active;
      active = null;
      await releaseActive(state);
      if (loadedModel !== null) {
        await backend.freeModel(loadedModel.model).catch(() => undefined);
        loadedModel = null;
      }
      if (lid !== null) {
        await backend.freeLid(lid).catch(() => undefined);
        lid = null;
      }
      retainedChunks = [];
      await backend.close().catch(() => undefined);
    },
  };
}
