import { expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { RecordingsClient, SdkTransport } from "@sam-audio/client-sdk";
import { SapClientProvider, useRecordings } from "../src/index";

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
