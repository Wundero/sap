/** Web Worker host for tinyasr: keeps WebAssembly inference off the page thread. */

import { TinyAsrEngine } from "./tinyasr-engine";
import type { TinyAsrBackendRequest, TinyAsrWorkerResponse } from "./tinyasr-protocol";

const HELPER_SOURCE = `
onmessage = ev => {
  const w = ev.data;
  const e = new WebAssembly.Instance(w.mod, {
    env: {
      memory: w.memory,
      now: () => performance.now() / 1000,
      parallel_for: () => { throw new Error("nested parallel step"); },
    },
  }).exports;
  e.__stack_pointer.value = w.top;
  e.__wasm_init_tls(w.tls);
  postMessage("up");
  const ctl = w.ctl, runTask = e[w.name + "_web_task"];
  let seen = 0;
  for (;;) {
    for (let k = 0; Atomics.load(ctl, 0) === seen; k++) {
      if (k > w.spin) Atomics.wait(ctl, 0, seen);
    }
    seen = Atomics.load(ctl, 0);
    const n = ctl[1], task = ctl[4], ctx = ctl[5];
    for (;;) {
      const i = Atomics.add(ctl, 2, 1);
      if (i >= n) break;
      runTask(task, ctx, i);
    }
    Atomics.add(ctl, 3, 1);
    Atomics.notify(ctl, 3);
  }
};
`;

const SPIN = 2000;

async function createThreadedEngine(
  bytes: ArrayBuffer,
  threads: number,
): Promise<TinyAsrEngine> {
  const module = new WebAssembly.Module(bytes);
  const exportsList = WebAssembly.Module.exports(module).map((entry) => entry.name);
  if (!exportsList.includes("tinyasr_web_task")) {
    throw new Error("threaded tinyasr build has no task export");
  }
  const memory = new WebAssembly.Memory({ initial: 1024, maximum: 16384, shared: true });
  const ctl = new Int32Array(new SharedArrayBuffer(64));
  const helpers: Worker[] = [];
  let runTask: (task: number, ctx: number, index: number) => void = () => {
    throw new Error("tinyasr helper task called before initialization");
  };
  const parallelFor = (n: number, task: number, ctx: number): void => {
    ctl[1] = n;
    ctl[4] = task;
    ctl[5] = ctx;
    Atomics.store(ctl, 2, 0);
    Atomics.store(ctl, 3, 0);
    Atomics.add(ctl, 0, 1);
    Atomics.notify(ctl, 0);
    for (;;) {
      const index = Atomics.add(ctl, 2, 1);
      if (index >= n) break;
      runTask(task, ctx, index);
    }
    for (let k = 0, done = 0; (done = Atomics.load(ctl, 3)) < helpers.length; k++) {
      if (k > SPIN) Atomics.wait(ctl, 3, done, 1);
    }
  };
  let helperUrl: string | undefined;
  try {
    const instance = new WebAssembly.Instance(module, {
      env: {
        memory,
        now: () => performance.now() / 1000,
        parallel_for: parallelFor,
      },
    });
    const exports = instance.exports as unknown as Record<string, any>;
    if (typeof exports.tinyasr_web_task !== "function") {
      throw new Error("threaded tinyasr build has no task export");
    }
    runTask = exports.tinyasr_web_task;
    helperUrl = URL.createObjectURL(new Blob([HELPER_SOURCE], { type: "text/javascript" }));
    const stack = 1 << 20;
    const helperCount = Math.max(0, threads - 1);
    await new Promise<void>((resolve, reject) => {
      let ready = 0;
      let failed = false;
      const timeout = setTimeout(() => {
        if (!failed) reject(new Error("tinyasr helper startup timed out"));
      }, 10_000);
      const fail = (error: unknown): void => {
        if (failed) return;
        failed = true;
        clearTimeout(timeout);
        reject(error instanceof Error ? error : new Error(String(error)));
      };
      for (let index = 0; index < helperCount; index++) {
        const helper = new Worker(helperUrl!);
        helpers.push(helper);
        // Each helper needs its own stack and thread-local storage block.
        const top = exports.tinyasr_alloc(stack) + stack;
        const tls = exports.tinyasr_alloc(exports.__tls_size.value);
        helper.onerror = (event) => fail(event);
        helper.onmessageerror = (event) => fail(event);
        helper.onmessage = () => {
          ready += 1;
          if (ready === helperCount) {
            clearTimeout(timeout);
            resolve();
          }
        };
        helper.postMessage({ mod: module, name: "tinyasr", memory, ctl, top, tls, spin: SPIN });
      }
      if (helperCount === 0) {
        clearTimeout(timeout);
        resolve();
      }
    });
    for (const helper of helpers) {
      helper.onmessage = null;
      helper.onerror = null;
      helper.onmessageerror = null;
    }
    helperWorkers = helpers;
    return TinyAsrEngine.wrap(instance.exports, memory, { threads: helperCount + 1 });
  } catch (error) {
    for (const helper of helpers) helper.terminate();
    throw error;
  } finally {
    if (helperUrl !== undefined) {
      // Helpers have already loaded the script; revoke asynchronously for WebKit.
      setTimeout(() => URL.revokeObjectURL(helperUrl!), 0);
    }
  }
}
let engine: TinyAsrEngine | null = null;
let helperWorkers: Worker[] = [];

