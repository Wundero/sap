/** SAP server speech synthesizer adapter using the authenticated `/v1/tts` API. */

import { SdkRequestError, SdkTransport, type ClientConfig } from "./transport";
import { normalizeSpeechLanguage } from "./phonon";
import {
  decodeWavPcm,
  speechAbortError,
  SpeechSynthesisError,
  streamSpeechSentences,
  throwIfSpeechAborted,
  type SpeechChunk,
  type SpeechCleanupConfig,
  type SpeechStreamOptions,
  type SpeechSynthesizer,
  type VoiceInfo,
} from "./speech";

export interface ServerSpeechOptions {
  /** Existing SDK transport, or pass `baseUrl` to create one. */
  transport?: SdkTransport;
  baseUrl?: string;
  credentials?: ClientConfig["credentials"];
  fetch?: ClientConfig["fetch"];
  /** Languages configured on the SAP server. */
  languages?: string[];
  /** Configured server voices; defaults to a single placeholder voice. */
  voices?: VoiceInfo[];
  /** Default voice sent with requests. */
  voice?: string;
  /** Default language sent with requests; omit to let the server detect it. */
  language?: string;
  sampleRate?: number;
  cleanup?: SpeechCleanupConfig;
}

const DEFAULT_SERVER_LANGUAGES = [
  "en",
  "zh",
  "ja",
  "ko",
  "de",
  "fr",
  "ru",
  "pt",
  "es",
  "it",
  "ar",
  "da",
  "el",
  "fi",
  "he",
  "hi",
  "ms",
  "nl",
  "no",
  "pl",
  "sv",
  "sw",
  "tr",
];

/** Default placeholder licence marker for server voices configured by deployment. */
export const SERVER_SPEECH_LICENSE = "server-configured";

function normalizeVoices(options: ServerSpeechOptions): VoiceInfo[] {
  if (options.voices !== undefined && options.voices.length > 0) return options.voices;
  const language =
    options.languages?.[0] ?? (options.language ? normalizeSpeechLanguage(options.language) : "en");
  return [
    {
      id: options.voice ?? "default",
      name: "SAP server default",
      language,
      license: SERVER_SPEECH_LICENSE,
      attribution: "Voice configured on the SAP server.",
    },
  ];
}

/**
 * Create a synthesizer that streams text through `/v1/tts/stream` using the
 * normal SDK transport (bearer auth, header provider, and 401 refresh).
 */
