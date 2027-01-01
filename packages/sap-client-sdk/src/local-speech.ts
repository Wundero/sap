/** Local speech synthesis registry, lazy loaders, prefetch, and built-in engine registration. */

import type { LocalModelAssetResolver, ModelDownloadProgress } from "./local-engine";
import { catalogModel, MODEL_CATALOG, type ModelCatalogEntry } from "./model-catalog";
import {
  loadMoonshineSynthesizer,
  MOONSHINE_MODEL_ID,
  prefetchMoonshine,
  type MoonshineLoaderOptions,
} from "./moonshine";
import {
  loadPhononSynthesizer,
  normalizeSpeechLanguage,
  PHONON_MODEL_ID,
  prefetchPhonon,
  type PhononLoaderOptions,
} from "./phonon";
import {
  licenseAllowsCommercialUse,
  SpeechSynthesisError,
  type SpeechSynthesizer,
  type VoiceInfo,
} from "./speech";

export interface SpeechLoadContext {
  language?: string;
  voice?: string;
  assets?: LocalModelAssetResolver;
  options?: Record<string, unknown>;
  signal?: AbortSignal;
  onDownloadProgress?: (progress: ModelDownloadProgress) => void;
}

export type SpeechPrefetchContext = SpeechLoadContext;

export interface SpeechEngineDescriptor {
  id: string;
  name: string;
  languages: string[];
  voices: VoiceInfo[];
  /** SPDX licence identifier for the model/engine. */
  license: string;
  attribution?: string;
  licenseUrl?: string;
  /** Default voice id for language-based selection. */
  defaultVoice?: string;
  /** Marks a provisional default engine/voice (tracked for listening approval). */
  provisional?: boolean;
  /** Prefer this engine for language-based selection when several match. */
  default?: boolean;
  /** Higher priority wins among automatic candidates. Default 0. */
  priority?: number;
  /** Explicitly mark a non-commercial engine; NC SPDX licences are detected too. */
  nonCommercial?: boolean;
  /** Lazy loader invoked only when the engine is selected and loaded. */
  load?: (context: SpeechLoadContext) => Promise<SpeechSynthesizer>;
  /** Download/prefetch assets without starting the runtime. */
  prefetch?: (context: SpeechPrefetchContext) => Promise<void>;
}

export interface SpeechSelectOptions {
  language?: string;
  /** Explicit model id; always wins over automatic language selection. */
  model?: string;
  voice?: string;
  /** Required to load or prefetch a non-commercial engine even when named explicitly. */
  acceptNonCommercial?: boolean;
}

export interface SpeechSelection {
  model: SpeechEngineDescriptor;
  language: string;
  voice: VoiceInfo;
  nonCommercial: boolean;
}

export interface SpeechRegistryOptions extends SpeechSelectOptions {
  assets?: LocalModelAssetResolver;
  loadOptions?: Record<string, unknown>;
  signal?: AbortSignal;
  onDownloadProgress?: (progress: ModelDownloadProgress) => void;
}

export type SpeechPrefetchOptions = SpeechRegistryOptions;

function catalogVoices(entry: ModelCatalogEntry): VoiceInfo[] {
  return (entry.voices ?? []).map((voice) => ({
    id: voice.id,
    name: voice.name,
    language: voice.language,
    license: voice.license,
    attribution: voice.attribution,
    ...(voice.licenseUrl === undefined ? {} : { licenseUrl: voice.licenseUrl }),
    ...(voice.provisional === true ? { provisional: true } : {}),
  }));
}

function supportsLanguage(engine: SpeechEngineDescriptor, language: string): boolean {
  const normalized = normalizeSpeechLanguage(language);
  return engine.languages.some((entry) => normalizeSpeechLanguage(entry) === normalized);
}

function engineIsNonCommercial(engine: SpeechEngineDescriptor): boolean {
  return (
    engine.nonCommercial === true ||
    !licenseAllowsCommercialUse(engine.license) ||
    engine.voices.some((voice) => !licenseAllowsCommercialUse(voice.license))
  );
}

function hasCommercialVoiceForLanguage(
  engine: SpeechEngineDescriptor,
  language: string,
): boolean {
  return engine.voices.some(
    (voice) =>
      voiceMatchesLanguage(voice, language) && licenseAllowsCommercialUse(voice.license),
  );
}

