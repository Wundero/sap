/** Message protocol between the tinyasr loader and its Web Worker / direct backend. */

import type {
  TinyAsrEvent,
  TinyAsrLanguagePrediction,
  TinyAsrSessionOptions,
  TinyAsrWord,
} from "./tinyasr-engine";

export type TinyAsrBackendRequest =
  | {
      id: number;
      type: "init";
      wasm: ArrayBuffer;
      threads?: number;
      fallbackWasm?: ArrayBuffer;
    }
  | { id: number; type: "load-models"; asr: Uint8Array; vad: Uint8Array }
  | { id: number; type: "free-model"; model: number }
  | { id: number; type: "load-lid"; model: Uint8Array; vad?: Uint8Array }
  | {
      id: number;
      type: "detect-language";
      lid: number;
      samples: Float32Array;
      candidates?: string;
    }
  | { id: number; type: "free-lid"; lid: number }
  | {
      id: number;
      type: "create-session";
      model: number;
      language: string;
      options?: TinyAsrSessionOptions;
    }
  | { id: number; type: "session-push"; session: number; samples: Float32Array }
  | { id: number; type: "session-finish"; session: number }
  | { id: number; type: "free-session"; session: number }
  | {
      id: number;
      type: "create-file";
      model: number;
      language: string;
      options?: TinyAsrSessionOptions;
    }
  | { id: number; type: "file-push"; file: number; samples: Float32Array }
  | { id: number; type: "file-finish"; file: number }
  | { id: number; type: "free-file"; file: number }
  | { id: number; type: "close" };

export type TinyAsrBackendResult =
  | { model: number; languages: string[] }
  | TinyAsrLanguagePrediction
  | null
  | number
  | TinyAsrEvent[]
  | TinyAsrWord[][]
  | void;

export type TinyAsrWorkerResponse =
  | { id: number; ok: true; result: TinyAsrBackendResult }
  | { id: number; ok: false; error: string };

export interface TinyAsrBackend {
  loadModels(asr: Uint8Array, vad: Uint8Array): Promise<{ model: number; languages: string[] }>;
  freeModel(model: number): Promise<void>;
  loadLid(model: Uint8Array, vad?: Uint8Array): Promise<number>;
  detectLanguage(
    lid: number,
    samples: Float32Array,
    candidates?: string,
  ): Promise<TinyAsrLanguagePrediction | null>;
  freeLid(lid: number): Promise<void>;
  createSession(
    model: number,
    language: string,
    options?: TinyAsrSessionOptions,
  ): Promise<number>;
  sessionPush(session: number, samples: Float32Array): Promise<TinyAsrEvent[]>;
  sessionFinish(session: number): Promise<TinyAsrEvent[]>;
  freeSession(session: number): Promise<void>;
  createFile(model: number, language: string, options?: TinyAsrSessionOptions): Promise<number>;
  filePush(file: number, samples: Float32Array): Promise<TinyAsrWord[][]>;
  fileFinish(file: number): Promise<TinyAsrWord[][]>;
  freeFile(file: number): Promise<void>;
  close(): Promise<void>;
}
