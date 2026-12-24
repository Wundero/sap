import { useEffect, useMemo, useState } from "react";
import { createRoot } from "react-dom/client";
import { RecordingsClient, SdkTransport } from "@sap/client-sdk";
import { SapClientProvider, useRecording } from "../../src/index";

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

const client = new RecordingsClient(
  new SdkTransport({ baseUrl: window.location.origin }),
);
const root = createRoot(document.getElementById("root")!);
root.render(<App client={client} />);
