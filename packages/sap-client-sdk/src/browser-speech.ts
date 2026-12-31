/** Last-resort browser speechSynthesis adapter with explicit privacy/network caveat. */

import { normalizeSpeechLanguage } from "./phonon";
import {
  streamSpeechSentences,
  SpeechSynthesisError,
  speechAbortError,
  throwIfSpeechAborted,
  type SpeechChunk,
  type SpeechCleanupConfig,
  type SpeechStreamOptions,
  type SpeechSynthesizer,
  type VoiceInfo,
} from "./speech";

/** Browsers may route speechSynthesis voices through their own network services. */
export const BROWSER_SPEECH_PRIVACY_CAVEAT =
  "Browser speechSynthesis voices are provided by the device and may use the network (some browsers' voices are cloud-backed), so this last-resort adapter is not reliably private or offline.";

export interface BrowserSpeechVoiceLike {
  voiceURI?: string;
  name: string;
  lang: string;
  default?: boolean;
  localService?: boolean;
}

export interface BrowserUtteranceLike {
  text: string;
  lang: string;
  voice: BrowserSpeechVoiceLike | null;
  onstart: (() => void) | null;
  onend: (() => void) | null;
  onerror: ((event: { error?: string }) => void) | null;
}

export type BrowserUtteranceConstructor = new (text?: string) => BrowserUtteranceLike;

export interface BrowserSpeechSynthesisLike {
  getVoices(): BrowserSpeechVoiceLike[];
  speak(utterance: BrowserUtteranceLike): void;
  cancel(): void;
  pause?(): void;
  resume?(): void;
  addEventListener?(type: "voiceschanged", listener: () => void): void;
  removeEventListener?(type: "voiceschanged", listener: () => void): void;
}

export interface BrowserSpeechOptions {
  speechSynthesis?: BrowserSpeechSynthesisLike;
  SpeechSynthesisUtterance?: BrowserUtteranceConstructor;
  language?: string;
  voice?: string;
  cleanup?: SpeechCleanupConfig;
}

function defaultSpeechSynthesis(): BrowserSpeechSynthesisLike {
  const speech = (globalThis as { speechSynthesis?: BrowserSpeechSynthesisLike }).speechSynthesis;
  if (speech === undefined) {
    throw new SpeechSynthesisError("browser speechSynthesis is unavailable", {
      code: "synthesis_failed",
    });
  }
  return speech;
}

function defaultUtteranceConstructor(): BrowserUtteranceConstructor {
  const Ctor = (
    globalThis as {
      SpeechSynthesisUtterance?: BrowserUtteranceConstructor;
    }
  ).SpeechSynthesisUtterance;
  if (Ctor === undefined) {
    throw new SpeechSynthesisError("browser SpeechSynthesisUtterance is unavailable", {
      code: "synthesis_failed",
    });
  }
  return Ctor;
}

function browserVoiceId(voice: BrowserSpeechVoiceLike): string {
  return voice.voiceURI !== undefined && voice.voiceURI.length > 0
    ? voice.voiceURI
    : voice.name;
}

/**
 * Create a speechSynthesis synthesizer. It yields external marker chunks after
 * each utterance finishes because the Web Speech API exposes no PCM samples.
 */
