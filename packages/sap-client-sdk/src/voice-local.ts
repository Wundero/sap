/** Voice adapter for the client-only local transcription API (#188). */

import type { LocalPcmFrame, LocalTranscriptUpdate } from "./local-engine";
import type { LocalTranscriber } from "./local-transcriber";
import type {
  VoicePcmFrame,
  VoiceTranscriber,
  VoiceTranscriptionResult,
  VoiceTranscriptUpdate,
} from "./voice-types";

function mapUpdate(update: LocalTranscriptUpdate): VoiceTranscriptUpdate {
  return {
    text: update.text,
    ...(update.final === undefined ? {} : { final: update.final }),
    ...(update.words === undefined ? {} : { words: update.words }),
    ...(update.language === undefined ? {} : { language: update.language }),
    ...(update.endOfTurn === undefined ? {} : { endOfTurn: update.endOfTurn }),
    ...(update.endOfTurnProbability === undefined
      ? {}
      : { endOfTurnProbability: update.endOfTurnProbability }),
  };
}

/** Wrap a LocalTranscriber (from `/local`) as a voice-session adapter. */
export function createLocalVoiceTranscriber(
  transcriber: LocalTranscriber,
): VoiceTranscriber {
  return {
    supportsStreaming: true,
    supportsEndOfTurn: true,
    local: true,
    async transcribe(audio, options = {}): Promise<VoiceTranscriptionResult> {
      const result = await transcriber.transcribe(audio, {
        ...(options.signal === undefined ? {} : { signal: options.signal }),
        ...(options.terms === undefined ? {} : { terms: [...options.terms] }),
        ...(options.onUpdate === undefined
          ? {}
          : { onUpdate: (update) => options.onUpdate?.(mapUpdate(update)) }),
      });
      return {
        text: result.text,
        words: result.words,
        ...(result.language === undefined ? {} : { language: result.language }),
        ...(result.endOfTurn === undefined ? {} : { endOfTurn: result.endOfTurn }),
        ...(result.endOfTurnProbability === undefined
          ? {}
          : { endOfTurnProbability: result.endOfTurnProbability }),
      };
    },
    transcribeStream(frames, options = {}) {
      return (async function* () {
        for await (const update of transcriber.transcribeStream(
          frames as AsyncIterable<LocalPcmFrame>,
          {
            ...(options.signal === undefined ? {} : { signal: options.signal }),
            ...(options.terms === undefined ? {} : { terms: [...options.terms] }),
            ...(options.onUpdate === undefined
              ? {}
              : { onUpdate: (value) => options.onUpdate?.(mapUpdate(value)) }),
          },
        )) {
          yield mapUpdate(update);
        }
      })();
    },
    close: () => transcriber.close(),
  };
}

export type { VoicePcmFrame };
