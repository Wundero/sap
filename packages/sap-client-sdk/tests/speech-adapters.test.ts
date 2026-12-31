import { expect, test } from "bun:test";
import {
  BROWSER_SPEECH_PRIVACY_CAVEAT,
  createBrowserSpeechSynthesizer,
  type BrowserSpeechSynthesisLike,
  type BrowserSpeechVoiceLike,
  type BrowserUtteranceLike,
} from "../src/browser-speech";
import { createServerSynthesizer } from "../src/server-speech";
import {
  decodeWavPcm,
  encodeWavPcm,
  SpeechSynthesisError,
  type SpeechChunk,
} from "../src/speech";
import { SdkRequestError } from "../src/transport";

const SAMPLE_RATE = 16_000;
const SERVER_WAV_BUFFER = encodeWavPcm(Float32Array.of(0.25, -0.5, 0.125), SAMPLE_RATE);
// Match the real SAP TTS services: a 44-byte streaming WAV header with data size 0.
new DataView(SERVER_WAV_BUFFER).setUint32(40, 0, true);
const SERVER_WAV = new Uint8Array(SERVER_WAV_BUFFER);

interface RecordedRequest {
  url: string;
  method: string;
  headers: Headers;
  body?: unknown;
  signal?: AbortSignal | null;
}

test("server adapter calls /v1/tts/stream with SDK auth, sentences, and decodes WAV", async () => {
  const requests: RecordedRequest[] = [];
  let requestId = 0;
  const fetchImpl = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const body =
      typeof init?.body === "string" ? (JSON.parse(init.body) as Record<string, unknown>) : undefined;
    requests.push({
      url: String(input),
      method: init?.method ?? "GET",
      headers: new Headers(init?.headers),
      body,
      signal: init?.signal,
    });
    requestId += 1;
    return new Response(SERVER_WAV, {
      status: 202,
      headers: {
        "content-type": "audio/wav",
        "x-tts-request-id": `tts-${requestId}`,
      },
    });
  }) as unknown as typeof fetch;
  const synth = createServerSynthesizer({
    baseUrl: "https://sap.test/",
    fetch: fetchImpl,
    credentials: {
      getAccessToken: async () => "secret-token",
      getHeaders: async () => ({ "X-Client": "test" }),
    },
    language: "en",
    voice: "narrator",
    languages: ["en"],
    voices: [
      {
        id: "narrator",
        name: "Narrator",
        language: "en",
        license: "server-configured",
      },
    ],
  });
  expect(synth.languages).toEqual(["en"]);
  expect(synth.voices).toHaveLength(1);
  expect(synth.sampleRate).toBe(24_000);

  const chunks: SpeechChunk[] = [];
  for await (const chunk of synth.stream("Hello there. General Kenobi!")) chunks.push(chunk);
  expect(requests).toHaveLength(2);
  expect(requests[0]).toMatchObject({
    url: "https://sap.test/v1/tts/stream",
    method: "POST",
    body: { text: "Hello there.", language: "en", voice: "narrator" },
  });
  expect(requests[1]?.body).toEqual({
    text: "General Kenobi!",
    language: "en",
    voice: "narrator",
  });
  expect(requests[0]!.headers.get("authorization")).toBe("Bearer secret-token");
  expect(requests[0]!.headers.get("x-client")).toBe("test");
  expect(requests[0]!.headers.get("content-type")).toBe("application/json");
  expect(chunks).toHaveLength(2);
  expect(chunks[0]!.text).toBe("Hello there.");
  expect(chunks.map((chunk) => chunk.textId)).toEqual(["0", "1"]);
  expect(chunks[0]!.sampleRate).toBe(SAMPLE_RATE);
  expect(chunks[0]!.audio.length).toBe(3);
  expect(chunks[0]!.audio[0]!).toBeCloseTo(0.25, 3);
  expect(chunks[1]!.text).toBe("General Kenobi!");
  expect(synth.sampleRate).toBe(SAMPLE_RATE);
  await synth.close();
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Closed.")) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "closed" });
});

