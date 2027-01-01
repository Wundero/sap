import {
  LocalModelRegistry,
  createProxyAssetResolver,
  loadCactusWhistle,
  type LocalModelAssetResolver,
  type LocalTranscriberInstance,
  type LocalTranscriptUpdate,
  type ModelDownloadProgress,
} from "@sam-audio/client-sdk";
import { BROWSER_MODEL_IDS } from "@/lib/models";
import type { PublicConfig } from "./types";

export interface LoadedLocalModel {
  modelId: string;
  modelName: string;
  instance: LocalTranscriberInstance;
  loadMs: number;
}

/**
 * The SDK loader accepts an injected runtime. Resolve it here with a literal
 * import so the app bundler ships it.
 */
async function resolveRuntime(modelId: string): Promise<unknown> {
  if (modelId === "cactus-whistle")
    return await import("cactus-needle/browser");
  return undefined;
}

export async function loadLocalModel(options: {
  modelId: string;
  language?: string;
  config: PublicConfig;
  signal?: AbortSignal;
  onProgress?: (progress: ModelDownloadProgress) => void;
}): Promise<LoadedLocalModel> {
  const registry = new LocalModelRegistry();
  const model = registry.get(options.modelId);
  if (!model) throw new Error(`Unknown on-device model '${options.modelId}'`);
  if (
    !BROWSER_MODEL_IDS.includes(model.id as (typeof BROWSER_MODEL_IDS)[number])
  ) {
    throw new Error(`Model '${model.id}' is not bundled by this demo`);
  }
  const assets: LocalModelAssetResolver = createProxyAssetResolver(
    options.config.sapBaseUrl,
    model.id,
    {
      credentials: {
        getAccessToken: () => options.config.sapApiKey,
      },
    },
  );
  const loaderOptions = {
    signal: options.signal,
    onDownloadProgress: options.onProgress,
  };

  const started = performance.now();
  const runtime = await resolveRuntime(model.id);
  const instance: LocalTranscriberInstance = await loadCactusWhistle(assets, {
    ...loaderOptions,
    runtime,
  });

  return {
    modelId: model.id,
    modelName: model.name,
    instance,
    loadMs: performance.now() - started,
  };
}

/** Observe drafting while keeping the SDK provider contract unchanged. */
export function instrumentProvider(
  instance: LocalTranscriberInstance,
  onUpdate: (update: LocalTranscriptUpdate) => void,
): LocalTranscriberInstance {
  const wrap = (source: AsyncIterable<LocalTranscriptUpdate>) =>
    (async function* () {
      for await (const update of source) {
        onUpdate(update);
        yield update;
      }
    })();

  return {
    transcribe(input) {
      return wrap(instance.transcribe(input));
    },
    ...(instance.flush
      ? {
          flush() {
            return wrap(instance.flush!());
          },
        }
      : {}),
    ...(instance.close
      ? {
          close() {
            return instance.close!();
          },
        }
      : {}),
  };
}
