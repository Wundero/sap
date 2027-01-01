/**
 * Client-only transcription and speech synthesis entry point
 * (`@sam-audio/client-sdk/local`). Contains no sap server client,
 * recording/upload code, service worker, or credentials.
 */

export {
  LocalModelRegistry,
  PINNED_MODEL_FILES,
  ModelAssetError,
  builtInModels,
  createDirectAssetResolver,
  detectWebGpuCapability,
  fromPcmStream,
  fromSegmentFunction,
  fromStreamFunction,
  loadCactusWhistle,
  loadMoonshineModel,
  loadParakeetModel,
  requestPersistentModelStorage,
} from "./local-engine";
export type {
  BuiltInLoaderOptions,
  DirectAssetResolverConfig,
  DirectAssetResolverOptions,
  LocalModelAssetResolver,
  LocalModelDescriptor,
  LocalModelLoadContext,
  LocalPcmFrame,
  LocalTranscriptUpdate,
  LocalTranscriptWord,
  LocalTranscriberInstance,
  LocalTranscriptionInput,
  LocalTranscriptionMode,
  ModelAssetErrorCode,
  ModelAssetErrorInit,
  ModelAssetRequestOptions,
  ModelDownloadProgress,
  PinnedModelFile,
  RegistrySelection,
  SegmentTranscriberFn,
  StreamTranscriberFn,
} from "./local-engine";
export {
  loadTinyAsrModel,
  planTinyAsrFiles,
  resolveTinyAsrPack,
  tinyAsrPrefetchFiles,
  tinyAsrSupportedLanguages,
  tinyAsrSupportsLanguage,
} from "./tinyasr";
export type { TinyAsrFilePlan, TinyAsrPackSelection, TinyAsrSelectionOptions } from "./tinyasr";
export type {
  TinyAsrEvent,
  TinyAsrLanguagePrediction,
  TinyAsrSessionOptions,
  TinyAsrWord,
} from "./tinyasr-engine";
export type { TinyAsrBackend } from "./tinyasr-protocol";
export {
  LOCAL_MODEL_DEFAULT_ID,
  createLocalTranscriber,
  prefetchModels,
} from "./local-transcriber";
export { createLocalVoiceTranscriber } from "./voice-local";
export type { VoiceTranscriber } from "./voice-types";
export type {
  LocalModelAssetOptions,
  LocalModelSelection,
  LocalTranscribeOptions,
  LocalTranscriber,
  LocalTranscriberAudio,
  LocalTranscriberOptions,
  LocalTranscriptionResult,
  PrefetchOptions,
  PrefetchResult,
  PrefetchSelection,
} from "./local-transcriber";
export {
  MODEL_CATALOG,
  catalogAsset,
  catalogAssetLicense,
  catalogModel,
} from "./model-catalog";
export type {
  ModelCatalogAsset,
  ModelCatalogEntry,
  ModelCatalogLicense,
  ModelCatalogPack,
} from "./model-catalog";

export * from "./speech";
export * from "./phonon";
export * from "./moonshine";
export * from "./local-speech";
