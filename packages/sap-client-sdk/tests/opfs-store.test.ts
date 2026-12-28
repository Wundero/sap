import { describe, expect, test } from "bun:test";
import { decodeFrame, encodeFrame, FRAME_AUDIO } from "../src/framing";
import { createStorage } from "../src/opfs-store";

/** Encode a text payload into a frame with the given sequence index. */
function frameFor(seq: number, text: string): ArrayBuffer {
  return encodeFrame(seq, new TextEncoder().encode(text).buffer, FRAME_AUDIO);
}

/** Decode a frame and return its payload as text. */
function textOf(frame: ArrayBuffer): string {
  return new TextDecoder().decode(decodeFrame(frame).payload);
}

describe("OPFS store (in-memory backend)", () => {
  test("init + append 3 frames + getUnackedChunks returns count and content", async () => {
    const store = createStorage();
    await store.init("s1");
    await store.appendChunk(frameFor(0, "a"));
    await store.appendChunk(frameFor(1, "b"));
    await store.appendChunk(frameFor(2, "c"));

    const unacked = await store.getUnackedChunks();
    expect(unacked).toHaveLength(3);
    expect(unacked.map((f) => decodeFrame(f).sequenceIndex)).toEqual([0, 1, 2]);
    expect(unacked.map(textOf)).toEqual(["a", "b", "c"]);
  });

  test("pruneChunks(watermark=3) leaves only seq 3-4", async () => {
    const store = createStorage();
    await store.init("s1");
    for (let seq = 0; seq < 5; seq++) await store.appendChunk(frameFor(seq, `c${seq}`));

    await store.pruneChunks(3);

    const unacked = await store.getUnackedChunks();
    expect(unacked.map((f) => decodeFrame(f).sequenceIndex)).toEqual([3, 4]);
    const state = await store.getState();
    expect(state.highestAckedSequence).toBe(2);
    expect(state.pendingChunks.map((p) => p.seq)).toEqual([3, 4]);
  });

  test("out-of-order prune never regresses the ack watermark", async () => {
    const store = createStorage();
    await store.init("s1");
    for (let seq = 0; seq < 3; seq++) await store.appendChunk(frameFor(seq, `c${seq}`));

    await store.pruneChunks(3);
    await store.pruneChunks(2);

    const state = await store.getState();
    expect(state.highestAckedSequence).toBe(2);
    expect(state.pendingChunks).toEqual([]);
    expect(await store.getUnackedChunks()).toEqual([]);
  });

  test("prune does not lose binary content of remaining chunks", async () => {
    const store = createStorage();
    await store.init("s1");
    const big = new Uint8Array(1024);
    for (let i = 0; i < big.length; i++) big[i] = (i * 7) % 256;
    await store.appendChunk(encodeFrame(0, new Uint8Array([9, 8]).buffer, FRAME_AUDIO));
    await store.appendChunk(encodeFrame(1, big.buffer, FRAME_AUDIO));

    await store.pruneChunks(1);

    const unacked = await store.getUnackedChunks();
    expect(unacked).toHaveLength(1);
    const decoded = decodeFrame(unacked[0]);
    expect(decoded.sequenceIndex).toBe(1);
    expect(new Uint8Array(decoded.payload)).toEqual(big);
  });

  test("deleteSession cleans up; re-init same session is empty", async () => {
    const store = createStorage();
    await store.init("s1");
    await store.appendChunk(frameFor(0, "a"));
    await store.appendChunk(frameFor(1, "b"));

    await store.deleteSession();
    await store.init("s1");

    expect(await store.getUnackedChunks()).toEqual([]);
    const state = await store.getState();
    expect(state.pendingChunks).toEqual([]);
    expect(state.highestAckedSequence).toBe(-1);
  });

  test("two sessions independent", async () => {
    const store = createStorage();
    await store.init("a");
    await store.appendChunk(frameFor(0, "A0"));
    await store.appendChunk(frameFor(1, "A1"));

    await store.init("b");
    await store.appendChunk(frameFor(0, "B0"));
    await store.appendChunk(frameFor(1, "B1"));
    await store.appendChunk(frameFor(2, "B2"));
    const bUnacked = await store.getUnackedChunks();
    expect(bUnacked.map((f) => decodeFrame(f).sequenceIndex)).toEqual([0, 1, 2]);
    expect(bUnacked.map(textOf)).toEqual(["B0", "B1", "B2"]);

    await store.init("a");
    const aUnacked = await store.getUnackedChunks();
    expect(aUnacked.map(textOf)).toEqual(["A0", "A1"]);
  });

  test("re-init same session preserves pending chunks", async () => {
    const store = createStorage();
    await store.init("s1");
    await store.appendChunk(frameFor(0, "x"));
    await store.appendChunk(frameFor(1, "y"));
    await store.appendChunk(frameFor(2, "z"));

    await store.init("s1");

    const state = await store.getState();
    expect(state.pendingChunks).toHaveLength(3);
    expect(state.highestAckedSequence).toBe(-1);
    const unacked = await store.getUnackedChunks();
    expect(unacked).toHaveLength(3);
    expect(unacked.map(textOf)).toEqual(["x", "y", "z"]);
  });
});
