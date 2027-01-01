import type {
  VoiceMetrics,
  VoiceMode,
  VoiceSessionState,
} from "@sam-audio/client-sdk";

export type VoiceSource = "local" | "server";

export const VOICE_MODES: readonly {
  id: VoiceMode;
  label: string;
  hint: string;
}[] = [
  {
    id: "push-to-talk",
    label: "Push to talk",
    hint: "Hold to talk; release sends the full pass.",
  },
  {
    id: "conversation",
    label: "Conversation",
    hint: "Speech starts a turn; silence ends it.",
  },
  {
    id: "always-on",
    label: "Always on",
    hint: "Listen continuously; optional wake phrase gating.",
  },
];

export const VOICE_SOURCES: readonly {
  id: VoiceSource;
  label: string;
  hint: string;
}[] = [
  {
    id: "local",
    label: "On-device",
    hint: "Local tinyasr; no SAP server needed.",
  },
  {
    id: "server",
    label: "SAP server",
    hint: "Upload full utterances to sap-server.",
  },
];

export const DEFAULT_WAKE_PHRASE = "hey sap";
export const DEFAULT_WAKE_QUIET_MS = "15000";

export interface VoiceLabInput {
  mode: VoiceMode;
  source: VoiceSource;
  wakePhrase: string;
  wakeQuietMs: string;
  replyAloud: boolean;
}

export interface VoiceLabSettings {
  mode: VoiceMode;
  source: VoiceSource;
  wakePhrase: string;
  wakeQuietMs: number;
  replyAloud: boolean;
}

export type VoiceLabValidation =
  | { ok: true; value: VoiceLabSettings }
  | { ok: false; errors: Record<string, string> };

/**
 * Validate demo voice settings. Wake-gated always-on with a server transcriber
 * needs the local wake detector so pre-wake audio never leaves the device.
 */
export function validateVoiceLabSettings(
  input: VoiceLabInput,
  options: { serverAvailable: boolean },
): VoiceLabValidation {
  const errors: Record<string, string> = {};
  const wakePhrase = input.wakePhrase.trim();
  if (wakePhrase.length > 120) {
    errors.wakePhrase = "Wake phrase must be 120 characters or fewer.";
  }
  if (input.source === "server" && !options.serverAvailable) {
    errors.source = "SAP server configuration is not available.";
  }
  const quietText = input.wakeQuietMs.trim();
  const wakeQuietMs = quietText === "" ? Number.NaN : Number(quietText);
  if (
    !Number.isFinite(wakeQuietMs) ||
    wakeQuietMs < 0 ||
    wakeQuietMs > 3_600_000
  ) {
    errors.wakeQuietMs = "Quiet period must be 0–3600000 ms (0 disables).";
  }
  if (Object.keys(errors).length > 0) return { ok: false, errors };
  return {
    ok: true,
    value: {
      mode: input.mode,
      source: input.source,
      wakePhrase,
      wakeQuietMs,
      replyAloud: input.replyAloud,
    },
  };
}

export function needsLocalWakeDetector(settings: VoiceLabSettings): boolean {
  return settings.source === "server" && settings.wakePhrase.length > 0;
}

export function voiceMicrophoneLabel(state: VoiceSessionState): string {
  if (state.muted || state.state === "muted") return "Microphone muted";
  if (state.listening) return "Microphone on";
  if (state.state === "error") return "Microphone unavailable";
  return "Microphone off";
}

export function voiceWakeLabel(state: VoiceSessionState): string {
  if (state.mode !== "always-on" || !state.listening) return "Wake gating inactive";
  if (state.wake.phrase === null) return "Always listening (no wake phrase)";
  if (state.wake.waiting) return `Waiting for “${state.wake.phrase}”`;
  if (state.wake.awake) return `Awake after “${state.wake.phrase}”`;
  return "Wake gating inactive";
}

export function voiceMetricRows(
  metrics: VoiceMetrics,
): Array<{ label: string; value: string }> {
  const ms = (value: number | null) => (value === null ? "—" : `${value} ms`);
  return [
    { label: "Wake attempts", value: String(metrics.wakeAttempts) },
    { label: "Wake detections", value: String(metrics.wakeDetections) },
    { label: "False accepts", value: String(metrics.wakeFalseAccepts) },
    { label: "Misses", value: String(metrics.wakeMisses) },
    { label: "Turns", value: String(metrics.turnCount) },
    { label: "Barge-ins", value: String(metrics.bargeInCount) },
    { label: "Last turn latency", value: ms(metrics.lastTurnLatencyMs) },
    { label: "Barge pause latency", value: ms(metrics.lastBargeInPauseLatencyMs) },
    {
      label: "Barge confirm latency",
      value: ms(metrics.lastBargeInConfirmLatencyMs),
    },
    { label: "Wake detect latency", value: ms(metrics.lastWakeDetectionLatencyMs) },
    { label: "Pending timers", value: String(metrics.pendingTimers) },
    {
      label: "Active transcriptions",
      value: String(metrics.activeTranscriptions),
    },
    {
      label: "Buffered audio",
      value: `${metrics.bufferedAudioSamples} samples`,
    },
    { label: "Recent speech entries", value: String(metrics.recentSpeechEntries) },
    { label: "Listeners", value: String(metrics.listenerCount) },
    { label: "Microphone active", value: String(metrics.microphoneActive) },
    { label: "Active tracks", value: String(metrics.activeTrackCount) },
    { label: "Heard text", value: metrics.heardText || "—" },
    { label: "Spoken text", value: metrics.spokenText || "—" },
  ];
}
