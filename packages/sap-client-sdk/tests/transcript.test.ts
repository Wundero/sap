import { expect, test } from "bun:test";
import { LiveRecordingController } from "../src/live";
import type { RecordingsClient } from "../src/recordings";
import {
  applyCorrection,
  type CorrectionEvent,
  type ModelProvenance,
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

function correction(span: CorrectionEvent["spans"][number], windowId = "win-1"): CorrectionEvent {
  return {
    window_id: windowId,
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

test("applyCorrection keeps mixed insert and replace spans aligned", () => {
  const base: Transcript = {
    status: "provisional",
    language: "en",
    utterances: [
      {
        id: "u1",
        start_ms: 0,
        end_ms: 900,
        text: "hello world",
        words: [
          { id: "w1", start_ms: 0, end_ms: 400, text: "hello", confidence: 0.8 },
          { id: "w2", start_ms: 400, end_ms: 900, text: "world", confidence: 0.8 },
        ],
      },
    ],
  };
  const updated = applyCorrection(base, {
    window_id: "win-mixed",
    spans: [
      {
        utterance_id: "u1",
        from_word_index: 1,
        to_word_index: 1,
        from_ms: 400,
        to_ms: 400,
        text: "big",
        kind: "insert",
      },
      {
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
      },
    ],
  });
  expect(updated.utterances[0].text).toBe("hello big earth");
  expect(updated.utterances[0].words?.map((word) => word.text)).toEqual([
    "hello",
    "big",
    "earth",
  ]);
});

test("applyCorrection keeps delete and insert before later spans aligned", () => {
  const base: Transcript = {
    status: "provisional",
    utterances: [
      {
        id: "u1",
        start_ms: 0,
        end_ms: 1000,
        text: "one two three",
        words: [
          { id: "w1", start_ms: 0, end_ms: 300, text: "one" },
          { id: "w2", start_ms: 300, end_ms: 600, text: "two" },
          { id: "w3", start_ms: 600, end_ms: 1000, text: "three" },
        ],
      },
    ],
  };
  const updated = applyCorrection(base, {
    window_id: "win-mixed-2",
    spans: [
      {
        utterance_id: "u1",
        from_word_index: 1,
        to_word_index: 1,
        text: "and",
        kind: "insert",
      },
      {
        utterance_id: "u1",
        from_word_id: "w1",
        to_word_id: "w1",
        from_word_index: 0,
        to_word_index: 1,
        old_text: "one",
        text: "",
        kind: "delete",
      },
      {
        utterance_id: "u1",
        from_word_id: "w3",
        to_word_id: "w3",
        from_word_index: 2,
        to_word_index: 3,
        old_text: "three",
        text: "four",
        kind: "replace",
      },
    ],
  });
  expect(updated.utterances[0].text).toBe("and two four");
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

test("LiveRecordingController retains corrections across later provisional transcripts", () => {
  const controller = new LiveRecordingController({} as unknown as RecordingsClient);
  const dispatch = (event: Record<string, unknown>) =>
    (controller as unknown as { onServerEvent(event: Record<string, unknown>): void }).onServerEvent(
      event,
    );
  const correctionEvent = correction({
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
  });
  dispatch({ type: "transcript", transcript: transcript() });
  dispatch({ type: "correction", ...correctionEvent });
  expect(controller.getTranscript()?.utterances[0].text).toBe("hello world");
  // The server publishes the full uncorrected provisional transcript again.
  dispatch({ type: "transcript", transcript: transcript() });
  expect(controller.getTranscript()?.utterances[0].text).toBe("hello world");
  // Replayed duplicates are ignored.
  dispatch({ type: "correction", ...correctionEvent });
  expect(controller.getTranscript()?.utterances[0].text).toBe("hello world");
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
    data: correction(
      {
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
      },
      "win-2",
    ),
  });
  expect(controller.getTranscript()?.utterances[0].text).toBe("hello earth");
  // A final transcript supersedes later corrections.
  dispatch({ type: "event", id: 8, event_type: "transcript", data: { transcript: transcript("final") } });
  dispatch({
    type: "correction",
    ...correction(
      {
        utterance_id: "u1",
        from_word_index: 0,
        to_word_index: 1,
        text: "ignored",
        kind: "replace",
      },
      "win-3",
    ),
  });
  expect(controller.getTranscript()?.utterances[0].text).toBe("helo world");
});
test("language metadata is preserved through rolling corrections", () => {
  const base: Transcript = {
    ...transcript(),
    language: "fr",
    languages: ["fr", "en"],
    utterances: [
      {
        ...transcript().utterances[0],
        language: "en",
        language_confidence: 0.9,
        language_source: "detected",
      },
    ],
  };
  const updated = applyCorrection(
    base,
    correction({
      utterance_id: "u1",
      from_word_index: 0,
      to_word_index: 1,
      text: "hello",
      kind: "replace",
    }),
  );
  expect(updated.language).toBe("fr");
  expect(updated.languages).toEqual(["fr", "en"]);
  expect(updated.utterances[0]?.language).toBe("en");
  expect(updated.utterances[0]?.language_confidence).toBe(0.9);
  expect(updated.utterances[0]?.language_source).toBe("detected");
});
test("alignment provenance is part of transcript types", () => {
  const provenance: ModelProvenance = {
    model: "aligner",
    version: "1",
    purpose: "alignment",
    status: "failed",
    error: "forced alignment failed for 1 utterances",
    manifest_id: "aligner-manifest",
  };
  expect(provenance.purpose).toBe("alignment");
});