function engineLoaderOptions<T extends PhononLoaderOptions | MoonshineLoaderOptions>(
  context: SpeechLoadContext,
): T {
  return {
    ...((context.options ?? {}) as T),
    ...(context.assets === undefined ? {} : { assets: context.assets }),
    ...(context.language === undefined ? {} : { language: context.language }),
    ...(context.voice === undefined ? {} : { voice: context.voice }),
    ...(context.signal === undefined ? {} : { signal: context.signal }),
    ...(context.onDownloadProgress === undefined
      ? {}
      : { onDownloadProgress: context.onDownloadProgress }),
  };
}

function builtInEngine(
  entry: ModelCatalogEntry,
  extra: Pick<SpeechEngineDescriptor, "default" | "priority" | "load" | "prefetch">,
): SpeechEngineDescriptor {
  return {
    id: entry.id,
    name: entry.name,
    languages: [...(entry.languages ?? [])],
    voices: catalogVoices(entry),
    license: entry.license,
    attribution: entry.attribution,
    ...(entry.licenseUrl === undefined ? {} : { licenseUrl: entry.licenseUrl }),
    ...(entry.defaultVoice === undefined ? {} : { defaultVoice: entry.defaultVoice }),
    ...(entry.provisional === true ? { provisional: true } : {}),
    nonCommercial: !licenseAllowsCommercialUse(entry.license),
    ...extra,
  };
}

/** Built-in local speech engines generated from the pinned model catalog. */
export function builtInSpeechEngines(
  catalog: readonly ModelCatalogEntry[] = MODEL_CATALOG,
): SpeechEngineDescriptor[] {
  const engines: SpeechEngineDescriptor[] = [];
  const phonon = catalog.find((model) => model.id === PHONON_MODEL_ID);
  if (phonon !== undefined) {
    engines.push(
      builtInEngine(phonon, {
        default: true,
        priority: 100,
        load: (context) =>
          loadPhononSynthesizer(engineLoaderOptions<PhononLoaderOptions>(context)),
        prefetch: (context) =>
          prefetchPhonon(engineLoaderOptions<PhononLoaderOptions>(context)),
      }),
    );
  }
  const moonshine = catalog.find((model) => model.id === MOONSHINE_MODEL_ID);
  if (moonshine !== undefined) {
    engines.push(
      builtInEngine(moonshine, {
        priority: 100,
        load: (context) =>
          loadMoonshineSynthesizer(engineLoaderOptions<MoonshineLoaderOptions>(context)),
        prefetch: (context) =>
          prefetchMoonshine(engineLoaderOptions<MoonshineLoaderOptions>(context)),
      }),
    );
  }
  if (engines.length === 0) {
    throw new SpeechSynthesisError(
      `model catalog is missing built-in speech models '${PHONON_MODEL_ID}' and '${MOONSHINE_MODEL_ID}'`,
      { code: "unknown_model", model: PHONON_MODEL_ID },
    );
  }
  return engines;
}

function voiceMatchesLanguage(voice: VoiceInfo, language: string): boolean {
  return normalizeSpeechLanguage(voice.language) === normalizeSpeechLanguage(language);
}

/** Lazy, fail-fast local speech registry with custom engine support. */
export class SpeechRegistry {
  private readonly engines = new Map<string, SpeechEngineDescriptor>();
  private readonly loaded = new Map<string, Promise<SpeechSynthesizer>>();

  public constructor(engines: SpeechEngineDescriptor[] = builtInSpeechEngines()) {
    for (const engine of engines) this.register(engine);
  }

  public register(engine: SpeechEngineDescriptor): void {
    if (engine.voices.length === 0) {
      throw new SpeechSynthesisError(`speech engine '${engine.id}' has no voices`, {
        code: "unsupported_voice",
        model: engine.id,
      });
    }
    if (engine.languages.length === 0) {
      throw new SpeechSynthesisError(`speech engine '${engine.id}' has no languages`, {
        code: "unsupported_language",
        model: engine.id,
      });
    }
    this.engines.set(engine.id, engine);
  }