test("server adapter omits voice when none is configured so the server default is used", async () => {
  const bodies: Array<Record<string, unknown>> = [];
  const synth = createServerSynthesizer({
    baseUrl: "https://sap.test",
    language: "en",
    languages: ["en"],
    fetch: (async (_input: RequestInfo | URL, init?: RequestInit) => {
      bodies.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
      return new Response(SERVER_WAV, {
        status: 202,
        headers: { "content-type": "audio/wav" },
      });
    }) as unknown as typeof fetch,
  });
  const chunks: SpeechChunk[] = [];
  for await (const chunk of synth.stream("Default voice. Repeated. Repeated.")) {
    chunks.push(chunk);
  }
  expect(bodies).toEqual([
    { text: "Default voice.", language: "en" },
    { text: "Repeated.", language: "en" },
    { text: "Repeated.", language: "en" },
  ]);
  expect(chunks.map((chunk) => chunk.text)).toEqual([
    "Default voice.",
    "Repeated.",
    "Repeated.",
  ]);
  expect(chunks.map((chunk) => chunk.textId)).toEqual(["0", "1", "2"]);

  // With explicit voice metadata, an unmatched language must not fail when no voice was requested.
  const bodiesWithVoices: Array<Record<string, unknown>> = [];
  const multilingual = createServerSynthesizer({
    baseUrl: "https://sap.test",
    languages: ["en", "fr"],
    voices: [
      { id: "en", name: "English", language: "en", license: "server-configured" },
      { id: "fr", name: "French", language: "fr", license: "server-configured" },
    ],
    fetch: (async (_input: RequestInfo | URL, init?: RequestInit) => {
      bodiesWithVoices.push(JSON.parse(String(init?.body)) as Record<string, unknown>);
      return new Response(SERVER_WAV, {
        status: 202,
        headers: { "content-type": "audio/wav" },
      });
    }) as unknown as typeof fetch,
  });
  for await (const _chunk of multilingual.stream("Bonjour.", { language: "fr" })) {
    // drain
  }
  expect(bodiesWithVoices).toEqual([{ text: "Bonjour.", language: "fr" }]);
});