function requireEngine(): TinyAsrEngine {
  if (engine === null) throw new Error("tinyasr worker is not initialized");
  return engine;
}

async function handle(request: TinyAsrBackendRequest): Promise<unknown> {
  switch (request.type) {
    case "init": {
      engine?.dispose();
      for (const worker of helperWorkers) worker.terminate();
      helperWorkers = [];
      const isolated =
        (globalThis as unknown as { crossOriginIsolated?: boolean }).crossOriginIsolated === true &&
        typeof SharedArrayBuffer === "function";
      const threads =
        request.threads !== undefined && request.threads > 1 && isolated
          ? Math.min(4, Math.floor(request.threads))
          : 1;
      if (threads > 1) {
        try {
          engine = await createThreadedEngine(request.wasm, threads);
        } catch (error) {
          if (request.fallbackWasm === undefined) throw error;
          console.warn("tinyasr: threaded runtime unavailable, using one thread", error);
          engine = TinyAsrEngine.instantiate(request.fallbackWasm);
        }
      } else {
        engine = TinyAsrEngine.instantiate(request.wasm);
      }
      return { threads: engine.threadCount };
    }
    case "load-models": {
      const active = requireEngine();
      const model = active.loadModels(request.asr, request.vad);
      return { model, languages: active.modelLanguages(model) };
    }
    case "free-model":
      requireEngine().freeModel(request.model);
      return undefined;
    case "load-lid":
      return requireEngine().loadLid(request.model, request.vad);
    case "detect-language":
      return requireEngine().detectLanguage(request.lid, request.samples, request.candidates);
    case "free-lid":
      requireEngine().freeLid(request.lid);
      return undefined;
    case "create-session":
      return requireEngine().createSession(request.model, request.language, request.options);
    case "session-push":
      return requireEngine().sessionPush(request.session, request.samples);
    case "session-finish":
      return requireEngine().sessionFinish(request.session);
    case "free-session":
      requireEngine().freeSession(request.session);
      return undefined;
    case "create-file":
      return requireEngine().createFile(request.model, request.language, request.options);
    case "file-push":
      return requireEngine().filePush(request.file, request.samples);
    case "file-finish":
      return requireEngine().fileFinish(request.file);
    case "free-file":
      requireEngine().freeFile(request.file);
      return undefined;
    case "close":
      engine?.dispose();
      engine = null;
      for (const worker of helperWorkers) worker.terminate();
      helperWorkers = [];
      return undefined;
  }
}

const scope = self as unknown as {
  onmessage: ((event: MessageEvent) => void) | null;
  postMessage: (message: unknown) => void;
};

scope.onmessage = (event: MessageEvent) => {
  const request = event.data as TinyAsrBackendRequest;
  if (typeof request !== "object" || request === null || typeof request.id !== "number") return;
  void handle(request).then(
    (result) => {
      const response: TinyAsrWorkerResponse = { id: request.id, ok: true, result: result as never };
      scope.postMessage(response);
    },
    (error: unknown) => {
      const response: TinyAsrWorkerResponse = {
        id: request.id,
        ok: false,
        error: error instanceof Error ? error.message : String(error),
      };
      scope.postMessage(response);
    },
  );
};
