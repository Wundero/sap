/** tinyasr WebAssembly engine bindings; usable in a worker or headlessly (Bun/Node). */

export interface TinyAsrWord {
  text: string;
  /** Seconds from the start of the audio. */
  start: number;
  /** Seconds from the start of the audio. */
  end: number;
  /** True when this word continues the previous word without a space. */
  join?: boolean;
}

export type TinyAsrEvent =
  | { type: "commit"; words: TinyAsrWord[] }
  | { type: "replace"; words: TinyAsrWord[] }
  | { type: "partial"; open: TinyAsrWord[]; tail: TinyAsrWord[] }
  | { type: "eou"; at: number; p: number };

export interface TinyAsrSessionOptions {
  beam?: number;
  lowCpu?: boolean;
  terms?: string[];
}

export interface TinyAsrLanguagePrediction {
  language: string;
  probability: number;
}

interface TinyAsrExports {
  memory: WebAssembly.Memory;
  tinyasr_version?: () => number;
  tinyasr_alloc?: (len: number) => number;
  tinyasr_dealloc?: (ptr: number, len: number) => void;
  tinyasr_load?: (
    asr: number,
    asrLen: number,
    vad: number,
    vadLen: number,
    err: number,
    errLen: number,
  ) => number;
  tinyasr_free?: (model: number) => void;
  tinyasr_lang_count?: (model: number) => number;
  tinyasr_lang?: (model: number, index: number) => number;
  tinyasr_set_parallel_for?: (
    model: number,
    parallelFor: number,
    user: number,
    threads: number,
  ) => void;
  tinyasr_web_parallel_for?: () => number;
  tinyasr_clock?: () => number;
  tinyasr_session_new?: (
    model: number,
    lang: number,
    clock: number,
    beam: number,
    lowCpu: number,
    err: number,
    errLen: number,
  ) => number;
  tinyasr_session_push?: (session: number, pcm: number, count: number) => number;
  tinyasr_session_finish?: (session: number) => number;
  tinyasr_session_set_context?: (
    session: number,
    title: number,
    description: number,
    caption: number,
    score: number,
  ) => void;
  tinyasr_session_free?: (session: number) => void;
  tinyasr_file_new?: (
    model: number,
    lang: number,
    beam: number,
    err: number,
    errLen: number,
  ) => number;
  tinyasr_file_set_context?: (
    file: number,
    title: number,
    description: number,
    caption: number,
    score: number,
  ) => void;
  tinyasr_file_push?: (file: number, pcm: number, count: number) => void;
  tinyasr_file_finish?: (file: number) => void;
  tinyasr_file_next?: (file: number) => number;
  tinyasr_file_free?: (file: number) => void;
  tinylid_alloc?: (len: number) => number;
  tinylid_dealloc?: (ptr: number, len: number) => void;
  tinylid_load?: (model: number, len: number) => number;
  tinylid_free?: (lid: number) => void;
  tinylid_set_vad?: (lid: number, vad: number, len: number) => number;
  tinylid_detect?: (
    lid: number,
    pcm: number,
    count: number,
    candidates: number,
    langOut: number,
    langLen: number,
    probabilityOut: number,
  ) => number;
  tinylid_set_parallel_for?: (
    lid: number,
    parallelFor: number,
    user: number,
    threads: number,
  ) => void;
}

export interface TinyAsrEngineWrapOptions {
  /** Total worker threads (including the calling thread); 1 is single-threaded. */
  threads?: number;
}

const textEncoder = new TextEncoder();
const textDecoder = new TextDecoder();

function parseWords(value: unknown): TinyAsrWord[] {
  if (!Array.isArray(value)) return [];
  const words: TinyAsrWord[] = [];
  for (const entry of value) {
    if (typeof entry !== "object" || entry === null) continue;
    const record = entry as Record<string, unknown>;
    if (typeof record.text !== "string") continue;
    const start = typeof record.start === "number" && Number.isFinite(record.start) ? record.start : 0;
    const end = typeof record.end === "number" && Number.isFinite(record.end) ? record.end : start;
    words.push({
      text: record.text,
      start: Math.max(0, start),
      end: Math.max(0, end),
      ...(record.join === true ? { join: true } : {}),
    });
  }
  return words;
}

