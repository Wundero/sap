/** Generated model catalog types, lookup helpers, and licence metadata. */

import { MODEL_CATALOG as GENERATED_MODEL_CATALOG } from "./model-catalog.generated";

/** One pinned model asset from the generated catalog. */
export interface ModelCatalogAsset {
  /** Canonical runtime file name requested by loaders. */
  name: string;
  /** Immutable download URL for the stored file (gzip archive when compressed). */
  url: string;
  /** SHA-256 of the stored/downloaded bytes. */
  sha256: string;
  /** Byte length of the stored/downloaded file. */
  sizeBytes: number;
  /** Expected media type when served. */
  mediaType: string;
  /** Archive filename when it differs from the runtime `name`. */
  downloadName?: string;
  /** Compression applied to the stored file. */
  compression?: "gzip";
  /** SHA-256 of the runtime bytes after compression is removed. */
  runtimeSha256?: string;
  /** Byte length of the runtime bytes after compression is removed. */
  runtimeSizeBytes?: number;
  /** Asset role for multi-language speech models (model, voice, pronunciation). */
  role?: string;
  /** Language served by a language-specific pronunciation asset. */
  language?: string;
  /** Per-asset licence override (for example MIT Silero VAD). */
  license?: string;
  /** Per-asset attribution override. */
  attribution?: string;
  /** Upstream licence text URL override. */
  licenseUrl?: string;
  /** Upstream provenance/source for the asset. */
  source?: string;
}

/** One pinned voice in a speech synthesis model group. */
export interface ModelCatalogVoice {
  id: string;
  name: string;
  language: string;
  /** Runtime voice filename when it is stored as a model asset. */
  file?: string;
  /** SPDX licence identifier for the voice. */
  license: string;
  /** Required attribution text for the voice. */
  attribution: string;
  /** Upstream licence text URL, when available. */
  licenseUrl?: string;
  /** Upstream provenance/source for the voice. */
  source?: string;
  /** True when the voice or its default status is not yet approved. */
  provisional?: boolean;
}

/** One tinyasr language pack within the shared model catalog entry. */
export interface ModelCatalogPack {
  id: string;
  file: string;
  languages: readonly string[];
}

/** One model group in the generated catalog. */
export interface ModelCatalogEntry {
  id: string;
  name: string;
  version: string;
  languages?: readonly string[];
  detectsLanguage?: boolean;
  /** Alternate tinyasr language tags mapped to a catalog language code. */
  aliases?: Readonly<Record<string, string>>;
  /** tinyasr language packs and the languages each file supports. */
  packs?: readonly ModelCatalogPack[];
  /** SPDX licence identifier for the model or model group. */
  license: string;
  /** Required attribution text for the model or model group. */
  attribution: string;
  /** Upstream licence text URL, when available. */
  licenseUrl?: string;
  /** Upstream provenance/source for the model assets. */
  source?: string;
  /** True when the model or its default selection is not yet approved. */
  provisional?: boolean;
  /** Default voice id for speech synthesis models. */
  defaultVoice?: string;
  /** Pinned voice metadata for speech synthesis models. */
  voices?: readonly ModelCatalogVoice[];
  files: readonly ModelCatalogAsset[];
}


/** Licence metadata for a catalog asset, honoring per-asset overrides. */
export interface ModelCatalogLicense {
  license: string;
  attribution: string;
  licenseUrl?: string;
  source?: string;
}

/** All pinned model assets generated from `config/*.json`. */
export const MODEL_CATALOG: readonly ModelCatalogEntry[] = GENERATED_MODEL_CATALOG;

const CATALOG_BY_ID = new Map(MODEL_CATALOG.map((entry) => [entry.id, entry]));

/** Find a catalog entry by model id. */
export function catalogModel(id: string): ModelCatalogEntry | undefined {
  return CATALOG_BY_ID.get(id);
}

/** Find a catalog asset by model id and runtime or archive filename. */
export function catalogAsset(modelId: string, path: string): ModelCatalogAsset | undefined {
  const entry = CATALOG_BY_ID.get(modelId);
  if (entry === undefined) return undefined;
  return entry.files.find((file) => {
    if (file.name === path || file.downloadName === path) return true;
    try {
      return new URL(file.url).pathname.endsWith(`/${path}`);
    } catch {
      return false;
    }
  });
}

/** Read licence and attribution text for a model asset from the catalog. */
export function catalogAssetLicense(
  model: ModelCatalogEntry,
  asset: ModelCatalogAsset,
): ModelCatalogLicense {
  const license = asset.license ?? model.license;
  const attribution = asset.attribution ?? model.attribution;
  const overridden = asset.license !== undefined || asset.attribution !== undefined;
  const licenseUrl =
    asset.licenseUrl ?? (!overridden || license === model.license ? model.licenseUrl : undefined);
  const source = asset.source ?? model.source;
  return {
    license,
    attribution,
    ...(licenseUrl === undefined ? {} : { licenseUrl }),
    ...(source === undefined ? {} : { source }),
  };
}