export function createBrowserSpeechSynthesizer(
  options: BrowserSpeechOptions = {},
): SpeechSynthesizer & { readonly privacyCaveat: string } {
  const speech = options.speechSynthesis ?? defaultSpeechSynthesis();
  const Utterance = options.SpeechSynthesisUtterance ?? defaultUtteranceConstructor();
  let closed = false;
  let cancelActiveUtterance: ((error: SpeechSynthesisError) => void) | null = null;

  const readVoices = (): VoiceInfo[] =>
    speech.getVoices().map((voice) => ({
      id: browserVoiceId(voice),
      name: voice.name,
      language: voice.lang,
      license: "device-provided",
      attribution:
        voice.localService === false
          ? "Browser/system speechSynthesis voice (may use the network)."
          : "Browser/system speechSynthesis voice.",
    }));

  const readLanguages = (): string[] => {
    const available = [
      ...new Set(
        readVoices()
          .map((voice) => normalizeSpeechLanguage(voice.language))
          .filter((lang) => lang.length > 0),
      ),
    ];
    if (available.length === 0 && options.language !== undefined) {
      return [normalizeSpeechLanguage(options.language)];
    }
    return available;
  };

  const completedSentences: string[] = [];
  let currentSentence = "";
  const synthesizer: SpeechSynthesizer & { readonly privacyCaveat: string } = {
    privacyCaveat: BROWSER_SPEECH_PRIVACY_CAVEAT,
    get spokenText(): string {
      return [...completedSentences, currentSentence]
        .map((sentence) => sentence.trim())
        .filter((sentence) => sentence.length > 0)
        .join(" ");
    },
    pause(): void {
      if (!closed) speech.pause?.();
    },
    resume(): void {
      if (!closed) speech.resume?.();
    },
    get languages(): string[] {
      return readLanguages();
    },
    get voices(): VoiceInfo[] {
      return readVoices();
    },
    sampleRate: 0,
    stream(
      text: string | AsyncIterable<string>,
      streamOptions: SpeechStreamOptions = {},
    ): AsyncGenerator<SpeechChunk> {
      completedSentences.length = 0;
      currentSentence = "";
      return (async function* () {
      if (closed) {
        throw new SpeechSynthesisError("browser speech synthesizer is closed", {
          code: "closed",
        });
      }
      const currentVoices = speech.getVoices();
      const requestedLanguage = streamOptions.language ?? options.language;
      const language =
        requestedLanguage === undefined ? undefined : normalizeSpeechLanguage(requestedLanguage);
      if (
        language !== undefined &&
        currentVoices.length > 0 &&
        !currentVoices.some((voice) => normalizeSpeechLanguage(voice.lang) === language)
      ) {
        throw new SpeechSynthesisError(
          `browser speech has no voice for language '${requestedLanguage}'`,
          { code: "unsupported_language", language: requestedLanguage },
        );
      }
      const requestedVoiceId = streamOptions.voice ?? options.voice;
      let selectedVoice: BrowserSpeechVoiceLike | undefined;
      if (requestedVoiceId !== undefined) {
        selectedVoice = currentVoices.find(
          (voice) => browserVoiceId(voice) === requestedVoiceId || voice.name === requestedVoiceId,
        );
        if (selectedVoice === undefined) {
          throw new SpeechSynthesisError(
            `browser speech has no voice '${requestedVoiceId}'`,
            { code: "unsupported_voice", voice: requestedVoiceId },
          );
        }
      } else if (language !== undefined) {
        selectedVoice = currentVoices.find(
          (voice) => normalizeSpeechLanguage(voice.lang) === language,
        );
      } else {
        selectedVoice =
          currentVoices.find((voice) => voice.default === true) ?? currentVoices[0];
      }
      if (
        selectedVoice !== undefined &&
        language !== undefined &&
        normalizeSpeechLanguage(selectedVoice.lang) !== language
      ) {
        throw new SpeechSynthesisError(
          `browser voice '${browserVoiceId(selectedVoice)}' speaks '${selectedVoice.lang}', not '${requestedLanguage ?? language}'`,
          {
            code: "unsupported_voice",
            voice: browserVoiceId(selectedVoice),
            language: requestedLanguage ?? language,
          },
        );
      }
      let sentenceIndex = 0;
      for await (const sentence of streamSpeechSentences(text, {
        ...(options.cleanup === undefined && streamOptions.cleanup === undefined
          ? {}
          : { cleanup: streamOptions.cleanup ?? options.cleanup }),
        ...(streamOptions.signal === undefined ? {} : { signal: streamOptions.signal }),
      })) {
        if (closed) {
          throw new SpeechSynthesisError("browser speech synthesizer is closed", {
            code: "closed",
          });
        }
        throwIfSpeechAborted(streamOptions.signal);
        const textId = String(sentenceIndex++);
        currentSentence = sentence;
        const utterance = new Utterance(sentence);
        utterance.text = sentence;
        utterance.lang = selectedVoice?.lang ?? requestedLanguage ?? "";
        utterance.voice = selectedVoice ?? null;
        await new Promise<void>((resolve, reject) => {
          let settled = false;
          const cleanup = (): void => {
            streamOptions.signal?.removeEventListener("abort", onAbort);
            if (cancelActiveUtterance === onClose) cancelActiveUtterance = null;
          };
          const onAbort = (): void => {
            if (settled) return;
            settled = true;
            cleanup();
            speech.cancel();
            speech.resume?.();
            reject(speechAbortError(streamOptions.signal));
          };
          const onClose = (error: SpeechSynthesisError): void => {
            if (settled) return;
            settled = true;
            cleanup();
            speech.cancel();
            speech.resume?.();
            reject(error);
          };
          cancelActiveUtterance = onClose;
          utterance.onend = () => {
            if (settled) return;
            settled = true;
            cleanup();
            resolve();
          };
          utterance.onerror = (event) => {
            if (settled) return;
            settled = true;
            cleanup();
            speech.cancel();
            speech.resume?.();
            if (event.error === "not-allowed") {
              reject(
                new SpeechSynthesisError(
                  "browser speech was blocked before a user gesture (autoplay policy)",
                  { code: "autoplay_blocked" },
                ),
              );
              return;
            }
            if (closed) {
              reject(
                new SpeechSynthesisError("browser speech synthesizer is closed", {
                  code: "closed",
                }),
              );
              return;
            }
            if (streamOptions.signal?.aborted === true) {
              reject(speechAbortError(streamOptions.signal));
              return;
            }
            reject(
              new SpeechSynthesisError(
                `browser speech failed: ${event.error ?? "unknown error"}`,
                { code: "synthesis_failed" },
              ),
            );
          };
          if (streamOptions.signal?.aborted === true) {
            onAbort();
            return;
          }
          streamOptions.signal?.addEventListener("abort", onAbort, { once: true });
          speech.speak(utterance);
        });
        throwIfSpeechAborted(streamOptions.signal);
        completedSentences.push(sentence);
        currentSentence = "";
        yield {
          audio: new Float32Array(0),
          sampleRate: 0,
          text: sentence,
          textId,
          external: true,
        };
      }
      })();
    },
    async close(): Promise<void> {
      if (closed) return;
      closed = true;
      const cancel = cancelActiveUtterance;
      cancelActiveUtterance = null;
      if (cancel !== null) {
        cancel(
          new SpeechSynthesisError("browser speech synthesizer is closed", {
            code: "closed",
          }),
        );
      }
    },
  };
  return synthesizer;
}
