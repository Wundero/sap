import { describe, expect, test } from "bun:test";
import type { VoiceMetrics, VoiceSessionState } from "@sam-audio/client-sdk";
import {
  needsLocalWakeDetector,
  validateVoiceLabSettings,
  voiceMetricRows,
  voiceMicrophoneLabel,
  voiceWakeLabel,
  type VoiceLabInput,
} from "./voice";

const baseInput: VoiceLabInput = {
  mode: "always-on",
  source: "local",
  wakePhrase: "  hey sap  ",
  wakeQuietMs: "15000",
  replyAloud: false,
};

describe("voice lab settings", () => {
  test("normalizes trim and accepts local-only operation", () => {
    const result = validateVoiceLabSettings(baseInput, { serverAvailable: false });
    expect(result).toEqual({
      ok: true,
      value: {
        mode: "always-on",
        source: "local",
        wakePhrase: "hey sap",
        wakeQuietMs: 15000,
        replyAloud: false,
      },
    });
    if (result.ok) expect(needsLocalWakeDetector(result.value)).toBe(false);
  });

  test("requires a local wake detector only for server wake gating", () => {
    const server = validateVoiceLabSettings(
      { ...baseInput, source: "server", wakePhrase: "hey sap" },
      { serverAvailable: true },
    );
    expect(server.ok).toBe(true);
    if (server.ok) expect(needsLocalWakeDetector(server.value)).toBe(true);
    const noWake = validateVoiceLabSettings(
      { ...baseInput, source: "server", wakePhrase: "   " },
      { serverAvailable: true },
    );
    expect(noWake.ok).toBe(true);
    if (noWake.ok) expect(needsLocalWakeDetector(noWake.value)).toBe(false);
  });

  test("reports invalid quiet period, long phrase, and unavailable server", () => {
    const result = validateVoiceLabSettings(
      {
        ...baseInput,
        source: "server",
        wakePhrase: "x".repeat(121),
        wakeQuietMs: "-1",
      },
      { serverAvailable: false },
    );
    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(Object.keys(result.errors).sort()).toEqual([
        "quiet",
        "source",
        "wakePhrase",
      ].map((key) => (key === "quiet" ? "wakeQuietMs" : key)).sort());
    }
    expect(
      validateVoiceLabSettings({ ...baseInput, wakeQuietMs: "0" }, { serverAvailable: false }).ok,
    ).toBe(true);
  });
});

test("voice status and metric formatting exposes microphone, wake, and cleanup state", () => {
  const state = {
    state: "listening",
    mode: "always-on",
    muted: false,
    listening: true,
    wake: { waiting: true, awake: false, phrase: "hey sap" },
    transcript: "",
    error: null,
    heardText: "",
    spokenText: "",
  } satisfies VoiceSessionState;
  expect(voiceMicrophoneLabel(state)).toBe("Microphone on");
  expect(voiceMicrophoneLabel({ ...state, state: "muted", muted: true, listening: false })).toBe(
    "Microphone muted",
  );
  expect(voiceMicrophoneLabel({ ...state, state: "idle", listening: false })).toBe(
    "Microphone off",
  );
  expect(voiceWakeLabel(state)).toBe("Waiting for “hey sap”");
  expect(voiceWakeLabel({ ...state, wake: { waiting: false, awake: true, phrase: "hey sap" } })).toBe(
    "Awake after “hey sap”",
  );
  expect(voiceWakeLabel({ ...state, wake: { waiting: false, awake: true, phrase: null } })).toBe(
    "Always listening (no wake phrase)",
  );

  const metrics: VoiceMetrics = {
    wakeAttempts: 4,
    wakeDetections: 2,
    wakeFalseAccepts: 1,
    wakeMisses: 1,
    turnCount: 3,
    bargeInCount: 1,
    transcriptEvents: 2,
    transcriberCalls: 3,
    wakeDetectorCalls: 4,
    lastWakeDetectionLatencyMs: 12,
    lastTurnLatencyMs: 34,
    lastBargeInPauseLatencyMs: null,
    lastBargeInConfirmLatencyMs: 56,
    pendingTimers: 0,
    activeTranscriptions: 0,
    bufferedAudioSamples: 1600,
    recentSpeechEntries: 1,
    listenerCount: 0,
    mediaDeviceListenerCount: 0,
    microphoneActive: false,
    activeTrackCount: 0,
    heardText: "hello",
    spokenText: "hello there",
  };
  const rows = Object.fromEntries(voiceMetricRows(metrics).map((row) => [row.label, row.value]));
  expect(rows["Wake attempts"]).toBe("4");
  expect(rows["False accepts"]).toBe("1");
  expect(rows["Pending timers"]).toBe("0");
  expect(rows["Barge pause latency"]).toBe("—");
  expect(rows["Last turn latency"]).toBe("34 ms");
  expect(rows["Buffered audio"]).toBe("1600 samples");
  expect(rows["Heard text"]).toBe("hello");
});