  /** Register an app-supplied engine instance or factory without changing the SDK. */
  public registerSynthesizer(
    descriptor: Omit<SpeechEngineDescriptor, "load">,
    synthesizer:
      | SpeechSynthesizer
      | (() => Promise<SpeechSynthesizer> | SpeechSynthesizer),
  ): void {
    this.register({
      ...descriptor,
      load: async () =>
        typeof synthesizer === "function" ? await synthesizer() : synthesizer,
    });
  }

  public list(): SpeechEngineDescriptor[] {
    return [...this.engines.values()];
  }

  public get(id: string): SpeechEngineDescriptor | undefined {
    return this.engines.get(id);
  }

  public select(options: SpeechSelectOptions = {}): SpeechSelection {
    let engine: SpeechEngineDescriptor | undefined;
    const requestedLanguage =
      options.language === undefined ? undefined : normalizeSpeechLanguage(options.language);
    if (options.model !== undefined) {
      engine = this.engines.get(options.model);
      if (engine === undefined) {
        throw new SpeechSynthesisError(`unknown speech model '${options.model}'`, {
          code: "unknown_model",
          model: options.model,
        });
      }
      if (
        requestedLanguage !== undefined &&
        !engine.languages.some(
          (language) => normalizeSpeechLanguage(language) === requestedLanguage,
        )
      ) {
        throw new SpeechSynthesisError(
          `speech model '${engine.id}' does not support language '${options.language}'`,
          { code: "unsupported_language", model: engine.id, language: options.language },
        );
      }
    } else if (requestedLanguage === undefined) {
      const requestedVoice = options.voice;
      engine =
        requestedVoice === undefined
          ? undefined
          : this.list().find((candidate) =>
              candidate.voices.some((voice) => voice.id === requestedVoice),
            );
      if (engine === undefined) {
        const candidates = this.list().filter(
          (candidate) => candidate.default === true && !engineIsNonCommercial(candidate),
        );
        engine =
          candidates.sort((left, right) => (right.priority ?? 0) - (left.priority ?? 0))[0] ??
          this.list().find((candidate) => !engineIsNonCommercial(candidate));
      }
      if (engine === undefined) {
        throw new SpeechSynthesisError("no commercial speech engine is registered", {
          code: "unsupported_language",
        });
      }
    } else {
      const candidates = this.list().filter(
        (candidate) =>
          supportsLanguage(candidate, requestedLanguage) &&
          !engineIsNonCommercial(candidate) &&
          hasCommercialVoiceForLanguage(candidate, requestedLanguage),
      );
      engine = candidates.sort((left, right) => {
        const priority = (right.priority ?? 0) - (left.priority ?? 0);
        if (priority !== 0) return priority;
        return Number(right.default === true) - Number(left.default === true);
      })[0];
      if (engine === undefined) {
        throw new SpeechSynthesisError(
          `no commercial speech engine supports language '${options.language}'`,
          { code: "unsupported_language", language: options.language },
        );
      }
    }
    let voice: VoiceInfo | undefined;
    if (options.voice !== undefined) {
      voice = engine.voices.find((candidate) => candidate.id === options.voice);
      if (voice === undefined) {
        throw new SpeechSynthesisError(
          `speech model '${engine.id}' has no voice '${options.voice}'`,
          { code: "unsupported_voice", model: engine.id, voice: options.voice },
        );
      }
    }
    const language =
      requestedLanguage ??
      (voice === undefined
        ? normalizeSpeechLanguage(engine.languages[0]!)
        : normalizeSpeechLanguage(voice.language));
    if (voice !== undefined) {
      if (!voiceMatchesLanguage(voice, language)) {
        throw new SpeechSynthesisError(
          `voice '${voice.id}' speaks '${voice.language}', not '${options.language ?? language}'`,
          {
            code: "unsupported_voice",
            model: engine.id,
            voice: voice.id,
            language: options.language ?? language,
          },
        );
      }
    } else {
      const defaultVoice =
        engine.defaultVoice === undefined
          ? undefined
          : engine.voices.find((candidate) => candidate.id === engine.defaultVoice);
      voice =
        (defaultVoice !== undefined && voiceMatchesLanguage(defaultVoice, language)
          ? defaultVoice
          : undefined) ??
        engine.voices.find((candidate) => voiceMatchesLanguage(candidate, language));
      if (voice === undefined) {
        throw new SpeechSynthesisError(
          `speech model '${engine.id}' has no voice for language '${language}'`,
          { code: "unsupported_voice", model: engine.id, language },
        );
      }
    }
    const nonCommercial =
      engineIsNonCommercial(engine) || !licenseAllowsCommercialUse(voice.license);
    if (nonCommercial && options.acceptNonCommercial !== true) {
      const licenceDescription = !licenseAllowsCommercialUse(voice.license)
        ? `voice '${voice.id}' uses non-commercial licence ${voice.license}`
        : `speech model '${engine.id}' uses non-commercial licence ${engine.license}`;
      throw new SpeechSynthesisError(
        `${licenceDescription}; pass acceptNonCommercial: true to use it explicitly`,
        { code: "non_commercial_license", model: engine.id },
      );
    }
    return { model: engine, language, voice, nonCommercial };
  }