export function createServerSynthesizer(options: ServerSpeechOptions): SpeechSynthesizer {
  const transport =
    options.transport ??
    (options.baseUrl === undefined
      ? undefined
      : new SdkTransport({
          baseUrl: options.baseUrl,
          ...(options.credentials === undefined ? {} : { credentials: options.credentials }),
          ...(options.fetch === undefined ? {} : { fetch: options.fetch }),
        }));
  if (transport === undefined) {
    throw new SpeechSynthesisError(
      "server synthesizer requires a transport or baseUrl",
      { code: "synthesis_failed" },
    );
  }
  const explicitVoices = options.voices !== undefined && options.voices.length > 0;
  const voices = normalizeVoices(options);
  const languages =
    options.languages !== undefined && options.languages.length > 0
      ? [...options.languages]
      : options.voices !== undefined && options.voices.length > 0
        ? [...new Set(options.voices.map((voice) => normalizeSpeechLanguage(voice.language)))]
        : [...DEFAULT_SERVER_LANGUAGES];
  let sampleRate = options.sampleRate ?? 24_000;
  let closed = false;

  const synthesizer: SpeechSynthesizer = {
    languages,
    voices,
    get sampleRate(): number {
      return sampleRate;
    },
    async *stream(
      text: string | AsyncIterable<string>,
      streamOptions: SpeechStreamOptions = {},
    ): AsyncGenerator<SpeechChunk> {
      if (closed) {
        throw new SpeechSynthesisError("server speech synthesizer is closed", {
          code: "closed",
        });
      }
      const requestedLanguage =
        streamOptions.language ?? options.language;
      const language =
        requestedLanguage === undefined
          ? undefined
          : normalizeSpeechLanguage(requestedLanguage);
      if (
        language !== undefined &&
        !languages.some((entry) => normalizeSpeechLanguage(entry) === language)
      ) {
        throw new SpeechSynthesisError(
          `server speech does not support language '${requestedLanguage}'`,
          { code: "unsupported_language", language: requestedLanguage },
        );
      }
      // Omit `voice` unless the caller/config selected one so the server's
      // configured default voice (SAP_TTS_DEFAULT_VOICE) is preserved.
      const voiceId = streamOptions.voice ?? options.voice;
      if (
        voiceId !== undefined &&
        !voices.some((entry) => entry.id === voiceId)
      ) {
        throw new SpeechSynthesisError(
          `server speech has no voice '${voiceId}'`,
          { code: "unsupported_voice", voice: voiceId },
        );
      }
      if (language !== undefined && explicitVoices && voiceId !== undefined) {
        const selectedVoice = voices.find((entry) => entry.id === voiceId);
        if (
          selectedVoice !== undefined &&
          normalizeSpeechLanguage(selectedVoice.language) !== language
        ) {
          throw new SpeechSynthesisError(
            `server voice '${selectedVoice.id}' speaks '${selectedVoice.language}', not '${requestedLanguage ?? language}'`,
            {
              code: "unsupported_voice",
              voice: selectedVoice.id,
              language: requestedLanguage ?? language,
            },
          );
        }
      }
      let sentenceIndex = 0;
      for await (const sentence of streamSpeechSentences(text, {
        ...(options.cleanup === undefined && streamOptions.cleanup === undefined
          ? {}
          : { cleanup: streamOptions.cleanup ?? options.cleanup }),
        ...(streamOptions.signal === undefined ? {} : { signal: streamOptions.signal }),
      })) {
        throwIfSpeechAborted(streamOptions.signal);
        const textId = String(sentenceIndex++);
        const body: Record<string, string> = { text: sentence };
        if (requestedLanguage !== undefined) body.language = requestedLanguage;
        if (voiceId !== undefined) body.voice = voiceId;
        let response: Response;
        try {
          response = await transport.request("/v1/tts/stream", {
            method: "POST",
            body: JSON.stringify(body),
            ...(streamOptions.signal === undefined ? {} : { signal: streamOptions.signal }),
          });
        } catch (error) {
          if (streamOptions.signal?.aborted === true) {
            throw speechAbortError(streamOptions.signal);
          }
          throw error;
        }
        if (!response.ok) {
          throw await SdkRequestError.fromResponse(response);
        }
        const requestId = response.headers.get("x-tts-request-id") ?? undefined;
        let cancelPromise: Promise<void> | undefined;
        const cancelRequest = (): Promise<void> => {
          if (requestId === undefined || requestId.length === 0) return Promise.resolve();
          cancelPromise ??= transport
            .request(`/v1/tts/stream/${encodeURIComponent(requestId)}/cancel`, {
              method: "POST",
            })
            .then(() => undefined)
            .catch(() => undefined);
          return cancelPromise;
        };
        const onAbort = (): void => {
          void cancelRequest();
        };
        streamOptions.signal?.addEventListener("abort", onAbort, { once: true });
        try {
          throwIfSpeechAborted(streamOptions.signal);
          let bytes: ArrayBuffer;
          try {
            bytes = await response.arrayBuffer();
          } catch (error) {
            if (streamOptions.signal?.aborted === true) {
              await cancelRequest();
              throw speechAbortError(streamOptions.signal);
            }
            throw new SpeechSynthesisError(
              `server speech response could not be read: ${
                error instanceof Error ? error.message : String(error)
              }`,
              { code: "synthesis_failed", cause: error },
            );
          }
          if (streamOptions.signal?.aborted === true) {
            await cancelRequest();
            throw speechAbortError(streamOptions.signal);
          }
          const decoded = decodeWavPcm(bytes);
          sampleRate = decoded.sampleRate;
          if (decoded.samples.length === 0) continue;
          yield {
            audio: decoded.samples,
            sampleRate: decoded.sampleRate,
            text: sentence,
            textId,
          };
        } finally {
          streamOptions.signal?.removeEventListener("abort", onAbort);
        }
      }
    },
    async close(): Promise<void> {
      closed = true;
    },
  };
  return synthesizer;
}
