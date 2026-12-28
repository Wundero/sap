import { expect, test } from "bun:test";
import { LiveRecordingController } from "../src/live";
import type { RecordingsClient } from "../src/recordings";
import {
  applyCorrection,
  type CorrectionEvent,
  type Transcript,
} from "../src/transcript";

function transcript(status: Transcript["status"] = "provisional"): Transcript {
  return {
    status,
    language: "en",
    utterances: [
      {
        id: "u1",
        start_ms: 0,
        end_ms: 900,
        text: "helo world",
        speaker: null,
        words: [
          { id: "w1", start_ms: 0, end_ms: 400, text: "helo", confidence: 0.8 },
          { id: "w2", start_ms: 400, end_ms: 900, text: "world", confidence: 0.8 },
        ],
      },
    ],
  };
}

function correction(span: CorrectionEvent["spans"][number]): CorrectionEvent {
  return {
    window_id: "win-1",
    session_id: "s1",
    window: { start_ms: 0, end_ms: 900 },
    spans: [span],
  };
}

test("applyCorrection replaces words by stable utterance and word ids", () => {
  const updated = applyCorrection(
    transcript(),
    correction({
      utterance_id: "u1",
      from_word_id: "w1",
      to_word_id: "w1",
      from_word_index: 0,
      to_word_index: 1,
      from_ms: 0,
      to_ms: 400,
      old_text: "helo",
      text: "hello",
      kind: "replace",
    }),
  );
  expect(updated.utterances[0].id).toBe("u1");
  expect(updated.utterances[0].text).toBe("hello world");
  expect(updated.utterances[0].words?.[0].text).toBe("hello");
  expect(updated.utterances[0].words?.[0].id).not.toBe("w1");
  // Original transcript is not mutated.
  expect(transcript().utterances[0].text).toBe("helo world");
});

test("applyCorrection applies insert and delete spans", () => {
  let updated = applyCorrection(
    transcript(),
    correction({
      utterance_id: "u1",
      from_word_index: 1,
      to_word_index: 1,
      from_ms: 400,
      to_ms: 400,
      text: "big",
      kind: "insert",
    }),
  );
  expect(updated.utterances[0].text).toBe("helo big world");
  updated = applyCorrection(
    updated,
    correction({
      utterance_id: "u1",
      from_word_id: "w2",
      to_word_id: "w2",
      from_word_index: 2,
      to_word_index: 3,
      from_ms: 400,
      to_ms: 900,
      old_text: "world",
      text: "",
      kind: "delete",
    }),
  );
  expect(updated.utterances[0].text).toBe("helo big");
});

test("applyCorrection falls back to stable word ids when indices are stale", () => {
  const updated = applyCorrection(
    transcript(),
    correction({
      utterance_id: "u1",
      from_word_id: "w2",
      to_word_id: "w2",
      from_word_index: 10,
      to_word_index: 11,
      from_ms: 400,
      to_ms: 900,
      old_text: "world",
      text: "earth",
      kind: "replace",
    }),
  );
  expect(updated.utterances[0].text).toBe("helo earth");
});

test("late corrections never overwrite final transcripts", () => {
  const finalTranscript = transcript("final");
  const updated = applyCorrection(
    finalTranscript,
    correction({
      utterance_id: "u1",
      from_word_index: 0,
      to_word_index: 1,
      from_ms: 0,
      to_ms: 400,
      text: "hello",
      kind: "replace",
    }),
  );
  expect(updated).toBe(finalTranscript);
  expect(updated.utterances[0].text).toBe("helo world");
});

test("LiveRecordingController applies direct and durable correction events", () => {
  const controller = new LiveRecordingController({} as unknown as RecordingsClient);
  const dispatch = (event: Record<string, unknown>) =>
    (controller as unknown as { onServerEvent(event: Record<string, unknown>): void }).onServerEvent(
      event,
    );
  dispatch({ type: "transcript", transcript: transcript() });
  dispatch({
    type: "correction",
    ...correction({
      utterance_id: "u1",
      from_word_id: "w1",
      to_word_id: "w1",
      from_word_index: 0,
      to_word_index: 1,
      from_ms: 0,
      to_ms: 400,
      old_text: "helo",
      text: "hello",
      kind: "replace",
    }),
  });
  expect(controller.getTranscript()?.utterances[0].text).toBe("hello world");
  // Wrapped durable recording event form also applies.
  dispatch({
    type: "event",
    id: 7,
    event_type: "correction",
    data: correction({
      utterance_id: "u1",
      from_word_id: "w2",
      to_word_id: "w2",
      from_word_index: 1,
      to_word_index: 2,
      from_ms: 400,
      to_ms: 900,
      old_text: "world",
      text: "earth",
      kind: "replace",
    }),
  });
  expect(controller.getTranscript()?.utterances[0].text).toBe("hello earth");
  // A final transcript supersedes later corrections.
  dispatch({ type: "event", id: 8, event_type: "transcript", data: { transcript: transcript("final") } });
  dispatch({
    type: "correction",
    ...correction({
      utterance_id: "u1",
      from_word_index: 0,
      to_word_index: 1,
      text: "ignored",
      kind: "replace",
    }),
  });
  expect(controller.getTranscript()?.utterances[0].text).toBe("helo world");
});
