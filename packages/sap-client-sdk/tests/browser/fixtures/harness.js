/**
 * Browser harness: loads the SDK bundle and exposes test helpers on `window`.
 *
 * Plain JS (no build step) — served directly by the mock server. The Playwright
 * specs drive the SDK through `window.sdk` and `window.__harness`.
 */

import * as sdk from "/dist/index.js";
import * as localSdk from "/dist/local-entry.js";

window.sdk = sdk;
window.localSdk = localSdk;

/**
 * Build a MediaStream carrying a real audio signal, without any microphone.
 *
 * An `AudioContext` oscillator is routed into a `MediaStreamAudioDestinationNode`;
 * the resulting `MediaStream` has a live audio track that `MediaRecorder` can
 * record. This works in headless Chromium where no real device is present.
 */
async function createFakeAudioStream() {
  const AudioCtx = window.AudioContext ?? window.webkitAudioContext;
  const ctx = new AudioCtx();
  await ctx.resume();
  const oscillator = ctx.createOscillator();
  oscillator.type = "sine";
  oscillator.frequency.value = 440;
  const destination = ctx.createMediaStreamDestination();
  oscillator.connect(destination);
  oscillator.start();
  // Keep the context + oscillator alive for the lifetime of the page.
  window.__fakeAudio = { ctx, oscillator };
  return destination.stream;
}

/**
 * Replace `navigator.mediaDevices.getUserMedia` with the fake stream so the
 * recorder's `start()` can be exercised without a real microphone/permission.
 */
function patchGetUserMedia() {
  const mediaDevices = navigator.mediaDevices;
  if (mediaDevices === undefined) {
    throw new Error("navigator.mediaDevices is unavailable");
  }
  Object.defineProperty(mediaDevices, "getUserMedia", {
    configurable: true,
    writable: true,
    value: async () => createFakeAudioStream(),
  });
}

/** Reset the mock server's in-memory chunk state. */
async function resetServer() {
  await fetch("/__reset", { method: "POST" });
}

/** Fetch the mock server's recorded frames for a session. */
async function getServerChunks(sessionId) {
  const response = await fetch(`/__chunks/${sessionId}`);
  return response.json();
}

window.__harness = {
  createFakeAudioStream,
  patchGetUserMedia,
  resetServer,
  getServerChunks,
};
