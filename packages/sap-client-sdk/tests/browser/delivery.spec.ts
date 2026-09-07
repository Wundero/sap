import { expect, test } from "@playwright/test";
import { gotoHarness, newSessionId, type RecorderConfigLike } from "./helpers";

/** Plain-data recorder config; callbacks are attached inside `page.evaluate`. */
function baseConfig(sessionId: string, overrides: Partial<RecorderConfigLike> = {}): RecorderConfigLike {
  return {
    sessionId,
    accessToken: "access-token",
    refreshToken: "refresh-token",
    primaryUrl: "ws://localhost:4000",
    fallbackUrl: "http://localhost:4000",
    timesliceMs: 100,
    ...overrides,
  };
}

/**
 * Dual-path delivery against the local mock server.
 *
 * `getUserMedia` is stubbed with a WebAudio fake stream (see harness.js), and
 * backoff is made instant via `deliveryManagerOptions.sleep` so path switching
 * and acks settle quickly and deterministically.
 */
test.describe("dual-path delivery (Chromium)", () => {
  test("primary WebSocket: chunks acked, watermark advances", async ({ page }) => {
    await gotoHarness(page);
    await page.evaluate(() => window.__harness.resetServer());
    await page.evaluate(() => window.__harness.patchGetUserMedia());
    const sessionId = newSessionId();

    const result = await page.evaluate(async (cfg) => {
      const paths: string[] = [];
      const recorder = new window.sdk.ReliableAudioRecorder({
        ...cfg,
        deliveryManagerOptions: { sleep: async () => {}, stopFlushDeadlineMs: 5000 },
        onPathChanged: (p) => paths.push(p),
      });

      await recorder.start();

      const deadline = Date.now() + 10_000;
      while (recorder.getState().highestAckedSequence < 0 && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 100));
      }

      const state = recorder.getState();
      const server = await window.__harness.getServerChunks(cfg.sessionId);
      await recorder.stop();

      return { state, server, paths };
    }, baseConfig(sessionId));

    expect(result.paths).not.toContain("fallback");
    expect(result.state.deliveryPath).toBe("primary");
    expect(result.state.highestAckedSequence).toBeGreaterThanOrEqual(0);
    expect(result.server.chunks.length).toBeGreaterThan(0);
    // Frames arrive in sequence order starting at 0 (no EOS before stop()).
    expect(result.server.chunks.map((c) => c.seq)).toEqual(
      result.server.chunks.map((_, i) => i),
    );
  });

  test("unreachable primary switches to fallback and delivers over HTTP", async ({ page }) => {
    await gotoHarness(page);
    await page.evaluate(() => window.__harness.resetServer());
    await page.evaluate(() => window.__harness.patchGetUserMedia());
    const sessionId = newSessionId();

    const result = await page.evaluate(async (cfg) => {
      const paths: string[] = [];
      const recorder = new window.sdk.ReliableAudioRecorder({
        ...cfg,
        fallbackFailureThreshold: 1,
        deliveryManagerOptions: { sleep: async () => {}, stopFlushDeadlineMs: 5000 },
        onPathChanged: (p) => paths.push(p),
      });

      await recorder.start();

      // Wait until a chunk has actually been delivered (and acked) — the path
      // may switch to "fallback" before the first MediaRecorder timeslice has
      // even been captured.
      const deadline = Date.now() + 10_000;
      while (recorder.getState().highestAckedSequence < 0 && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 100));
      }

      const state = recorder.getState();
      const server = await window.__harness.getServerChunks(cfg.sessionId);
      await recorder.stop();

      return { state, server, paths };
    }, baseConfig(sessionId, { primaryUrl: "ws://localhost:3999" }));

    expect(result.paths).toContain("fallback");
    expect(result.state.deliveryPath).toBe("fallback");
    expect(result.server.chunks.length).toBeGreaterThan(0);
    expect(result.server.chunks.map((c) => c.seq)).toEqual(
      result.server.chunks.map((_, i) => i),
    );
  });

  test("sync complete fires onSyncComplete and cleans up OPFS", async ({ page }) => {
    await gotoHarness(page);
    await page.evaluate(() => window.__harness.resetServer());
    await page.evaluate(() => window.__harness.patchGetUserMedia());
    const sessionId = newSessionId();

    const result = await page.evaluate(async (cfg) => {
      let synced = false;
      const recorder = new window.sdk.ReliableAudioRecorder({
        ...cfg,
        deliveryManagerOptions: { sleep: async () => {}, stopFlushDeadlineMs: 5000 },
        onSyncComplete: () => {
          synced = true;
        },
      });

      await recorder.start();

      const captureDeadline = Date.now() + 10_000;
      while (recorder.getState().totalChunksCaptured === 0 && Date.now() < captureDeadline) {
        await new Promise((resolve) => setTimeout(resolve, 100));
      }

      const stateAtStop = recorder.getState();
      await recorder.stop();

      // stop() resolves once the EOS frame is durably queued; sync completes
      // when the server acks it (which the mock does immediately).
      const syncDeadline = Date.now() + 10_000;
      while (!synced && Date.now() < syncDeadline) {
        await new Promise((resolve) => setTimeout(resolve, 100));
      }

      // Verify the session directory was deleted: a fresh store must be empty.
      const probe = window.sdk.createStorage();
      await probe.init(cfg.sessionId);
      const probeState = await probe.getState();
      probe.dispose?.();

      return {
        synced,
        captured: stateAtStop.totalChunksCaptured,
        highestAckedAfter: probeState.highestAckedSequence,
        pendingAfter: probeState.pendingChunks.length,
      };
    }, baseConfig(sessionId));

    expect(result.synced).toBe(true);
    expect(result.captured).toBeGreaterThan(0);
    expect(result.highestAckedAfter).toBe(-1);
    expect(result.pendingAfter).toBe(0);
  });
});