test("server adapter refreshes auth on 401, surfaces API errors, and validates language/voice", async () => {
  const authHeaders: Array<string | null> = [];
  let calls = 0;
  const fetchImpl = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    calls += 1;
    authHeaders.push(new Headers(init?.headers).get("authorization"));
    if (calls === 1) {
      return Response.json({ error: "unauthorized", code: "unauthorized" }, { status: 401 });
    }
    return new Response(SERVER_WAV, {
      status: 202,
      headers: { "content-type": "audio/wav" },
    });
  }) as unknown as typeof fetch;
  let refreshes = 0;
  let token = "old-token";
  const refreshedSynth = createServerSynthesizer({
    baseUrl: "https://sap.test",
    fetch: fetchImpl,
    languages: ["en"],
    credentials: {
      getAccessToken: async () => token,
      refresh: async () => {
        refreshes += 1;
        token = "new-token";
        return token;
      },
    },
  });
  const chunks: SpeechChunk[] = [];
  for await (const chunk of refreshedSynth.stream("Refresh me.")) chunks.push(chunk);
  expect(refreshes).toBe(1);
  expect(authHeaders).toEqual(["Bearer old-token", "Bearer new-token"]);
  expect(chunks[0]?.text).toBe("Refresh me.");

  const errorSynth = createServerSynthesizer({
    baseUrl: "https://sap.test",
    languages: ["en"],
    fetch: (async () =>
      Response.json({ error: "tts unavailable", code: "unavailable" }, { status: 503 })) as unknown as typeof fetch,
  });
  const error = await (async () => {
    for await (const _chunk of errorSynth.stream("Fail.")) {
      // unreachable
    }
  })().catch((cause: unknown) => cause);
  expect(error).toBeInstanceOf(SdkRequestError);
  expect(error).toMatchObject({ status: 503, message: "tts unavailable", code: "unavailable" });

  await expect(
    (async () => {
      for await (const _chunk of refreshedSynth.stream("Bonjour.", { language: "fr" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_language" });
  await expect(
    (async () => {
      for await (const _chunk of refreshedSynth.stream("Voice.", { voice: "missing" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
  const mismatchSynth = createServerSynthesizer({
    baseUrl: "https://sap.test",
    languages: ["en", "fr"],
    voices: [
      { id: "english", name: "English", language: "en", license: "server-configured" },
    ],
    fetch: fetchImpl as unknown as typeof fetch,
  });
  await expect(
    (async () => {
      for await (const _chunk of mismatchSynth.stream("Bonjour.", {
        language: "fr",
        voice: "english",
      })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
  expect(() => createServerSynthesizer({})).toThrow("transport or baseUrl");
});

test("server adapter cancels in-flight synthesis on abort", async () => {
  const requests: RecordedRequest[] = [];
  let releaseFirstFetch: (() => void) | undefined;
  const firstFetchGate = new Promise<void>((resolve) => {
    releaseFirstFetch = resolve;
  });
  const fetchImpl = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    const body =
      typeof init?.body === "string" ? (JSON.parse(init.body) as Record<string, unknown>) : undefined;
    requests.push({
      url,
      method: init?.method ?? "GET",
      headers: new Headers(init?.headers),
      body,
      signal: init?.signal,
    });
    if (url.endsWith("/cancel")) {
      return new Response(null, { status: 204 });
    }
    releaseFirstFetch?.();
    const stream = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(SERVER_WAV).slice(0, 20));
        init?.signal?.addEventListener(
          "abort",
          () => controller.error(new DOMException("aborted", "AbortError")),
          { once: true },
        );
      },
    });
    return new Response(stream, {
      status: 202,
      headers: {
        "content-type": "audio/wav",
        "x-tts-request-id": "tts-123",
      },
    });
  }) as unknown as typeof fetch;
  const synth = createServerSynthesizer({
    baseUrl: "https://sap.test",
    fetch: fetchImpl,
    languages: ["en"],
    credentials: { getAccessToken: async () => "cancel-token" },
  });
  const controller = new AbortController();
  const iterator = synth.stream("A long sentence.", { signal: controller.signal })[
    Symbol.asyncIterator
  ]();
  const pending = iterator.next();
  await firstFetchGate;
  await new Promise((resolve) => setTimeout(resolve, 0));
  controller.abort();
  const error = await pending.catch((cause: unknown) => cause);
  expect(error).toMatchObject({ name: "AbortError" });
  expect(requests).toHaveLength(2);
  expect(requests[1]).toMatchObject({
    url: "https://sap.test/v1/tts/stream/tts-123/cancel",
    method: "POST",
  });
  expect(requests[1]!.headers.get("authorization")).toBe("Bearer cancel-token");
  expect(requests[1]!.body).toBeUndefined();
});

class FakeUtterance implements BrowserUtteranceLike {
  text: string;
  lang = "";
  voice: BrowserSpeechVoiceLike | null = null;
  onstart: (() => void) | null = null;
  onend: (() => void) | null = null;
  onerror: ((event: { error?: string }) => void) | null = null;

  constructor(text = "") {
    this.text = text;
  }
}

class FakeSpeechSynthesis implements BrowserSpeechSynthesisLike {
  voices: BrowserSpeechVoiceLike[] = [];
  spoken: FakeUtterance[] = [];
  cancels = 0;
  behavior: "auto" | "manual" | "not-allowed" = "auto";
  getVoices(): BrowserSpeechVoiceLike[] {
    return this.voices;
  }
  speak(utterance: BrowserUtteranceLike): void {
    const entry = utterance as FakeUtterance;
    this.spoken.push(entry);
    if (this.behavior === "auto") {
      queueMicrotask(() => entry.onend?.());
    } else if (this.behavior === "not-allowed") {
      queueMicrotask(() => entry.onerror?.({ error: "not-allowed" }));
    }
  }
  cancel(): void {
    this.cancels += 1;
  }
}

test("browser speechSynthesis adapter exposes voices, caveat, external chunks, and guards", async () => {
  const speech = new FakeSpeechSynthesis();
  speech.voices = [
    { voiceURI: "en-us", name: "English US", lang: "en-US" },
    { voiceURI: "fr-fr", name: "French", lang: "fr-FR" },
  ];
  const synth = createBrowserSpeechSynthesizer({
    speechSynthesis: speech,
    SpeechSynthesisUtterance: FakeUtterance,
  });
  expect(synth.privacyCaveat).toBe(BROWSER_SPEECH_PRIVACY_CAVEAT);
  expect(synth.privacyCaveat.toLowerCase()).toContain("network");
  expect(synth.languages).toEqual(["en", "fr"]);
  expect(synth.voices).toEqual([
    {
      id: "en-us",
      name: "English US",
      language: "en-US",
      license: "device-provided",
      attribution: "Browser/system speechSynthesis voice.",
    },
    {
      id: "fr-fr",
      name: "French",
      language: "fr-FR",
      license: "device-provided",
      attribution: "Browser/system speechSynthesis voice.",
    },
  ]);
  expect(synth.sampleRate).toBe(0);

  const chunks: SpeechChunk[] = [];
  for await (const chunk of synth.stream("**Hello** 😀. Second sentence.", {
    language: "en",
    voice: "en-us",
  })) {
    chunks.push(chunk);
  }
  expect(speech.spoken.map((entry) => entry.text)).toEqual(["Hello.", "Second sentence."]);
  expect(speech.spoken[0]!.lang).toBe("en-US");
  expect(speech.spoken[0]!.voice).toEqual(speech.voices[0]);
  expect(chunks).toEqual([
    { audio: new Float32Array(0), sampleRate: 0, text: "Hello.", textId: "0", external: true },
    {
      audio: new Float32Array(0),
      sampleRate: 0,
      text: "Second sentence.",
      textId: "1",
      external: true,
    },
  ]);

  speech.spoken = [];
  for await (const _chunk of synth.stream("Bonjour.", { language: "fr" })) {
    // drain
  }
  expect(speech.spoken[0]!.voice).toEqual(speech.voices[1]);
  expect(speech.spoken[0]!.lang).toBe("fr-FR");

  speech.spoken = [];
  for await (const _chunk of synth.stream("Raw **text** 😀.", { cleanup: false })) {
    // drain
  }
  expect(speech.spoken[0]!.text).toBe("Raw **text** 😀.");

  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Hola.", { language: "es" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_language" });
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Hello.", { voice: "missing" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Hello.", { language: "en", voice: "fr-fr" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_voice" });
  await synth.close();
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Closed.")) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "closed" });
});

test("browser speechSynthesis adapter cancels on abort and reports autoplay block", async () => {
  const speech = new FakeSpeechSynthesis();
  speech.voices = [{ voiceURI: "en", name: "English", lang: "en" }];
  speech.behavior = "manual";
  const synth = createBrowserSpeechSynthesizer({
    speechSynthesis: speech,
    SpeechSynthesisUtterance: FakeUtterance,
  });
  const controller = new AbortController();
  const iterator = synth.stream("A long sentence.", { signal: controller.signal })[
    Symbol.asyncIterator
  ]();
  const pending = iterator.next();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(speech.spoken).toHaveLength(1);
  controller.abort();
  await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  expect(speech.cancels).toBe(1);

  const blockedSpeech = new FakeSpeechSynthesis();
  blockedSpeech.voices = [{ voiceURI: "en", name: "English", lang: "en" }];
  blockedSpeech.behavior = "not-allowed";
  const blocked = createBrowserSpeechSynthesizer({
    speechSynthesis: blockedSpeech,
    SpeechSynthesisUtterance: FakeUtterance,
  });
  const error = await (async () => {
    for await (const _chunk of blocked.stream("Blocked.")) {
      // unreachable
    }
  })().catch((cause: unknown) => cause);
  expect(error).toBeInstanceOf(SpeechSynthesisError);
  expect(error).toMatchObject({ code: "autoplay_blocked" });
});

test("browser speechSynthesis adapter updates voices dynamically and closes active streams", async () => {
  const speech = new FakeSpeechSynthesis();
  const synth = createBrowserSpeechSynthesizer({
    speechSynthesis: speech,
    SpeechSynthesisUtterance: FakeUtterance,
  });
  expect(synth.languages).toEqual([]);
  expect(synth.voices).toEqual([]);
  speech.voices = [{ voiceURI: "en", name: "English", lang: "en-US" }];
  expect(synth.languages).toEqual(["en"]);
  expect(synth.voices.map((voice) => voice.id)).toEqual(["en"]);
  await expect(
    (async () => {
      for await (const _chunk of synth.stream("Hola.", { language: "es" })) {
        // unreachable
      }
    })(),
  ).rejects.toMatchObject({ code: "unsupported_language" });
  const firstChunks: SpeechChunk[] = [];
  for await (const chunk of synth.stream("Hello.", { language: "en" })) firstChunks.push(chunk);
  expect(firstChunks).toHaveLength(1);

  speech.behavior = "manual";
  const active = createBrowserSpeechSynthesizer({
    speechSynthesis: speech,
    SpeechSynthesisUtterance: FakeUtterance,
  });
  const pending = active.stream("Long sentence.")[Symbol.asyncIterator]().next();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(speech.spoken).toHaveLength(2);
  const cancelsBefore = speech.cancels;
  await active.close();
  await expect(pending).rejects.toMatchObject({ code: "closed" });
  expect(speech.cancels).toBe(cancelsBefore + 1);

  speech.behavior = "auto";
  let releaseSecond: (() => void) | undefined;
  const secondGate = new Promise<void>((resolve) => {
    releaseSecond = resolve;
  });
  const streaming = createBrowserSpeechSynthesizer({
    speechSynthesis: speech,
    SpeechSynthesisUtterance: FakeUtterance,
  });
  const iterator = streaming.stream(
    (async function* () {
      yield "First. ";
      await secondGate;
      yield "Second.";
    })(),
  )[Symbol.asyncIterator]();
  expect((await iterator.next()).value?.text).toBe("First.");
  await streaming.close();
  releaseSecond?.();
  await expect(iterator.next()).rejects.toMatchObject({ code: "closed" });
});

test("WAV decoding rejects unsupported formats", () => {
  const wav = new Uint8Array(encodeWavPcm(Float32Array.of(0.1), 16_000).slice(0));
  const view = new DataView(wav.buffer);
  view.setUint16(20, 99, true);
  expect(() => decodeWavPcm(wav)).toThrow("unsupported WAV format");
});
