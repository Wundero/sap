import { expect, test } from "bun:test";
import {
  cleanSpeechText,
  decodeWavPcm,
  encodeWavPcm,
  splitSpeechSentences,
  streamSpeechSentences,
} from "../src/speech";

test("cleans Markdown, code blocks, links, and emoji with configurable switches", () => {
  const input =
    "## Heading with **bold**, [a link](https://example.com/x) and `inline` 😀\n\n```ts\nconst secret = 1;\n```\nNext sentence.";
  expect(cleanSpeechText(input)).toBe("Heading with bold, a link and inline Next sentence.");
  expect(cleanSpeechText(input, { markdown: false, codeBlocks: false, links: false, emoji: false })).toBe(
    input,
  );
  expect(cleanSpeechText("**bold** and [label](https://example.com)", { markdown: false, links: false })).toBe(
    "**bold** and [label](https://example.com)",
  );
  expect(cleanSpeechText("😀👍🏽 Hello https://example.com/path", { emoji: false, links: false })).toBe(
    "😀👍🏽 Hello https://example.com/path",
  );
  expect(cleanSpeechText("[label](https://example.com) <https://example.com/x> www.example.com")).toBe(
    "label www.example.com",
  );
  expect(cleanSpeechText("```\ncode only\n```")).toBe("");
  expect(cleanSpeechText("Read [docs](https://example.com) now")).toBe("Read docs now");
  expect(cleanSpeechText("Keep `code` text", { markdown: false, codeBlocks: false })).toBe(
    "Keep `code` text",
  );
});

test("splits sentences without breaking abbreviations or decimals", () => {
  expect(
    splitSpeechSentences(
      "Dr. Smith paid 3.14 dollars for the item, e.g. a book. He left! Did he? Yes.",
    ),
  ).toEqual([
    "Dr. Smith paid 3.14 dollars for the item, e.g. a book.",
    "He left!",
    "Did he?",
    "Yes.",
  ]);
  expect(splitSpeechSentences("Mr. Jones lives on Main St. near the park.")).toEqual([
    "Mr. Jones lives on Main St. near the park.",
  ]);
  expect(splitSpeechSentences("Version 2.0 works. Try 3.14159 next.")).toEqual([
    "Version 2.0 works.",
    "Try 3.14159 next.",
  ]);
  expect(splitSpeechSentences('She said "Hello." Then left.')).toEqual([
    'She said "Hello."',
    "Then left.",
  ]);
});

test("joins streamed text and starts the first sentence before the stream ends", async () => {
  let releaseRest: (() => void) | undefined;
  const restGate = new Promise<void>((resolve) => {
    releaseRest = resolve;
  });
  const chunks = (async function* () {
    yield "Hel";
    yield "lo world. ";
    await restGate;
    yield "This is **the** second";
    yield " sentence.";
  })();
  const iterator = streamSpeechSentences(chunks);
  const first = await iterator.next();
  expect(first).toEqual({ value: "Hello world.", done: false });
  releaseRest?.();
  const second = await iterator.next();
  expect(second).toEqual({ value: "This is the second sentence.", done: false });
  expect((await iterator.next()).done).toBe(true);
});

test("streams around code fences and flushes trailing text", async () => {
  const input = (async function* () {
    yield "Say this first. ```js\nconst ignored = true;\n";
    yield "``` Then say this";
    yield " last!";
  })();
  const sentences: string[] = [];
  for await (const sentence of streamSpeechSentences(input)) sentences.push(sentence);
  expect(sentences).toEqual(["Say this first.", "Then say this last!"]);
});

test("streaming sentence extraction respects cleanup options and cancellation", async () => {
  const streamed = (async function* () {
    yield "**Hello** 😀. ";
    yield "Second.";
  })();
  const cleaned: string[] = [];
  for await (const sentence of streamSpeechSentences(streamed)) cleaned.push(sentence);
  expect(cleaned).toEqual(["Hello.", "Second."]);

  const emphasisAcross = [];
  for await (const sentence of streamSpeechSentences("**Hello world. Next.**")) {
    emphasisAcross.push(sentence);
  }
  expect(emphasisAcross).toEqual(splitSpeechSentences("**Hello world. Next.**"));
  expect(emphasisAcross).toEqual(["Hello world.", "Next."]);

  const raw: string[] = [];
  for await (const sentence of streamSpeechSentences("**Hello** 😀. Second.", {
    cleanup: false,
  })) {
    raw.push(sentence);
  }
  expect(raw).toEqual(["**Hello** 😀.", "Second."]);

  const controller = new AbortController();
  controller.abort();
  const iterator = streamSpeechSentences(
    (async function* () {
      yield "Hello. ";
      yield "World.";
    })(),
    { signal: controller.signal },
  );
  await expect(iterator.next()).rejects.toMatchObject({ name: "AbortError" });

  const stringIterator = streamSpeechSentences("Hello. World.", { signal: controller.signal });
  await expect(stringIterator.next()).rejects.toMatchObject({ name: "AbortError" });
});

test("WAV PCM encode/decode handles 16-bit, float, stereo downmix, and malformed input", () => {
  const samples = Float32Array.of(0, 0.5, -0.5, 1, -1);
  const encoded = encodeWavPcm(samples, 16_000);
  const decoded = decodeWavPcm(encoded);
  expect(decoded.sampleRate).toBe(16_000);
  expect(decoded.channels).toBe(1);
  expect(decoded.bitsPerSample).toBe(16);
  expect(decoded.samples.length).toBe(samples.length);
  for (let index = 0; index < samples.length; index++) {
    expect(decoded.samples[index]!).toBeCloseTo(samples[index]!, 3);
  }

  // Streaming WAV writers emit data size 0 (or 0xFFFFFFFF) before the body.
  for (const streamingSize of [0, 0xffffffff]) {
    const streaming = new Uint8Array(encoded.slice(0));
    new DataView(streaming.buffer).setUint32(40, streamingSize, true);
    const streamedDecoded = decodeWavPcm(streaming);
    expect(streamedDecoded.samples.length).toBe(samples.length);
    expect(streamedDecoded.sampleRate).toBe(16_000);
    expect(streamedDecoded.samples[1]!).toBeCloseTo(0.5, 3);
  }

  // Stereo 32-bit float with values (left + right) / 2.
  const floatWav = new ArrayBuffer(44 + 8);
  const view = new DataView(floatWav);
  const tag = (offset: number, value: string): void => {
    for (let index = 0; index < 4; index++) view.setUint8(offset + index, value.charCodeAt(index));
  };
  tag(0, "RIFF");
  view.setUint32(4, 36 + 8, true);
  tag(8, "WAVE");
  tag(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 3, true);
  view.setUint16(22, 2, true);
  view.setUint32(24, 24_000, true);
  view.setUint32(28, 24_000 * 8, true);
  view.setUint16(32, 8, true);
  view.setUint16(34, 32, true);
  tag(36, "data");
  view.setUint32(40, 8, true);
  view.setFloat32(44, 0.25, true);
  view.setFloat32(48, 0.75, true);
  const stereo = decodeWavPcm(floatWav);
  expect(stereo.sampleRate).toBe(24_000);
  expect(stereo.channels).toBe(2);
  expect(stereo.samples.length).toBe(1);
  expect(stereo.samples[0]!).toBeCloseTo(0.5);

  expect(() => decodeWavPcm(new Uint8Array([1, 2, 3]))).toThrow("WAV");
});
