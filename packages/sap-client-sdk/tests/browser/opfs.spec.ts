import { expect, test } from "@playwright/test";
import { gotoHarness, newSessionId } from "./helpers";

/**
 * OPFS durability (Chromium) — real `FileSystemSyncAccessHandle` through the
 * SDK's dedicated worker backend, plus durability across a worker restart.
 *
 * Firefox/Safari would take the IndexedDB fallback (see COMPAT.md); this suite
 * runs Chromium only in CI.
 */
test.describe("OPFS durability (Chromium)", () => {
  test("init, append, read back, and prune in real OPFS", async ({ page }) => {
    await gotoHarness(page);
    const sessionId = newSessionId();

    const result = await page.evaluate(async (sid) => {
      const store = window.sdk.createStorage();
      await store.init(sid);

      // `navigator.storage.persist()` is invoked by the worker during init;
      // assert the API is present and callable from the page as well.
      const persistResult = await navigator.storage.persist();
      const persistIsFunction = typeof navigator.storage.persist === "function";

      for (let seq = 0; seq < 3; seq += 1) {
        const payload = new Uint8Array([seq + 1, seq + 2, seq + 3]);
        await store.appendChunk(window.sdk.encodeFrame(seq, payload.buffer, window.sdk.FRAME_AUDIO));
      }

      const before = await store.getUnackedChunks();
      const stateBefore = await store.getState();

      await store.pruneChunks(2);

      const after = await store.getUnackedChunks();
      const stateAfter = await store.getState();

      const seqs = (frames: ArrayBuffer[]): number[] =>
        frames.map((f) => window.sdk.decodeFrame(f).sequenceIndex);

      store.dispose?.();

      return {
        persistIsFunction,
        persistResult,
        beforeSeqs: seqs(before),
        beforePending: stateBefore.pendingChunks.length,
        afterSeqs: seqs(after),
        highestAcked: stateAfter.highestAckedSequence,
        pendingAfter: stateAfter.pendingChunks.length,
      };
    }, sessionId);

    expect(result.persistIsFunction).toBe(true);
    expect(typeof result.persistResult).toBe("boolean");
    expect(result.beforeSeqs).toEqual([0, 1, 2]);
    expect(result.beforePending).toBe(3);
    expect(result.afterSeqs).toEqual([2]);
    expect(result.highestAcked).toBe(1);
    expect(result.pendingAfter).toBe(1);
  });

  test("concurrent append and prune requests stay serialized", async ({ page }) => {
    await gotoHarness(page);
    const sessionId = newSessionId();

    const result = await page.evaluate(async (sid) => {
      const store = window.sdk.createStorage();
      await store.init(sid);
      const frame = (seq: number) =>
        window.sdk.encodeFrame(seq, Uint8Array.of(seq).buffer, window.sdk.FRAME_AUDIO);
      await Promise.all([
        store.appendChunk(frame(0)),
        store.appendChunk(frame(1)),
        store.pruneChunks(1),
        store.appendChunk(frame(2)),
        store.pruneChunks(2),
      ]);
      // A late stale ack must not move the watermark backwards.
      await store.pruneChunks(1);
      const state = await store.getState();
      const unacked = await store.getUnackedChunks();
      store.dispose?.();
      return {
        pending: state.pendingChunks.map((chunk) => chunk.seq),
        unacked: unacked.map((f) => window.sdk.decodeFrame(f).sequenceIndex),
        highestAcked: state.highestAckedSequence,
      };
    }, sessionId);

    expect(result.pending).toEqual([2]);
    expect(result.unacked).toEqual([2]);
    expect(result.highestAcked).toBe(1);
  });

  test("chunks survive a worker restart (durable storage)", async ({ page }) => {
    await gotoHarness(page);
    const sessionId = newSessionId();

    const result = await page.evaluate(async (sid) => {
      const store1 = window.sdk.createStorage();
      await store1.init(sid);
      for (let seq = 0; seq < 2; seq += 1) {
        await store1.appendChunk(window.sdk.encodeFrame(seq, Uint8Array.of(seq).buffer, window.sdk.FRAME_AUDIO));
      }
      // Release the SyncAccessHandle (terminates the worker) so a fresh worker
      // can re-open the same session on disk.
      store1.dispose?.();

      const store2 = window.sdk.createStorage();
      await store2.init(sid);
      const unacked = await store2.getUnackedChunks();
      const state = await store2.getState();
      const seqs = unacked.map((f) => window.sdk.decodeFrame(f).sequenceIndex);
      store2.dispose?.();

      return {
        seqs,
        highestAcked: state.highestAckedSequence,
        pending: state.pendingChunks.length,
      };
    }, sessionId);

    expect(result.seqs).toEqual([0, 1]);
    expect(result.highestAcked).toBe(-1);
    expect(result.pending).toBe(2);
  });

  test("deleteSession removes the session directory", async ({ page }) => {
    await gotoHarness(page);
    const sessionId = newSessionId();

    const result = await page.evaluate(async (sid) => {
      const store = window.sdk.createStorage();
      await store.init(sid);
      await store.appendChunk(window.sdk.encodeFrame(0, Uint8Array.of(9).buffer, window.sdk.FRAME_AUDIO));
      await store.deleteSession();

      // Re-initialising the same session must yield a fresh, empty store.
      const probe = window.sdk.createStorage();
      await probe.init(sid);
      const state = await probe.getState();
      const unacked = await probe.getUnackedChunks();
      probe.dispose?.();

      return { highestAcked: state.highestAckedSequence, pending: state.pendingChunks.length, unacked: unacked.length };
    }, sessionId);

    expect(result.highestAcked).toBe(-1);
    expect(result.pending).toBe(0);
    expect(result.unacked).toBe(0);
  });
});
