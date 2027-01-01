/** Direct (headless) and Worker-backed adapters for the tinyasr WebAssembly engine. */

import { TinyAsrEngine } from "./tinyasr-engine";
import type { TinyAsrBackend } from "./tinyasr-protocol";

export class TinyAsrDirectBackend implements TinyAsrBackend {
  private engine: TinyAsrEngine | null = null;

  public async init(wasm: ArrayBuffer | Uint8Array): Promise<void> {
    this.engine?.dispose();
    this.engine = TinyAsrEngine.instantiate(wasm);
  }

  private requireEngine(): TinyAsrEngine {
    if (this.engine === null) throw new Error("tinyasr backend is not initialized");
    return this.engine;
  }

  public async loadModels(
    asr: Uint8Array,
    vad: Uint8Array,
  ): Promise<{ model: number; languages: string[] }> {
    const engine = this.requireEngine();
    const model = engine.loadModels(asr, vad);
    return { model, languages: engine.modelLanguages(model) };
  }

  public async freeModel(model: number): Promise<void> {
    this.engine?.freeModel(model);
  }

  public async loadLid(model: Uint8Array, vad?: Uint8Array): Promise<number> {
    return this.requireEngine().loadLid(model, vad);
  }

  public async detectLanguage(
    lid: number,
    samples: Float32Array,
    candidates?: string,
  ) {
    return this.requireEngine().detectLanguage(lid, samples, candidates);
  }

  public async freeLid(lid: number): Promise<void> {
    this.engine?.freeLid(lid);
  }

  public async createSession(
    model: number,
    language: string,
    options?: Parameters<TinyAsrEngine["createSession"]>[2],
  ): Promise<number> {
    return this.requireEngine().createSession(model, language, options);
  }

  public async sessionPush(session: number, samples: Float32Array) {
    return this.requireEngine().sessionPush(session, samples);
  }

  public async sessionFinish(session: number) {
    return this.requireEngine().sessionFinish(session);
  }

  public async freeSession(session: number): Promise<void> {
    this.engine?.freeSession(session);
  }

  public async createFile(
    model: number,
    language: string,
    options?: Parameters<TinyAsrEngine["createFile"]>[2],
  ): Promise<number> {
    return this.requireEngine().createFile(model, language, options);
  }

  public async filePush(file: number, samples: Float32Array) {
    return this.requireEngine().filePush(file, samples);
  }

  public async fileFinish(file: number) {
    return this.requireEngine().fileFinish(file);
  }

  public async freeFile(file: number): Promise<void> {
    this.engine?.freeFile(file);
  }

  public async close(): Promise<void> {
    const engine = this.engine;
    this.engine = null;
    engine?.dispose();
  }
}

export interface TinyAsrWorkerLike {
  postMessage(message: unknown, transfer?: readonly Transferable[]): void;
  terminate(): void;
  onmessage: ((event: { data: unknown }) => void) | null;
  onerror?: ((event: unknown) => void) | null;
}

export class TinyAsrWorkerBackend implements TinyAsrBackend {
  private nextId = 0;
  private closed = false;
  private readonly pending = new Map<
    number,
    { resolve: (value: any) => void; reject: (error: Error) => void }
  >();

  public constructor(private readonly worker: TinyAsrWorkerLike) {
    worker.onmessage = (event) => this.onMessage(event.data);
    worker.onerror = () => this.failAll(new Error("tinyasr worker failed"));
  }

  public async init(
    wasm: ArrayBuffer | Uint8Array,
    threads?: number,
    fallbackWasm?: ArrayBuffer | Uint8Array,
  ): Promise<void> {
    // Copy before transfer so caller buffers remain valid if Worker init fails and we fall back.
    const buffer =
      wasm instanceof ArrayBuffer
        ? wasm.slice(0)
        : wasm.buffer.slice(wasm.byteOffset, wasm.byteOffset + wasm.byteLength);
    const fallback =
      fallbackWasm === undefined
        ? undefined
        : fallbackWasm instanceof ArrayBuffer
          ? fallbackWasm.slice(0)
          : fallbackWasm.buffer.slice(
              fallbackWasm.byteOffset,
              fallbackWasm.byteOffset + fallbackWasm.byteLength,
            );
    const transfer: Transferable[] = [buffer as ArrayBuffer];
    if (fallback !== undefined) transfer.push(fallback as ArrayBuffer);
    await this.request(
      {
        type: "init",
        wasm: buffer as ArrayBuffer,
        ...(threads === undefined ? {} : { threads }),
        ...(fallback === undefined ? {} : { fallbackWasm: fallback as ArrayBuffer }),
      },
      transfer,
    );
  }