export function parseTinyAsrEvents(value: unknown): TinyAsrEvent[] {
  if (!Array.isArray(value)) return [];
  const events: TinyAsrEvent[] = [];
  for (const entry of value) {
    if (typeof entry !== "object" || entry === null) continue;
    const record = entry as Record<string, unknown>;
    switch (record.type) {
      case "commit":
      case "replace":
        events.push({ type: record.type, words: parseWords(record.words) });
        break;
      case "partial":
        events.push({
          type: "partial",
          open: parseWords(record.open),
          tail: parseWords(record.tail),
        });
        break;
      case "eou": {
        const at = typeof record.at === "number" && Number.isFinite(record.at) ? record.at : 0;
        const p = typeof record.p === "number" && Number.isFinite(record.p) ? record.p : 0;
        events.push({ type: "eou", at: Math.max(0, at), p });
        break;
      }
      default:
        break;
    }
  }
  return events;
}

export class TinyAsrEngine {
  private readonly models = new Set<number>();
  private readonly sessions = new Set<number>();
  private readonly files = new Set<number>();
  private readonly lids = new Set<number>();
  private closed = false;

  private constructor(
    private readonly exports: TinyAsrExports,
    private readonly memory: WebAssembly.Memory,
    private readonly threads: number,
  ) {}

  /** Instantiate a single-threaded tinyasr WebAssembly build. */
  public static instantiate(
    bytes: ArrayBuffer | Uint8Array,
    env: { now?: () => number } = {},
  ): TinyAsrEngine {
    const source = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const module = new WebAssembly.Module(source as unknown as BufferSource);
    const now = env.now ?? (() => performance.now() / 1000);
    const instance = new WebAssembly.Instance(module, { env: { now } });
    const exports = instance.exports as unknown as TinyAsrExports;
    if (exports.memory === undefined) throw new Error("tinyasr WebAssembly module has no memory export");
    return new TinyAsrEngine(exports, exports.memory, 1);
  }

  /**
   * Wrap an already-instantiated module (used by the threaded browser worker,
   * where the instance shares memory with helper workers).
   */
  public static wrap(
    exports: WebAssembly.Exports,
    memory: WebAssembly.Memory,
    options: TinyAsrEngineWrapOptions = {},
  ): TinyAsrEngine {
    const typed = exports as unknown as TinyAsrExports;
    if (typed.memory === undefined) typed.memory = memory;
    return new TinyAsrEngine(typed, memory, Math.max(1, Math.floor(options.threads ?? 1)));
  }

  public get version(): number {
    return this.exports.tinyasr_version?.() ?? 0;
  }

  public get threadCount(): number {
    return this.threads;
  }

  public get isClosed(): boolean {
    return this.closed;
  }

  private requireFunction<K extends keyof TinyAsrExports>(name: K): NonNullable<TinyAsrExports[K]> {
    const fn = this.exports[name];
    if (typeof fn !== "function") {
      throw new Error(`tinyasr WebAssembly module is missing export '${String(name)}'`);
    }
    return fn as NonNullable<TinyAsrExports[K]>;
  }

  private alloc(len: number): number {
    const alloc = this.requireFunction("tinyasr_alloc");
    return alloc(Math.max(1, len));
  }

  private dealloc(ptr: number, len: number): void {
    this.requireFunction("tinyasr_dealloc")(ptr, len);
  }

  private putBytes(bytes: Uint8Array): [number, number] {
    const ptr = this.alloc(bytes.length);
    if (bytes.length > 0) {
      new Uint8Array(this.memory.buffer, ptr, bytes.length).set(bytes);
    }
    return [ptr, bytes.length];
  }

