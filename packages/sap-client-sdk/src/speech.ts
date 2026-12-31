/** Neutral speech synthesis interfaces, text cleanup/chunking, WAV helpers, and a gapless player. */

export interface VoiceInfo {
  id: string;
  name: string;
  language: string;
  /** SPDX licence identifier, or a clear system/configured marker. */
  license: string;
  attribution?: string;
  licenseUrl?: string;
  /** True when the voice or its selection as a default is not yet approved. */
  provisional?: boolean;
}

export interface SpeechChunk {
  /** Mono floating-point samples in [-1, 1]. Empty for external playback. */
  audio: Float32Array;
  /** Samples per second. `0` for external playback chunks. */
  sampleRate: number;
  /** Text covered by this chunk, when known. */
  text?: string;
  /** Identifier grouping chunks that cover the same text unit/sentence. */
  textId?: string;
  /** The synthesizer played the text itself (for example browser speechSynthesis). */
  external?: boolean;
}

export interface SpeechCleanupOptions {
  /** Strip Markdown headings, lists, emphasis, inline code markers, and tables. */
  markdown?: boolean;
  /** Remove fenced code blocks. */
  codeBlocks?: boolean;
  /** Keep link labels and remove Markdown link URLs and bare URLs. */
  links?: boolean;
  /** Remove emoji and variation selectors. */
  emoji?: boolean;
}

export type SpeechCleanupConfig = boolean | SpeechCleanupOptions;

export interface SpeechStreamOptions {
  voice?: string;
  language?: string;
  signal?: AbortSignal;
  /** Text cleanup configuration. Defaults to cleaning Markdown, code, links, and emoji. */
  cleanup?: SpeechCleanupConfig;
}

export interface SpeechSynthesizer {
  readonly languages: string[];
  readonly voices: VoiceInfo[];
  readonly sampleRate: number;
  /** Optional text currently started/handed to playback (for external speakers). */
  readonly spokenText?: string;
  stream(
    text: string | AsyncIterable<string>,
    options?: SpeechStreamOptions,
  ): AsyncIterable<SpeechChunk>;
  /** Optional pause/resume hooks for external playback (for example speechSynthesis). */
  pause?(): void | Promise<void>;
  resume?(): void | Promise<void>;
  close(): Promise<void>;
}

export type SpeechErrorCode =
  | "unsupported_language"
  | "unsupported_voice"
  | "unknown_model"
  | "non_commercial_license"
  | "autoplay_blocked"
  | "synthesis_failed"
  | "closed";

export interface SpeechSynthesisErrorInit {
  code: SpeechErrorCode;
  language?: string;
  voice?: string;
  model?: string;
  cause?: unknown;
}

/** Typed synthesis error for fail-fast registry and adapter failures. */
export class SpeechSynthesisError extends Error {
  public readonly code: SpeechErrorCode;
  public readonly language?: string;
  public readonly voice?: string;
  public readonly model?: string;

  public constructor(message: string, init: SpeechSynthesisErrorInit) {
    super(message, init.cause === undefined ? undefined : { cause: init.cause });
    this.name = "SpeechSynthesisError";
    this.code = init.code;
    this.language = init.language;
    this.voice = init.voice;
    this.model = init.model;
  }
}

/** True when an SPDX-style licence string permits commercial use. */
export function licenseAllowsCommercialUse(license: string): boolean {
  const normalized = license.trim().toLowerCase();
  if (normalized.length === 0) return false;
  return !/(?:^|[-_ ])nc(?:$|[-_ ])|noncommercial|non-commercial|by-nc/.test(normalized);
}

export const DEFAULT_SPEECH_CLEANUP: Required<SpeechCleanupOptions> = {
  markdown: true,
  codeBlocks: true,
  links: true,
  emoji: true,
};

export function resolveSpeechCleanup(
  config: SpeechCleanupConfig | undefined,
): Required<SpeechCleanupOptions> {
  if (config === false) {
    return { markdown: false, codeBlocks: false, links: false, emoji: false };
  }
  if (config === true || config === undefined) return { ...DEFAULT_SPEECH_CLEANUP };
  return { ...DEFAULT_SPEECH_CLEANUP, ...config };
}

const EMOJI_PATTERN =
  /(?:\p{Extended_Pictographic}|\p{Emoji_Modifier}|[\uFE0E\uFE0F]|\u200D)/gu;