  /** Lazily load and cache the synthesizer selected by the same rules as prefetch. */
  public async load(options: SpeechRegistryOptions = {}): Promise<SpeechSynthesizer> {
    const selection = this.select(options);
    const engine = selection.model;
    if (engine.load === undefined) {
      throw new SpeechSynthesisError(
        `speech engine '${engine.id}' has no runtime loader configured`,
        { code: "synthesis_failed", model: engine.id },
      );
    }
    const key = `${engine.id}:${selection.language}:${selection.voice.id}`;
    const existing = this.loaded.get(key);
    if (existing !== undefined) return existing;
    const loading = engine.load({
      language: selection.language,
      voice: selection.voice.id,
      ...(options.assets === undefined ? {} : { assets: options.assets }),
      ...(options.loadOptions === undefined ? {} : { options: options.loadOptions }),
      ...(options.signal === undefined ? {} : { signal: options.signal }),
      ...(options.onDownloadProgress === undefined
        ? {}
        : { onDownloadProgress: options.onDownloadProgress }),
    });
    this.loaded.set(key, loading);
    try {
      return await loading;
    } catch (error) {
      this.loaded.delete(key);
      throw error;
    }
  }

  /** Download the selected engine's assets into cache without starting the runtime. */
  public async prefetchVoices(options: SpeechPrefetchOptions = {}): Promise<void> {
    const selection = this.select(options);
    const engine = selection.model;
    const context: SpeechPrefetchContext = {
      language: selection.language,
      voice: selection.voice.id,
      ...(options.assets === undefined ? {} : { assets: options.assets }),
      ...(options.loadOptions === undefined ? {} : { options: options.loadOptions }),
      ...(options.signal === undefined ? {} : { signal: options.signal }),
      ...(options.onDownloadProgress === undefined
        ? {}
        : { onDownloadProgress: options.onDownloadProgress }),
    };
    if (engine.prefetch !== undefined) {
      await engine.prefetch(context);
      return;
    }
    await this.load(options);
  }

  /** Close every loaded synthesizer and clear the cache. */
  public async close(): Promise<void> {
    const loaded = [...this.loaded.values()];
    this.loaded.clear();
    await Promise.allSettled(
      loaded.map(async (pending) => {
        const synthesizer = await pending;
        await synthesizer.close();
      }),
    );
  }
}

/** Convenience wrapper for the default built-in speech registry. */
export function createSpeechRegistry(
  engines: SpeechEngineDescriptor[] = builtInSpeechEngines(),
): SpeechRegistry {
  return new SpeechRegistry(engines);
}

/** Export catalog entry metadata for consumers surfacing speech licences/voices. */
export function speechModelMetadata(id: string): {
  license: string;
  attribution: string;
  licenseUrl?: string;
  source?: string;
  voices: VoiceInfo[];
  provisional?: boolean;
} | undefined {
  const entry = catalogModel(id);
  if (entry === undefined) return undefined;
  return {
    license: entry.license,
    attribution: entry.attribution,
    ...(entry.licenseUrl === undefined ? {} : { licenseUrl: entry.licenseUrl }),
    ...(entry.source === undefined ? {} : { source: entry.source }),
    voices: catalogVoices(entry),
    ...(entry.provisional === true ? { provisional: true } : {}),
  };
}