  private putString(value: string): [number, number] {
    const bytes = textEncoder.encode(`${value}\0`);
    return this.putBytes(bytes);
  }

  private readString(ptr: number): string {
    if (ptr === 0) return "";
    const view = new Uint8Array(this.memory.buffer);
    let end = ptr;
    while (end < view.length && view[end] !== 0) end += 1;
    return textDecoder.decode(view.subarray(ptr, end));
  }

  private readError(errPtr: number, errLen: number): string {
    const message = this.readString(errPtr).trim();
    this.dealloc(errPtr, errLen);
    return message;
  }

  private putPcm(samples: Float32Array): [number, number] {
    const len = samples.length * 4;
    const ptr = this.alloc(len);
    if (samples.length > 0) {
      new Float32Array(this.memory.buffer, ptr, samples.length).set(samples);
    }
    return [ptr, len];
  }

  private readJson(ptr: number): unknown {
    if (ptr === 0) return [];
    const text = this.readString(ptr);
    if (text.length === 0) return [];
    try {
      return JSON.parse(text);
    } catch (error) {
      throw new Error(`tinyasr returned invalid JSON: ${error instanceof Error ? error.message : String(error)}`);
    }
  }

  private applyParallel(
    handle: number,
    setParallel: ((handle: number, fn: number, user: number, threads: number) => void) | undefined,
    parallelFn: (() => number) | undefined,
  ): void {
    if (this.threads <= 1 || setParallel === undefined || parallelFn === undefined) return;
    setParallel(handle, parallelFn(), 0, this.threads);
  }

  private setContext(
    kind: "session" | "file",
    handle: number,
    terms: readonly string[] | undefined,
  ): void {
    if (terms === undefined || terms.length === 0) return;
    const title = terms.join(", ");
    const [titlePtr, titleLen] = this.putString(title);
    if (kind === "session") {
      this.requireFunction("tinyasr_session_set_context")(handle, titlePtr, 0, 0, 0);
    } else {
      this.requireFunction("tinyasr_file_set_context")(handle, titlePtr, 0, 0, 0);
    }
    this.dealloc(titlePtr, titleLen);
  }

  /** Load one tinyasr pack together with Silero VAD; returns a model handle. */
  public loadModels(asr: Uint8Array, vad: Uint8Array): number {
    this.assertOpen();
    const [asrPtr, asrLen] = this.putBytes(asr);
    const [vadPtr, vadLen] = this.putBytes(vad);
    const errLen = 512;
    const errPtr = this.alloc(errLen);
    let model: number;
    try {
      model = this.requireFunction("tinyasr_load")(asrPtr, asrLen, vadPtr, vadLen, errPtr, errLen);
    } finally {
      this.dealloc(asrPtr, asrLen);
      this.dealloc(vadPtr, vadLen);
    }
    if (model === 0) {
      const message = this.readError(errPtr, errLen);
      throw new Error(message.length > 0 ? message : "tinyasr could not load the model");
    }
    this.dealloc(errPtr, errLen);
    this.models.add(model);
    this.applyParallel(
      model,
      this.exports.tinyasr_set_parallel_for?.bind(this.exports),
      this.exports.tinyasr_web_parallel_for?.bind(this.exports),
    );
    return model;
  }

  public modelLanguages(model: number): string[] {
    const count = this.requireFunction("tinyasr_lang_count")(model);
    const languages: string[] = [];
    for (let index = 0; index < count; index++) {
      const ptr = this.requireFunction("tinyasr_lang")(model, index);
      const language = this.readString(ptr);
      if (language.length > 0) languages.push(language);
    }
    return languages;
  }

  public freeModel(model: number): void {
    if (!this.models.delete(model)) return;
    this.requireFunction("tinyasr_free")(model);
  }

