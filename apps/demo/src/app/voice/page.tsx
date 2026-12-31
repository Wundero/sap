import { VoiceLab } from "@/components/voice-lab";

export default function VoicePage() {
  return (
    <div className="space-y-6">
      <div className="max-w-3xl">
        <p className="text-xs font-medium uppercase tracking-[0.18em] text-muted-foreground">
          Voice session lab
        </p>
        <h1 className="mt-1.5 text-2xl font-semibold tracking-tight sm:text-3xl">
          Push-to-talk, conversation and always-on.
        </h1>
        <p className="mt-2 text-sm text-muted-foreground">
          Exercise all three modes end to end with on-device transcription (no
          SAP server required) or a configured sap-server, switch modes without
          another microphone prompt, and inspect wake gating, transcripts,
          turns, interruptions and resource counters.
        </p>
      </div>
      <VoiceLab />
    </div>
  );
}
