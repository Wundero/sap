import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import {
  RecordingsClient,
  SdkTransport,
  type VoiceTranscriber,
} from "@sam-audio/client-sdk";
import {
  SapClientProvider,
  useLocalTranscriber,
  useRecordings,
  useVoiceSession,
  useVoiceTranscript,
} from "../src/index";

function Probe() {
  const { items } = useRecordings({ autoLoad: false });
  return <span>{items.length}</span>;
}

test("react provider exposes the shared recordings client", () => {
  const client = new RecordingsClient(
    new SdkTransport({
      baseUrl: "https://sap.test",
      fetch: (async () => new Response("{}")) as unknown as typeof fetch,
    }),
  );
  const html = renderToStaticMarkup(
    <SapClientProvider client={client}>
      <Probe />
    </SapClientProvider>,
  );
  expect(html).toBe("<span>0</span>");
});

function LocalProbe() {
  const { loading, transcriber, error, progress } = useLocalTranscriber({
    autoCreate: false,
    language: "en",
  });
  return (
    <span>
      {String(loading)}|{transcriber === null ? "none" : "ready"}|
      {error ?? "ok"}|{progress === null ? "idle" : "downloading"}
    </span>
  );
}

test("react local transcriber hook exposes an idle client-only transcriber state", () => {
  const html = renderToStaticMarkup(<LocalProbe />);
  expect(html).toBe("<span>false|none|ok|idle</span>");
});

const localVoiceTranscriber: VoiceTranscriber = {
  local: true,
  async transcribe() {
    return { text: "unused" };
  },
};

function VoiceProbe({ mode, wakePhrase }: { mode: "conversation" | "always-on"; wakePhrase?: string }) {
  const voice = useVoiceSession({
    mode,
    transcriber: localVoiceTranscriber,
    ...(wakePhrase === undefined ? {} : { wakePhrase }),
  });
  const transcript = useVoiceTranscript(voice.session);
  return (
    <span>
      {voice.state.state}|{String(voice.listening)}|{String(voice.wake.waiting)}|
      {String(voice.wake.awake)}|{voice.wake.phrase ?? "none"}|
      {voice.transcript?.text || transcript.text || "empty"}
    </span>
  );
}

test("react voice hooks render SSR-safe initial state for conversation and always-on", () => {
  const conversation = renderToStaticMarkup(<VoiceProbe mode="conversation" />);
  expect(conversation).toBe("<span>idle|false|false|false|none|empty</span>");
  const alwaysOn = renderToStaticMarkup(
    <VoiceProbe mode="always-on" wakePhrase="hey sap" />,
  );
  expect(alwaysOn).toBe("<span>idle|false|false|false|hey sap|empty</span>");
});