  public createSession(
    model: number,
    language: string,
    options: TinyAsrSessionOptions = {},
  ): number {
    this.assertOpen();
    const [langPtr, langLen] = this.putString(language);
    const errLen = 512;
    const errPtr = this.alloc(errLen);
    let session: number;
    try {
      session = this.requireFunction("tinyasr_session_new")(
        model,
        langPtr,
        this.requireFunction("tinyasr_clock")(),
        options.beam ?? 1,
        options.lowCpu === true ? 1 : 0,
        errPtr,
        errLen,
      );
    } finally {
      this.dealloc(langPtr, langLen);
    }
    if (session === 0) {
      const message = this.readError(errPtr, errLen);
      throw new Error(message.length > 0 ? message : "tinyasr could not start a session");
    }
    this.dealloc(errPtr, errLen);
    this.sessions.add(session);
    this.setContext("session", session, options.terms);
    return session;
  }

  public sessionPush(session: number, samples: Float32Array): TinyAsrEvent[] {
    this.assertOpen();
    const [pcmPtr, pcmLen] = this.putPcm(samples);
    try {
      const ptr = this.requireFunction("tinyasr_session_push")(session, pcmPtr, samples.length);
      return parseTinyAsrEvents(this.readJson(ptr));
    } finally {
      this.dealloc(pcmPtr, pcmLen);
    }
  }

  public sessionFinish(session: number): TinyAsrEvent[] {
    this.assertOpen();
    const ptr = this.requireFunction("tinyasr_session_finish")(session);
    return parseTinyAsrEvents(this.readJson(ptr));
  }

  public freeSession(session: number): void {
    if (!this.sessions.delete(session)) return;
    this.requireFunction("tinyasr_session_free")(session);
  }

  public createFile(
    model: number,
    language: string,
    options: TinyAsrSessionOptions = {},
  ): number {
    this.assertOpen();
    const [langPtr, langLen] = this.putString(language);
    const errLen = 512;
    const errPtr = this.alloc(errLen);
    let file: number;
    try {
      file = this.requireFunction("tinyasr_file_new")(
        model,
        langPtr,
        options.beam ?? 1,
        errPtr,
        errLen,
      );
    } finally {
      this.dealloc(langPtr, langLen);
    }
    if (file === 0) {
      const message = this.readError(errPtr, errLen);
      throw new Error(message.length > 0 ? message : "tinyasr could not start file transcription");
    }
    this.dealloc(errPtr, errLen);
    this.files.add(file);
    this.setContext("file", file, options.terms);
    return file;
  }

  public filePush(file: number, samples: Float32Array): TinyAsrWord[][] {
    this.assertOpen();
    const [pcmPtr, pcmLen] = this.putPcm(samples);
    try {
      this.requireFunction("tinyasr_file_push")(file, pcmPtr, samples.length);
    } finally {
      this.dealloc(pcmPtr, pcmLen);
    }
    return this.drainFile(file);
  }

  public fileFinish(file: number): TinyAsrWord[][] {
    this.assertOpen();
    this.requireFunction("tinyasr_file_finish")(file);
    return this.drainFile(file);
  }

  private drainFile(file: number): TinyAsrWord[][] {
    const pieces: TinyAsrWord[][] = [];
    for (;;) {
      const ptr = this.requireFunction("tinyasr_file_next")(file);
      if (ptr === 0) break;
      const value = this.readJson(ptr);
      if (Array.isArray(value)) {
        const words = parseWords(value);
        if (words.length > 0) pieces.push(words);
      }
    }
    return pieces;
  }

  public freeFile(file: number): void {
    if (!this.files.delete(file)) return;
    this.requireFunction("tinyasr_file_free")(file);
  }