  public async loadModels(asr: Uint8Array, vad: Uint8Array) {
    return (await this.request({ type: "load-models", asr, vad })) as {
      model: number;
      languages: string[];
    };
  }

  public async freeModel(model: number): Promise<void> {
    await this.request({ type: "free-model", model });
  }

  public async loadLid(model: Uint8Array, vad?: Uint8Array): Promise<number> {
    return (await this.request({ type: "load-lid", model, vad })) as number;
  }

  public async detectLanguage(lid: number, samples: Float32Array, candidates?: string) {
    return (await this.request({ type: "detect-language", lid, samples, candidates })) as
      | { language: string; probability: number }
      | null;
  }

  public async freeLid(lid: number): Promise<void> {
    await this.request({ type: "free-lid", lid });
  }

  public async createSession(
    model: number,
    language: string,
    options?: Parameters<TinyAsrBackend["createSession"]>[2],
  ): Promise<number> {
    return (await this.request({ type: "create-session", model, language, options })) as number;
  }

  public async sessionPush(session: number, samples: Float32Array) {
    return (await this.request({ type: "session-push", session, samples })) as ReturnType<
      TinyAsrBackend["sessionPush"]
    > extends Promise<infer T>
      ? T
      : never;
  }

  public async sessionFinish(session: number) {
    return (await this.request({ type: "session-finish", session })) as Awaited<
      ReturnType<TinyAsrBackend["sessionFinish"]>
    >;
  }

  public async freeSession(session: number): Promise<void> {
    await this.request({ type: "free-session", session });
  }

  public async createFile(
    model: number,
    language: string,
    options?: Parameters<TinyAsrBackend["createFile"]>[2],
  ): Promise<number> {
    return (await this.request({ type: "create-file", model, language, options })) as number;
  }

  public async filePush(file: number, samples: Float32Array) {
    return (await this.request({ type: "file-push", file, samples })) as Awaited<
      ReturnType<TinyAsrBackend["filePush"]>
    >;
  }

  public async fileFinish(file: number) {
    return (await this.request({ type: "file-finish", file })) as Awaited<
      ReturnType<TinyAsrBackend["fileFinish"]>
    >;
  }

  public async freeFile(file: number): Promise<void> {
    await this.request({ type: "free-file", file });
  }

  public async close(): Promise<void> {
    if (this.closed) return;
    this.closed = true;
    try {
      this.worker.postMessage({ id: ++this.nextId, type: "close" });
    } catch {
      // The worker may already be gone; terminate below regardless.
    }
    this.worker.onmessage = null;
    this.worker.onerror = null;
    this.worker.terminate();
    this.failAll(new Error("tinyasr worker closed"));
  }

  private request(
    message: Record<string, unknown> & { type: string },
    transfer?: readonly Transferable[],
  ): Promise<unknown> {
    if (this.closed) return Promise.reject(new Error("tinyasr worker backend is closed"));
    const id = ++this.nextId;
    return new Promise<unknown>((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      try {
        this.worker.postMessage({ ...message, id }, transfer);
      } catch (error) {
        this.pending.delete(id);
        reject(error instanceof Error ? error : new Error(String(error)));
      }
    });
  }

  private onMessage(data: unknown): void {
    if (typeof data !== "object" || data === null) return;
    const response = data as {
      id?: unknown;
      ok?: unknown;
      result?: unknown;
      error?: unknown;
    };
    if (typeof response.id !== "number") return;
    const waiter = this.pending.get(response.id);
    if (waiter === undefined) return;
    this.pending.delete(response.id);
    if (response.ok === true) waiter.resolve(response.result);
    else waiter.reject(new Error(typeof response.error === "string" ? response.error : "tinyasr worker error"));
  }

  private failAll(error: Error): void {
    for (const waiter of this.pending.values()) waiter.reject(error);
    this.pending.clear();
  }
}
