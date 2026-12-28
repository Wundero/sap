import { expect, test } from "@playwright/test";
import { gotoHarness, newSessionId } from "./helpers";

/**
 * MediaRecorder capture → OPFS append.
 *
 * Chromium headless has no real microphone, so capture is driven by a fake
 * audio stream built from an `AudioContext` oscillator routed into a
 * `MediaStreamAudioDestinationNode` (see fixtures/harness.js). The SDK's
 * `AudioCapture` wrapper is exercised directly — the recorder lifecycle that
 * depends on `getUserMedia` is covered in delivery.spec.ts via a stubbed
 * `getUserMedia`.
 */
test.describe("MediaRecorder capture → OPFS (Chromium)", () => {
  test("a fake audio stream produces chunks appended to OPFS", async ({ page }) => {
    await gotoHarness(page);
    const sessionId = newSessionId();

    const result = await page.evaluate(async (sid) => {
      const store = window.sdk.createStorage();
      await store.init(sid);

      const stream = await window.__harness.createFakeAudioStream();
      const streamHasAudioTrack = stream.getAudioTracks().length > 0;

      let chunkCount = 0;
      const pending: Promise<void>[] = [];
      const capture = new window.sdk.AudioCapture(
        stream,
        (blob) => {
          const seq = chunkCount;
          chunkCount += 1;
          pending.push(
            blob.arrayBuffer().then((buffer) =>
              store.appendChunk(window.sdk.encodeFrame(seq, buffer, window.sdk.FRAME_AUDIO)),
            ),
          );
        },
        { timesliceMs: 100 },
      );

      await capture.start();

      // Wait for at least one timeslice to be emitted.
      const deadline = Date.now() + 5000;
      while (chunkCount === 0 && Date.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 50));
      }

      // Append the final flush blob(s) returned by stop().
      const finalBlobs = await capture.stop();
      await Promise.all(pending);
      for (const blob of finalBlobs) {
        const seq = chunkCount;
        chunkCount += 1;
        await store.appendChunk(window.sdk.encodeFrame(seq, await blob.arrayBuffer(), window.sdk.FRAME_AUDIO));
      }

      const state = await store.getState();
      store.dispose?.();

      return {
        streamHasAudioTrack,
        mimeType: capture.mimeType,
        chunkCount,
        pending: state.pendingChunks.length,
      };
    }, sessionId);

    expect(result.streamHasAudioTrack).toBe(true);
    expect(result.chunkCount).toBeGreaterThan(0);
    expect(result.pending).toBe(result.chunkCount);
  });
});
