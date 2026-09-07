/**
 * Main-thread service worker registration for the SAP client SDK.
 *
 * The public surface here is a contract consumed by the recorder (Task 5):
 *
 * - {@link registerServiceWorker} installs the delivery service worker and
 *   wires up its flush trigger — Background Sync on Chromium, message-based
 *   flush on Firefox/Safari.
 * - {@link unregisterServiceWorker} tears down registrations created for the
 *   SDK's service worker script.
 *
 * Importing this module in bun/node is safe: every environment access is
 * feature-detected at call time, and there is no top-level side effect.
 */

/** Script path of the SDK's bundled service worker (relative to the origin root). */
const DEFAULT_SW_SCRIPT_PATH = "/sw.js";

/** Flush tag used by both `registration.sync.register` and the SW's sync listener. */
const SYNC_TAG = "sap-delivery";

/** Control message the main thread posts to the SW when Background Sync is unavailable. */
const FLUSH_MESSAGE = { type: "sap-flush" } as const;

/**
 * Minimal structural view of the Chromium `SyncManager` interface (lives in
 * the `WebWorker` lib, which is not in this package's tsconfig). The runtime
 * `"sync" in registration` check guarantees it exists before use.
 */
interface SwSyncManager {
  register(tag: string): Promise<void>;
}

/**
 * Register the SDK service worker and arm its flush trigger.
 *
 * - Returns `null` (without registering anything) when service workers are
 *   unsupported (`"serviceWorker" in navigator` is false).
 * - Registers `scriptURL` with `{ scope: "/" }` and waits for activation.
 * - With Background Sync support (`"sync" in registration`): registers the
 *   `"sap-delivery"` sync tag — Chromium wakes the worker in the background
 *   and fires `sync` for it.
 * - Without Background Sync (Firefox, Safari): sets up message-based flushing —
 *   the main thread posts `{ type: "sap-flush" }` to the active worker on
 *   `load`, on `online`, and when the tab becomes visible (`visibilitychange`).
 *
 * @param scriptURL URL of the service worker script (e.g. "/sw.js").
 * @returns The registration, or `null` when service workers are unsupported.
 */
export async function registerServiceWorker(scriptURL: string): Promise<ServiceWorkerRegistration | null> {
  const nav = resolveNavigator();
  if (nav === null || !("serviceWorker" in nav)) return null;
  const registration = await nav.serviceWorker.register(scriptURL, { scope: "/" });
  await waitForActivation(registration);
  if ("sync" in registration) {
    const sync = (registration as ServiceWorkerRegistration & { sync: SwSyncManager }).sync;
    await sync.register(SYNC_TAG);
  } else {
    setupMessageFlush(registration);
  }
  return registration;
}

/**
 * Unregister every registration whose worker script is the SDK's service
 * worker (script URL ending in {@link DEFAULT_SW_SCRIPT_PATH}).
 *
 * Safe to call in environments without service workers (no-op).
 */
export async function unregisterServiceWorker(): Promise<void> {
  const nav = resolveNavigator();
  if (nav === null || !("serviceWorker" in nav)) return;
  const registrations = await nav.serviceWorker.getRegistrations();
  for (const registration of registrations) {
    if (registrationUsesScript(registration, DEFAULT_SW_SCRIPT_PATH)) {
      await registration.unregister();
    }
  }
}

/** Read the `navigator` global defensively (absent in some runtimes). */
function resolveNavigator(): Navigator | null {
  return typeof navigator !== "undefined" ? navigator : null;
}

/**
 * Wait until the registration has an activated worker.
 *
 * Prefers the newest pending worker (`installing`, then `waiting`) and listens
 * for its `statechange` to `"activated"`; falls back to the current `active`
 * worker. Resolves immediately when no worker is available.
 */
function waitForActivation(registration: ServiceWorkerRegistration): Promise<void> {
  const worker = registration.installing ?? registration.waiting ?? registration.active;
  if (worker === null || worker.state === "activated") return Promise.resolve();
  return new Promise((resolve) => {
    worker.addEventListener("statechange", () => {
      if (worker.state === "activated") resolve();
    });
  });
}

/**
 * Wire the message-based flush used when Background Sync is unsupported.
 *
 * The flush message is posted on page `load`, on `online`, and on
 * `visibilitychange` while visible. Listeners live for the page lifetime; a
 * post is a no-op while the worker has no unacked chunks.
 */
function setupMessageFlush(registration: ServiceWorkerRegistration): void {
  const postFlush = (): void => {
    const controller = resolveNavigator()?.serviceWorker.controller;
    const worker = registration.active ?? controller ?? null;
    if (worker !== null) worker.postMessage(FLUSH_MESSAGE);
  };
  globalThis.addEventListener("load", postFlush);
  globalThis.addEventListener("online", postFlush);
  const doc = resolveDocument();
  if (doc !== null) {
    doc.addEventListener("visibilitychange", () => {
      if (doc.visibilityState === "visible") postFlush();
    });
  }
}

/** Read the `document` global defensively (absent in bun/node). */
function resolveDocument(): Document | null {
  return typeof document !== "undefined" ? document : null;
}

/** True when any of the registration's workers uses the given script path. */
function registrationUsesScript(registration: ServiceWorkerRegistration, scriptPath: string): boolean {
  const workers: Array<ServiceWorker | null> = [registration.active, registration.installing, registration.waiting];
  return workers.some((worker) => worker !== null && worker.scriptURL.endsWith(scriptPath));
}
