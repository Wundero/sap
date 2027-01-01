import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { RecordingsClient, SdkTransport } from "@sam-audio/client-sdk";
import { SapClientProvider, useLocalTranscriber, useRecordings } from "../src/index";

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
