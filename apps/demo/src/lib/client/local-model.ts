import {
  LocalModelRegistry,
  createProxyAssetResolver,
  type LocalModelAssetResolver,
  type LocalTranscriberInstance,
  type LocalTranscriptUpdate,
  type ModelDownloadProgress,
} from "@sam-audio/client-sdk";
import type { PublicConfig } from "./types";

export interface LoadedLocalModel {
  modelId: string;
  modelName: string;
  instance: LocalTranscriberInstance;
  loadMs: number;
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
  if (!model?.load) throw new Error(`Unknown on-device model '${options.modelId}'`);
  const assets: LocalModelAssetResolver = createProxyAssetResolver(
    options.config.sapBaseUrl,
    model.id,
    {
      credentials: {
        getAccessToken: () => options.config.sapApiKey,
      },
    },
  );
  const started = performance.now();
  const instance = await model.load({
    language: options.language,
    assets,
    signal: options.signal,
    onDownloadProgress: options.onProgress,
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