const KEYCAP_PATTERN = /[0-9#*]\uFE0F?\u20E3/gu;

/** Clean text that should not be read aloud. Every category is configurable. */
export function cleanSpeechText(
  text: string,
  config: SpeechCleanupConfig = DEFAULT_SPEECH_CLEANUP,
): string {
  if (config === false) return text;
  const cleanup = resolveSpeechCleanup(config);
  if (
    !cleanup.markdown &&
    !cleanup.codeBlocks &&
    !cleanup.links &&
    !cleanup.emoji
  ) {
    return text;
  }
  let value = text;
  if (cleanup.codeBlocks) {
    value = value
      .replace(/```[\s\S]*?```/g, " ")
      .replace(/~~~[\s\S]*?~~~/g, " ")
      .replace(/```[\s\S]*$/g, " ")
      .replace(/~~~[\s\S]*$/g, " ");
  }
  if (cleanup.links) {
    value = value
      .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
      .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
      .replace(/<https?:\/\/[^>\s]+>/gi, " ")
      .replace(/\bhttps?:\/\/[^\s)]+/gi, " ");
  }
  if (cleanup.markdown) {
    value = value
      .replace(/^[ \t]*#{1,6}[ \t]+/gm, "")
      .replace(/^[ \t]*>[ \t]?/gm, "")
      .replace(/^[ \t]*(?:[-*+]|\d+[.)])[ \t]+/gm, "")
      .replace(/^[ \t]*(?:[-*_][ \t]*){3,}$/gm, "")
      .replace(/`([^`]+)`/g, "$1")
      .replace(/(\*\*|__)(.*?)\1/g, "$2")
      .replace(/(\*|_)([^*_\n]+)\1/g, "$2")
      .replace(/~~(.*?)~~/g, "$1")
      // Unmatched emphasis markers can survive when streamed sentences split
      // inside a Markdown span; drop them instead of speaking them.
      .replace(/\*\*|__|~~|\*/g, "")
      .replace(/(^|\s)_+|_+(\s|$)/g, "$1$2")
      .replace(/\|/g, " ");
  }
  if (cleanup.emoji) {
    value = value.replace(EMOJI_PATTERN, "").replace(KEYCAP_PATTERN, "");
  }
  return value
    .replace(/\s+([.,!?;:])/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

const ABBREVIATIONS = new Set([
  "mr",
  "mrs",
  "ms",
  "dr",
  "prof",
  "sr",
  "jr",
  "st",
  "vs",
  "etc",
  "e.g",
  "i.e",
  "no",
  "fig",
  "inc",
  "ltd",
  "co",
  "approx",
  "dept",
  "est",
  "a.m",
  "p.m",
  "u.s",
  "u.k",
  "jan",
  "feb",
  "mar",
  "apr",
  "jun",
  "jul",
  "aug",
  "sep",
  "sept",
  "oct",
  "nov",
  "dec",
]);

const CLOSING_PUNCTUATION = new Set(['"', "'", "\u201d", "\u2019", ")", "]", "}", "\u00bb"]);

function isAbbreviation(text: string, dotIndex: number): boolean {
  const before = text.slice(0, dotIndex);
  const match = /([A-Za-z][A-Za-z.]*)$/.exec(before);
  if (match === null) return false;
  const raw = match[1]!;
  const token = raw.toLowerCase();
  if (ABBREVIATIONS.has(token) || ABBREVIATIONS.has(token.replace(/\.+$/, ""))) return true;
  if (/^(?:[a-z]\.)+[a-z]$/.test(token)) return true;
  if (/^[A-Z]$/.test(raw)) return true;
  return false;
}

function takeSpeechSentence(
  buffer: string,
  final: boolean,
): { sentence?: string; rest: string } {
  let index = 0;
  while (index < buffer.length && /\s/.test(buffer[index]!)) index += 1;
  if (index >= buffer.length) return { rest: "" };
  if (index > 0) buffer = buffer.slice(index);
  let cursor = 0;
  while (cursor < buffer.length) {
    const char = buffer[cursor]!;
    if (char === "\n") {
      const sentence = buffer.slice(0, cursor).trim();
      const rest = buffer.slice(cursor + 1).replace(/^\s+/, "");
      if (sentence.length > 0) return { sentence, rest };
      return takeSpeechSentence(rest, final);
    }
    if (char === "." || char === "!" || char === "?") {
      let end = cursor + 1;
      while (end < buffer.length && (buffer[end] === "." || buffer[end] === "!" || buffer[end] === "?")) {
        end += 1;
      }
      const punctuation = buffer.slice(cursor, end);
      while (end < buffer.length && CLOSING_PUNCTUATION.has(buffer[end]!)) end += 1;
      const next = buffer[end];
      if (next !== undefined && !/\s/.test(next)) {
        cursor = end;
        continue;
      }
      if (punctuation.includes(".")) {
        const prev = cursor > 0 ? buffer[cursor - 1] : undefined;
        if (next !== undefined && prev !== undefined && /\d/.test(prev) && /\d/.test(next)) {
          cursor = end;
          continue;
        }
        if (prev !== undefined && /\d/.test(prev) && next === undefined && !final) {
          break;
        }
        if (isAbbreviation(buffer, cursor)) {
          cursor = end;
          continue;
        }
      }
      const sentence = buffer.slice(0, end).trim();
      const rest = buffer.slice(end).replace(/^\s+/, "");
      if (sentence.length > 0) return { sentence, rest };
      return takeSpeechSentence(rest, final);
    }
    cursor += 1;
  }
  if (final) {
    const sentence = buffer.trim();
    return sentence.length > 0 ? { sentence, rest: "" } : { rest: "" };
  }
  return { rest: buffer };
}

/** Split text into sentences for speech without splitting abbreviations or decimals. */
export function splitSpeechSentences(
  text: string,
  config: SpeechCleanupConfig = DEFAULT_SPEECH_CLEANUP,
): string[] {
  const cleaned = cleanSpeechText(text, config);
  const sentences: string[] = [];
  let rest = cleaned;
  while (rest.length > 0) {
    const next = takeSpeechSentence(rest, true);
    if (next.sentence === undefined) break;
    const cleanedSentence = cleanSpeechText(next.sentence, config);
    if (cleanedSentence.length > 0) sentences.push(cleanedSentence);
    rest = next.rest;
  }
  return sentences;
}

function trailingFencePrefix(text: string, marker: string): string {
  const char = marker[0]!;
  let count = 0;
  for (let index = text.length - 1; index >= 0 && text[index] === char; index--) {
    count += 1;
  }
  if (count === 0) return "";
  return char.repeat(Math.min(count, marker.length - 1));
}

/**
 * Join streamed text into sentences, starting the first sentence as soon as it
 * is complete. Code fences are skipped before sentence extraction.
 */
export async function* streamSpeechSentences(
  input: string | AsyncIterable<string>,
  options: { cleanup?: SpeechCleanupConfig; signal?: AbortSignal } = {},
): AsyncGenerator<string> {
  const cleanup = resolveSpeechCleanup(options.cleanup);
  let inCodeFence: string | null = null;
  let pendingRaw = "";
  let visible = "";

  const drain = (final: boolean): string[] => {
    const output: string[] = [];
    for (;;) {
      const next = takeSpeechSentence(visible, final);
      if (next.sentence === undefined) {
        visible = next.rest;
        break;
      }
      visible = next.rest;
      const cleaned = cleanSpeechText(next.sentence, options.cleanup);
      if (cleaned.length > 0) output.push(cleaned);
    }
    if (final) visible = "";
    return output;
  };

  const feed = (chunk: string, final: boolean): string[] => {
    if (cleanup.codeBlocks) {
      pendingRaw += chunk;
      for (;;) {
        if (inCodeFence !== null) {
          const close = pendingRaw.indexOf(inCodeFence);
          if (close >= 0) {
            pendingRaw = pendingRaw.slice(close + inCodeFence.length);
            inCodeFence = null;
            visible += " ";
            continue;
          }
          if (final) {
            pendingRaw = "";
            inCodeFence = null;
          } else {
            pendingRaw = trailingFencePrefix(pendingRaw, inCodeFence);
          }
          break;
        }
        const match = /`{3,}|~{3,}/.exec(pendingRaw);
        if (match !== null) {
          visible += pendingRaw.slice(0, match.index);
          inCodeFence = match[0].slice(0, 3);
          pendingRaw = pendingRaw.slice(match.index + match[0].length);
          continue;
        }
        if (final) {
          visible += pendingRaw;
          pendingRaw = "";
        } else {
          let fenceChars = "";
          const last = pendingRaw.at(-1);
          if (last === "`" || last === "~") {
            const char = last;
            let count = 0;
            for (let index = pendingRaw.length - 1; index >= 0 && pendingRaw[index] === char; index--) {
              count += 1;
            }
            fenceChars = char.repeat(Math.min(count, 2));
          }
          const keep = fenceChars.length;
          visible += pendingRaw.slice(0, pendingRaw.length - keep);
          pendingRaw = pendingRaw.slice(pendingRaw.length - keep);
        }
        break;
      }
    } else {
      visible += chunk;
    }
    return drain(final);
  };

  if (typeof input === "string") {
    throwIfSpeechAborted(options.signal);
    for (const sentence of feed(input, true)) {
      throwIfSpeechAborted(options.signal);
      yield sentence;
    }
    return;
  }
  for await (const chunk of input) {
    if (options.signal?.aborted === true) throw speechAbortError(options.signal);
    for (const sentence of feed(chunk, false)) {
      throwIfSpeechAborted(options.signal);
      yield sentence;
    }
  }
  throwIfSpeechAborted(options.signal);
  for (const sentence of feed("", true)) yield sentence;
}

export function speechAbortError(signal?: AbortSignal): unknown {
  return signal?.reason !== undefined
    ? signal.reason
    : new DOMException("The speech operation was aborted.", "AbortError");
}

export function throwIfSpeechAborted(signal?: AbortSignal): void {
  if (signal?.aborted === true) throw speechAbortError(signal);
}

export interface DecodedWav {
  samples: Float32Array;
  sampleRate: number;
  channels: number;
  bitsPerSample: number;
}

/** Decode mono/stereo PCM or IEEE-float WAV bytes into mono Float32 samples. */
export function decodeWavPcm(input: ArrayBuffer | Uint8Array): DecodedWav {
  const bytes = input instanceof Uint8Array ? input : new Uint8Array(input);
  if (bytes.byteLength < 12) {
    throw new SpeechSynthesisError("WAV response is too short", { code: "synthesis_failed" });
  }
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const tag = (offset: number): string =>
    String.fromCharCode(
      view.getUint8(offset),
      view.getUint8(offset + 1),
      view.getUint8(offset + 2),
      view.getUint8(offset + 3),
    );
  if (tag(0) !== "RIFF" || tag(8) !== "WAVE") {
    throw new SpeechSynthesisError("WAV response is missing RIFF/WAVE header", {
      code: "synthesis_failed",
    });
  }
  let format = 1;
  let channels = 1;
  let sampleRate = 0;
  let bitsPerSample = 0;
  let dataOffset = -1;
  let dataLength = 0;
  let offset = 12;
  while (offset + 8 <= bytes.byteLength) {
    const id = tag(offset);
    const size = view.getUint32(offset + 4, true);
    const body = offset + 8;
    if (id === "fmt ") {
      if (body + 16 > bytes.byteLength) break;
      format = view.getUint16(body, true);
      channels = view.getUint16(body + 2, true);
      sampleRate = view.getUint32(body + 4, true);
      bitsPerSample = view.getUint16(body + 14, true);
      if (format === 0xfffe && size >= 40 && body + 26 <= bytes.byteLength) {
        format = view.getUint16(body + 24, true);
      }
    } else if (id === "data") {
      dataOffset = body;
      const remaining = Math.max(0, bytes.byteLength - body);
      // Streaming WAV writers emit data size 0 (or 0xFFFFFFFF) until the end.
      dataLength = size === 0 || size === 0xffffffff ? remaining : Math.min(size, remaining);
      break;
    }
    offset = body + size + (size % 2);
  }
  if (dataOffset < 0 || channels < 1 || sampleRate <= 0 || bitsPerSample <= 0) {
    throw new SpeechSynthesisError("WAV response has an incomplete header", {
      code: "synthesis_failed",
    });
  }
  const bytesPerSample = bitsPerSample / 8;
  if (!Number.isInteger(bytesPerSample) || bytesPerSample < 1) {
    throw new SpeechSynthesisError(`unsupported WAV sample width ${bitsPerSample}`, {
      code: "synthesis_failed",
    });
  }
  const frameSize = bytesPerSample * channels;
  const frames = Math.floor(dataLength / frameSize);
  const samples = new Float32Array(frames);
  const readSample = (position: number): number => {
    if (format === 3) {
      if (bitsPerSample === 32) return view.getFloat32(position, true);
      if (bitsPerSample === 64) return view.getFloat64(position, true);
      throw new SpeechSynthesisError(`unsupported float WAV width ${bitsPerSample}`, {
        code: "synthesis_failed",
      });
    }
    if (format !== 1) {
      throw new SpeechSynthesisError(`unsupported WAV format ${format}`, {
        code: "synthesis_failed",
      });
    }
    if (bitsPerSample === 8) return (view.getUint8(position) - 128) / 128;
    if (bitsPerSample === 16) return view.getInt16(position, true) / 32_768;
    if (bitsPerSample === 24) {
      const value =
        view.getUint8(position) |
        (view.getUint8(position + 1) << 8) |
        (view.getInt8(position + 2) << 16);
      return value / 8_388_608;
    }
    if (bitsPerSample === 32) return view.getInt32(position, true) / 2_147_483_648;
    throw new SpeechSynthesisError(`unsupported PCM WAV width ${bitsPerSample}`, {
      code: "synthesis_failed",
    });
  };
  for (let frame = 0; frame < frames; frame++) {
    const base = dataOffset + frame * frameSize;
    let sum = 0;
    for (let channel = 0; channel < channels; channel++) {
      sum += readSample(base + channel * bytesPerSample);
    }
    samples[frame] = sum / channels;
  }
  return { samples, sampleRate, channels, bitsPerSample };
}

/** Encode mono Float32 samples as a 16-bit PCM WAV file. */
export function encodeWavPcm(samples: Float32Array, sampleRate: number): ArrayBuffer {
  const bytes = new ArrayBuffer(44 + samples.length * 2);
  const view = new DataView(bytes);
  const writeTag = (offset: number, value: string): void => {
    for (let index = 0; index < 4; index++) {
      view.setUint8(offset + index, value.charCodeAt(index));
    }
  };
  writeTag(0, "RIFF");
  view.setUint32(4, 36 + samples.length * 2, true);
  writeTag(8, "WAVE");
  writeTag(12, "fmt ");
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeTag(36, "data");
  view.setUint32(40, samples.length * 2, true);
  for (let index = 0; index < samples.length; index++) {
    const value = Math.max(-1, Math.min(1, samples[index]!));
    view.setInt16(44 + index * 2, Math.round(value * 32_767), true);
  }
  return bytes;
}

/** Minimal Web Audio context surface used by the player. */
export interface AudioBufferLike {
  duration: number;
  getChannelData?(channel: number): Float32Array;
}

export interface AudioBufferSourceLike {
  buffer: AudioBufferLike | null;
  onended: (() => void) | null;
  connect(destination: AudioNodeLike): unknown;
  disconnect?(): void;
  start(when?: number): void;
  stop(when?: number): void;
}

export interface AudioParamLike {
  value: number;
  cancelScheduledValues?(time: number): unknown;
  setValueAtTime?(value: number, time: number): unknown;
  linearRampToValueAtTime?(value: number, time: number): unknown;
}

export interface GainNodeLike {
  gain: AudioParamLike;
  connect(destination: unknown): unknown;
  disconnect?(): void;
}

export type AudioNodeLike = GainNodeLike | unknown;

export interface AudioContextLike {
  currentTime: number;
  state: string;
  destination: AudioNodeLike;
  createBuffer(channels: number, length: number, sampleRate: number): AudioBufferLike;
  createBufferSource(): AudioBufferSourceLike;
  createGain(): GainNodeLike;
  resume(): Promise<void>;
  suspend(): Promise<void>;
  close?(): Promise<void>;
}

export type PlaybackState =
  | "idle"
  | "loading"
  | "playing"
  | "paused"
  | "blocked"
  | "stopped"
  | "ended";

export interface SpeechPlayerSnapshot {
  state: PlaybackState;
  autoplayBlocked: boolean;
  paused: boolean;
  /** Completed sentences actually heard. */
  heardText: string;
  /** Text handed to playback so far, including a sentence still playing. */
  spokenText: string;
  queuedSources: number;
}

export interface SpeechPlayerOptions {
  audioContext?: AudioContextLike;
  createAudioContext?: () => AudioContextLike;
  /** Default fade used by `fadeOut`. Default 40 ms. */
  fadeMs?: number;
  /** Extra scheduling lead before the first source. Default 0. */
  leadMs?: number;
  cleanup?: SpeechCleanupConfig;
}

export interface SpeechPlayOptions {
  voice?: string;
  language?: string;
  signal?: AbortSignal;
  cleanup?: SpeechCleanupConfig;
}

interface ScheduledGroup {
  text: string;
  textKey: string;
  endTime: number;
  finalized: boolean;
}

interface ActiveSource {
  source: AudioBufferSourceLike;
  endTime: number;
}

function defaultAudioContext(): AudioContextLike {
  const global = globalThis as unknown as {
    AudioContext?: new () => AudioContextLike;
    webkitAudioContext?: new () => AudioContextLike;
  };
  const Ctor = global.AudioContext ?? global.webkitAudioContext;
  if (Ctor === undefined) {
    throw new SpeechSynthesisError("Web Audio is unavailable in this runtime", {
      code: "synthesis_failed",
    });
  }
  return new Ctor();
}

/**
 * Gapless Web Audio player with pause/fade/immediate stop, autoplay-blocked
 * reporting, and sentence-accurate heard-text reporting.
 */
export class SpeechPlayer {
  private readonly context: AudioContextLike;
  private readonly fadeMs: number;
  private readonly leadSeconds: number;
  private readonly cleanup: SpeechCleanupConfig | undefined;
  private readonly listeners = new Set<(snapshot: SpeechPlayerSnapshot) => void>();

  private state: PlaybackState = "idle";
  private autoplayBlocked = false;
  private paused = false;
  private generation = 0;
  private controller: AbortController | null = null;
  private removeExternalAbort: (() => void) | null = null;
  private gain: GainNodeLike | null = null;
  private sources: ActiveSource[] = [];
  private nextStartTime = 0;
  private groups: ScheduledGroup[] = [];
  private heardText = "";
  private spokenText = "";
  private finishPlayback: ((snapshot: SpeechPlayerSnapshot) => void) | null = null;
  private rejectPlayback: ((reason: unknown) => void) | null = null;
  private blockedTimer: ReturnType<typeof setTimeout> | null = null;
  private streamDone = false;
  private synthesizer: SpeechSynthesizer | null = null;
  private externalPlayback = false;

  public constructor(options: SpeechPlayerOptions = {}) {
    this.context = options.audioContext ?? options.createAudioContext?.() ?? defaultAudioContext();
    this.fadeMs = Math.max(0, options.fadeMs ?? 40);
    this.leadSeconds = Math.max(0, options.leadMs ?? 0) / 1000;
    this.cleanup = options.cleanup;
  }

  public subscribe(listener: (snapshot: SpeechPlayerSnapshot) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  public getState(): SpeechPlayerSnapshot {
    this.refreshHeard();
    return {
      state: this.state,
      autoplayBlocked: this.autoplayBlocked,
      paused: this.paused,
      heardText: this.heardText,
      spokenText: this.spokenText,
      queuedSources: this.sources.length,
    };
  }

  /**
   * Synthesize and play text or streamed text. Resolves when playback ends or
   * is stopped; pauses keep the promise pending.
   */
  public play(
    synthesizer: SpeechSynthesizer,
    text: string | AsyncIterable<string>,
    options: SpeechPlayOptions = {},
  ): Promise<SpeechPlayerSnapshot> {
    if (this.state === "playing" || this.state === "paused" || this.state === "blocked" || this.state === "loading") {
      this.stop();
    }
    const generation = ++this.generation;
    this.state = "loading";
    this.paused = false;
    this.autoplayBlocked = false;
    this.heardText = "";
    this.spokenText = "";
    this.groups = [];
    this.sources = [];
    this.streamDone = false;
    this.nextStartTime = this.context.currentTime;
    this.gain = this.context.createGain();
    this.gain.connect(this.context.destination);
    this.synthesizer = synthesizer;
    this.externalPlayback = synthesizer.sampleRate === 0;
    const controller = new AbortController();
    this.controller = controller;
    const removeExternal = (): void => {
      options.signal?.removeEventListener("abort", onExternalAbort);
    };
    const onExternalAbort = (): void => {
      if (generation === this.generation) this.stop();
    };
    if (options.signal?.aborted === true) return Promise.resolve(this.stop());
    options.signal?.addEventListener("abort", onExternalAbort, { once: true });
    this.removeExternalAbort = removeExternal;

    const playPromise = new Promise<SpeechPlayerSnapshot>((resolve, reject) => {
      this.finishPlayback = resolve;
      this.rejectPlayback = reject;
    });

    // External synthesizers (for example speechSynthesis) have no PCM and use
    // their own playback path, so an AudioContext autoplay lock must not block them.
    if (synthesizer.sampleRate > 0) this.attemptResume();
    const cleanup = options.cleanup ?? this.cleanup;
    void this.consume(synthesizer, text, options, controller.signal, cleanup, generation);
    return playPromise;
  }

  /** Pause playback immediately, including while audio is still loading. */
  public pause(): void {
    if (this.state !== "playing" && this.state !== "loading") return;
    this.paused = true;
    this.state = "paused";
    this.emit();
    if (this.externalPlayback) {
      const synth = this.synthesizer;
      try {
        const result = synth?.pause?.();
        if (result instanceof Promise) void result.catch(() => undefined);
      } catch {
        // Best-effort external pause.
      }
      return;
    }
    void this.context.suspend().catch(() => undefined);
  }

  /** Resume after pause, or unlock autoplay-blocked playback from a user gesture. */
  public async resume(): Promise<void> {
    if (this.state !== "paused" && !this.autoplayBlocked) return;
    if (this.externalPlayback) {
      try {
        await this.synthesizer?.resume?.();
      } catch {
        // Best-effort external resume.
      }
      this.autoplayBlocked = false;
      this.paused = false;
      if (this.generation > 0 && (this.state === "paused" || this.state === "blocked")) {
        this.state = "playing";
      }
      this.emit();
      this.finishIfDone(this.generation);
      return;
    }
    try {
      await this.context.resume();
    } catch {
      // A blocked context stays blocked until a user gesture succeeds.
    }
    if (this.context.state === "running") {
      this.autoplayBlocked = false;
      this.paused = false;
      if (this.generation > 0 && (this.state === "paused" || this.state === "blocked")) {
        this.state = "playing";
      }
    } else if (this.state === "paused") {
      this.state = "paused";
    } else {
      this.state = "blocked";
      this.autoplayBlocked = true;
    }
    this.emit();
    this.finishIfDone(this.generation);
  }

  /** Fade the current audio out, then stop and clear anything queued. */
  public fadeOut(ms: number = this.fadeMs): Promise<SpeechPlayerSnapshot> {
    return Promise.resolve(this.stop({ fadeMs: ms }));
  }

  /**
   * Stop playback at once by default, clearing queued audio. A positive
   * `fadeMs` ramps the gain before stopping scheduled sources.
   */
  public stop(options: { fadeMs?: number } = {}): SpeechPlayerSnapshot {
    const fadeMs = Math.max(0, options.fadeMs ?? 0);
    const wasActive = this.state !== "idle" && this.state !== "ended" && this.state !== "stopped";
    this.generation += 1;
    this.clearBlockedTimer();
    this.controller?.abort();
    this.controller = null;
    this.removeExternalAbort?.();
    this.removeExternalAbort = null;
    const now = this.context.currentTime;
    if (this.gain !== null) {
      if (fadeMs > 0) {
        const end = now + fadeMs / 1000;
        const gain = this.gain.gain;
        gain.cancelScheduledValues?.(now);
        gain.setValueAtTime?.(gain.value, now);
        gain.linearRampToValueAtTime?.(0, end);
        const fadingGain = this.gain;
        setTimeout(() => {
          fadingGain.disconnect?.();
        }, fadeMs);
        for (const active of this.sources) {
          active.source.onended = null;
          active.source.stop(end);
        }
      } else {
        this.gain.gain.value = 0;
        for (const active of this.sources) {
          active.source.onended = null;
          active.source.stop(now);
          active.source.disconnect?.();
        }
        this.gain.disconnect?.();
      }
    }
    this.sources = [];
    this.streamDone = true;
    this.paused = false;
    this.autoplayBlocked = false;
    this.gain = null;
    this.synthesizer = null;
    this.externalPlayback = false;
    this.refreshHeard(true);
    this.state = wasActive || this.state === "blocked" || this.state === "loading" ? "stopped" : "idle";
    const resolve = this.finishPlayback;
    this.finishPlayback = null;
    this.rejectPlayback = null;
    const snapshot = this.getState();
    this.emit();
    resolve?.(snapshot);
    return snapshot;
  }

  /** Release the underlying audio context. */
  public async close(): Promise<void> {
    this.stop();
    await this.context.close?.().catch(() => undefined);
  }

  private async attemptResume(): Promise<void> {
    if (this.context.state === "running") {
      this.clearBlocked();
      return;
    }
    this.clearBlockedTimer();
    let settled = false;
    const timer = setTimeout(() => {
      if (this.blockedTimer === timer) this.blockedTimer = null;
      if (!settled) this.markAutoplayBlocked();
    }, 25);
    this.blockedTimer = timer;
    try {
      await this.context.resume();
      settled = true;
      if (this.blockedTimer === timer) this.blockedTimer = null;
      clearTimeout(timer);
      if (this.context.state === "running") this.clearBlocked();
      else this.markAutoplayBlocked();
    } catch {
      settled = true;
      if (this.blockedTimer === timer) this.blockedTimer = null;
      clearTimeout(timer);
      this.markAutoplayBlocked();
    }
  }

  private markAutoplayBlocked(): void {
    if (
      this.state === "idle" ||
      this.state === "ended" ||
      this.state === "stopped" ||
      this.state === "paused"
    ) {
      return;
    }
    this.autoplayBlocked = true;
    this.state = "blocked";
    this.emit();
  }

  private clearBlockedTimer(): void {
    if (this.blockedTimer !== null) {
      clearTimeout(this.blockedTimer);
      this.blockedTimer = null;
    }
  }

  private clearBlocked(): void {
    this.clearBlockedTimer();
    if (!this.autoplayBlocked && this.state !== "blocked") return;
    this.autoplayBlocked = false;
    if (this.state === "blocked") this.state = "playing";
    this.emit();
    this.finishIfDone(this.generation);
  }

  private async consume(
    synthesizer: SpeechSynthesizer,
    text: string | AsyncIterable<string>,
    options: SpeechPlayOptions,
    signal: AbortSignal,
    cleanup: SpeechCleanupConfig | undefined,
    generation: number,
  ): Promise<void> {
    try {
      for await (const chunk of synthesizer.stream(text, {
        ...(options.voice === undefined ? {} : { voice: options.voice }),
        ...(options.language === undefined ? {} : { language: options.language }),
        ...(cleanup === undefined ? {} : { cleanup }),
        signal,
      })) {
        if (generation !== this.generation || signal.aborted) return;
        if (chunk.external === true) {
          if (!this.paused && (this.state === "loading" || this.state === "blocked")) {
            this.state = "playing";
            this.autoplayBlocked = false;
            this.emit();
          }
          if (chunk.text !== undefined && chunk.text.trim().length > 0) {
            this.appendSpoken(chunk.text);
            this.appendHeard(chunk.text);
          }
          continue;
        }
        if (chunk.audio.length === 0) continue;
        this.scheduleChunk(chunk, synthesizer.sampleRate, generation);
      }
      if (generation !== this.generation) return;
      this.streamDone = true;
      this.finalizeOpenGroup();
      this.refreshHeard();
      this.emit();
      this.finishIfDone(generation);
    } catch (error) {
      if (generation !== this.generation || signal.aborted) return;
      const now = this.context.currentTime;
      for (const active of this.sources) {
        active.source.onended = null;
        active.source.stop(now);
        active.source.disconnect?.();
      }
      this.sources = [];
      this.gain?.disconnect?.();
      this.gain = null;
      if (error instanceof SpeechSynthesisError && error.code === "autoplay_blocked") {
        this.state = "blocked";
        this.autoplayBlocked = true;
      } else {
        this.state = "idle";
      }
      this.synthesizer = null;
      this.externalPlayback = false;
      this.emit();
      const reject = this.rejectPlayback;
      this.finishPlayback = null;
      this.rejectPlayback = null;
      reject?.(error);
    }
  }

  private scheduleChunk(chunk: SpeechChunk, fallbackSampleRate: number, generation: number): void {
    if (this.gain === null) return;
    const sampleRate = chunk.sampleRate > 0 ? chunk.sampleRate : fallbackSampleRate;
    if (!Number.isFinite(sampleRate) || sampleRate <= 0) {
      throw new SpeechSynthesisError("speech chunk has no valid sample rate", {
        code: "synthesis_failed",
      });
    }
    const buffer = this.context.createBuffer(1, chunk.audio.length, sampleRate);
    const data = buffer.getChannelData?.(0);
    if (data !== undefined) data.set(chunk.audio);
    const source = this.context.createBufferSource();
    source.buffer = buffer;
    source.connect(this.gain);
    const startTime = Math.max(this.context.currentTime + this.leadSeconds, this.nextStartTime);
    const endTime = startTime + buffer.duration;
    this.nextStartTime = endTime;
    if (chunk.text !== undefined && chunk.text.length > 0) {
      const textKey = chunk.textId ?? chunk.text;
      const last = this.groups.at(-1);
      if (
        last !== undefined &&
        !last.finalized &&
        last.text === chunk.text &&
        last.textKey === textKey
      ) {
        last.endTime = endTime;
      } else {
        if (last !== undefined) last.finalized = true;
        this.groups.push({
          text: chunk.text,
          textKey,
          endTime,
          finalized: false,
        });
        this.appendSpoken(chunk.text);
      }
    }
    const active: ActiveSource = { source, endTime };
    this.sources.push(active);
    source.onended = () => {
      if (generation !== this.generation) return;
      this.sources = this.sources.filter((entry) => entry !== active);
      this.refreshHeard();
      this.emit();
      this.finishIfDone(generation);
    };
    source.start(startTime);
    if (!this.paused && (this.state === "loading" || this.state === "blocked")) {
      this.state = this.autoplayBlocked ? "blocked" : "playing";
    }
    this.emit();
  }

  private finalizeOpenGroup(): void {
    const last = this.groups.at(-1);
    if (last !== undefined) last.finalized = true;
  }

  private refreshHeard(includeUnfinalized = false): void {
    const now = this.context.currentTime;
    const remaining: ScheduledGroup[] = [];
    for (const group of this.groups) {
      const heard =
        group.endTime <= now + 1e-6 && (group.finalized || includeUnfinalized);
      if (!heard) {
        remaining.push(group);
        continue;
      }
      const trimmed = group.text.trim();
      if (trimmed.length > 0) {
        this.heardText =
          this.heardText.length === 0 ? trimmed : `${this.heardText} ${trimmed}`;
      }
    }
    this.groups = remaining;
  }

  private appendSpoken(text: string): void {
    const trimmed = text.trim();
    if (trimmed.length === 0) return;
    this.spokenText =
      this.spokenText.length === 0 ? trimmed : `${this.spokenText} ${trimmed}`;
  }

  private appendHeard(text: string): void {
    const trimmed = text.trim();
    if (trimmed.length === 0) return;
    this.heardText =
      this.heardText.length === 0 ? trimmed : `${this.heardText} ${trimmed}`;
    this.emit();
  }

  private finishIfDone(generation: number): void {
    if (generation !== this.generation) return;
    if (!this.streamDone || this.sources.length > 0) return;
    if (this.state === "paused" || this.state === "blocked") return;
    this.clearBlockedTimer();
    this.state = "ended";
    this.removeExternalAbort?.();
    this.removeExternalAbort = null;
    const resolve = this.finishPlayback;
    this.finishPlayback = null;
    this.rejectPlayback = null;
    this.gain?.disconnect?.();
    this.gain = null;
    this.synthesizer = null;
    this.externalPlayback = false;
    const snapshot = this.getState();
    this.emit();
    resolve?.(snapshot);
  }

  private emit(): void {
    const snapshot = this.getState();
    for (const listener of this.listeners) listener(snapshot);
  }
}
