import { useEffect, useRef, useState } from "react";
import { createRoot } from "react-dom/client";
import { RecordingsClient, SdkTransport } from "@sam-audio/client-sdk";
import { LocalModelRegistry } from "@sam-audio/client-sdk/local";
import {
  SapClientProvider,
  useLocalTranscriber,
  useLocalTranscription,
  useRecording,
  useVoiceSession,
} from "../../src/index";

function RecordingView({ id }: { id: string }) {
  const { snapshot } = useRecording(id);
  const text =
    (snapshot?.parts[0]?.transcript as { utterances?: Array<{ text?: string }> } | null | undefined)
      ?.utterances?.[0]?.text ?? "";
  return (
    <div>
      <span id="status">{snapshot?.status ?? ""}</span>
      <span id="text">{text}</span>
    </div>
  );
}

function App({ client }: { client: RecordingsClient }) {
  const [id, setId] = useState<string | null>(null);
  useEffect(() => {
    void client
      .create({ source: "upload", expected_size_bytes: 4 })
      .then((recording) => {
        (window as unknown as Record<string, unknown>).__recordingId = recording.id;
        setId(recording.id);
      });
  }, [client]);
  return (
    <SapClientProvider client={client}>
      {id === null ? <span id="status">creating</span> : <RecordingView id={id} />}
    </SapClientProvider>
  );
}

const localProvider = {
  async *transcribe() {
    yield { text: "local", startMs: 0, endMs: 1 };
  },
  close() {
    const target = window as unknown as Record<string, unknown>;
    target.__localCloses = Number(target.__localCloses ?? 0) + 1;
  },
};

function LocalProbe() {
  const [tick, setTick] = useState(0);
  const sessions = useRef(new Set<object>());
  const { session } = useLocalTranscription(
    { language: "en", provider: localProvider },
    () => {
      const target = window as unknown as Record<string, unknown>;
      target.__localDraftCalls = Number(target.__localDraftCalls ?? 0) + 1;
    },
  );
  sessions.current.add(session);
  const target = window as unknown as Record<string, unknown>;
  target.__localSessionCount = sessions.current.size;
  target.__localRenderCount = Number(target.__localRenderCount ?? 0) + 1;
  useEffect(() => {
    target.__localSession = session;
    const timer = setInterval(() => setTick((value) => value + 1), 10);
    return () => clearInterval(timer);
  }, [session, target]);
  return <span id="local">{tick}</span>;
}

function LocalHost() {
  const [show, setShow] = useState(true);
  useEffect(() => {
    const target = window as unknown as Record<string, unknown>;
    target.__unmountLocal = () => setShow(false);
  }, []);
  return show ? <LocalProbe /> : <span id="local">gone</span>;
}

const hookRegistry = new LocalModelRegistry([
  {
    id: "hook-local-model",
    name: "Hook Local Model",
    languages: ["en"],
    detectsLanguage: false,
    license: "MIT",
    capabilities: { fast: true, streaming: true },
    load: async () => {
      const target = window as unknown as Record<string, unknown>;
      return {
        async *transcribe() {
          yield {
            text: "hook text",
            startMs: 0,
            endMs: 100,
            final: true,
            words: [{ text: "hook text", startMs: 0, endMs: 100 }],
            language: "en",
          };
        },
        close() {
          target.__hookCloses = Number(target.__hookCloses ?? 0) + 1;
        },
      };
    },
  },
]);

function HookProbe() {
  const hook = useLocalTranscriber({
    registry: hookRegistry,
    language: "en",
  });
  const target = window as unknown as Record<string, unknown>;
  target.__localTranscriberHook = hook;
  return <span id="hook-status">{hook.loading ? "loading" : hook.error ?? "ready"}</span>;
}

function HookHost() {
  const [show, setShow] = useState(true);
  useEffect(() => {
    (window as unknown as Record<string, unknown>).__unmountHook = () => setShow(false);
  }, []);
  return show ? <HookProbe /> : <span id="hook-status">gone</span>;
}

let voiceOnFrame: ((frame: any) => void) | null = null;
const voiceCapture = {
  async start() {},
  async stop() {},
  async pause() {},
  async resume() {},
  emit(samples: Float32Array) {
    voiceOnFrame?.({
      samples,
      sampleRate: 16_000,
      startMs: 0,
      endMs: Math.round((samples.length / 16_000) * 1000),
      streamId: 0,
      channelIndex: 0,
    });
  },
};

const voiceDetector = {
  local: true,
  async transcribe() {
    return { text: "hey sap" };
  },
  async close() {},
};

const voiceTranscriber = {
  local: true,
  async transcribe() {
    const target = window as unknown as Record<string, unknown>;
    target.__voiceTurnCalls = Number(target.__voiceTurnCalls ?? 0) + 1;
    return { text: "hook voice turn" };
  },
  async close() {
    const target = window as unknown as Record<string, unknown>;
    target.__voiceTranscriberCloses = Number(target.__voiceTranscriberCloses ?? 0) + 1;
  },
};

function VoiceProbe() {
  const voice = useVoiceSession({
    mode: "always-on",
    transcriber: voiceTranscriber,
    wakeDetector: voiceDetector,
    wakePhrase: "hey sap",
    wakeQuietMs: 250,
    preRollMs: 50,
    speechStartMs: 20,
    silenceMs: 50,
    mediaDevices: navigator.mediaDevices,
    createCapture: (_stream: MediaStream, onFrame: (frame: any) => void) => {
      voiceOnFrame = onFrame;
      return voiceCapture as any;
    },
  });
  const target = window as unknown as Record<string, unknown>;
  target.__voiceHook = voice;
  target.__emitVoice = (value: number, ms: number) => {
    voiceCapture.emit(new Float32Array(Math.round(ms * 16)).fill(value));
  };
  return <span id="voice-state">{voice.state.state}</span>;
}

function VoiceHost() {
  const [show, setShow] = useState(true);
  useEffect(() => {
    (window as unknown as Record<string, unknown>).__unmountVoice = () => setShow(false);
  }, []);
  return show ? <VoiceProbe /> : <span id="voice-state">gone</span>;
}

const client = new RecordingsClient(
  new SdkTransport({ baseUrl: window.location.origin }),
);
const root = createRoot(document.getElementById("root")!);
root.render(
  <SapClientProvider client={client}>
    <App client={client} />
    <LocalHost />
    <HookHost />
    <VoiceHost />
  </SapClientProvider>,
);