  /** Load tinylid; optionally load Silero VAD so detectLanguage hears speech only. */
  public loadLid(model: Uint8Array, vad?: Uint8Array): number {
    this.assertOpen();
    const alloc = this.exports.tinylid_alloc ?? this.exports.tinyasr_alloc;
    const dealloc = this.exports.tinylid_dealloc ?? this.exports.tinyasr_dealloc;
    if (alloc === undefined || dealloc === undefined) {
      throw new Error("tinyasr WebAssembly module is missing tinylid exports");
    }
    const modelPtr = alloc(Math.max(1, model.length));
    new Uint8Array(this.memory.buffer, modelPtr, model.length).set(model);
    let lid: number;
    try {
      lid = this.requireFunction("tinylid_load")(modelPtr, model.length);
    } finally {
      dealloc(modelPtr, model.length);
    }
    if (lid === 0) throw new Error("tinylid could not load the language identifier model");
    this.lids.add(lid);
    if (vad !== undefined && vad.length > 0) {
      const vadPtr = alloc(Math.max(1, vad.length));
      new Uint8Array(this.memory.buffer, vadPtr, vad.length).set(vad);
      let rc = 0;
      try {
        rc = this.requireFunction("tinylid_set_vad")(lid, vadPtr, vad.length);
      } finally {
        dealloc(vadPtr, vad.length);
      }
      if (rc !== 0) {
        this.lids.delete(lid);
        this.requireFunction("tinylid_free")(lid);
        throw new Error("tinylid rejected the Silero VAD model");
      }
    }
    this.applyParallel(
      lid,
      this.exports.tinylid_set_parallel_for?.bind(this.exports),
      this.exports.tinyasr_web_parallel_for?.bind(this.exports),
    );
    return lid;
  }

  public detectLanguage(
    lid: number,
    samples: Float32Array,
    candidates?: string,
  ): TinyAsrLanguagePrediction | null {
    this.assertOpen();
    const [pcmPtr, pcmLen] = this.putPcm(samples);
    const langLen = 32;
    const langPtr = this.alloc(langLen);
    const probabilityCount = 4;
    const probabilityPtr = this.alloc(probabilityCount);
    let candidatesPtr = 0;
    let candidatesLen = 0;
    if (candidates !== undefined && candidates.trim().length > 0) {
      [candidatesPtr, candidatesLen] = this.putString(candidates);
    }
    try {
      const rc = this.requireFunction("tinylid_detect")(
        lid,
        pcmPtr,
        samples.length,
        candidatesPtr,
        langPtr,
        langLen,
        probabilityPtr,
      );
      if (rc < 0) throw new Error("tinylid detect failed");
      if (rc === 0) return null;
      const language = this.readString(langPtr);
      if (language.length === 0) return null;
      const probability = new Float32Array(this.memory.buffer, probabilityPtr, 1)[0] ?? 0;
      return { language, probability };
    } finally {
      this.dealloc(pcmPtr, pcmLen);
      this.dealloc(langPtr, langLen);
      this.dealloc(probabilityPtr, probabilityCount);
      if (candidatesPtr !== 0) this.dealloc(candidatesPtr, candidatesLen);
    }
  }

  public freeLid(lid: number): void {
    if (!this.lids.delete(lid)) return;
    this.requireFunction("tinylid_free")(lid);
  }

  /** Release every model, session, file, and tinylid handle. Safe to call twice. */
  public dispose(): void {
    if (this.closed) return;
    this.closed = true;
    for (const session of this.sessions) {
      try {
        this.exports.tinyasr_session_free?.(session);
      } catch {
        // Best-effort release; continue freeing the rest.
      }
    }
    for (const file of this.files) {
      try {
        this.exports.tinyasr_file_free?.(file);
      } catch {
        // Best-effort release; continue freeing the rest.
      }
    }
    for (const model of this.models) {
      try {
        this.exports.tinyasr_free?.(model);
      } catch {
        // Best-effort release; continue freeing the rest.
      }
    }
    for (const lid of this.lids) {
      try {
        this.exports.tinylid_free?.(lid);
      } catch {
        // Best-effort release; continue freeing the rest.
      }
    }
    this.sessions.clear();
    this.files.clear();
    this.models.clear();
    this.lids.clear();
  }

  private assertOpen(): void {
    if (this.closed) throw new Error("tinyasr engine is closed");
  }
}
