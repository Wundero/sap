import { expect, test } from "bun:test";

import { MemoryStore } from "../src/opfs-store";
import { RecordingsClient } from "../src/recordings";
import { SdkTransport } from "../src/transport";

const relationships = [
  {
    local: { stream_id: 0, channel_index: 0 },
    remote: { stream_id: 0, channel_index: 1 },
  },
];

test("create and upload send caller-declared track relationships", async () => {
  const bodies: unknown[] = [];
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    if (String(input).endsWith("/v1/recordings") && init?.method === "POST") {
      bodies.push(JSON.parse(String(init.body)));
      return new Response(
        JSON.stringify({ id: "r1", event_cursor: 0, track_relationships: relationships }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    }
    return new Response(JSON.stringify({ id: "r1", event_cursor: 0 }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const client = new RecordingsClient(
    new SdkTransport({ baseUrl: "https://sap.test", fetch: fakeFetch }),
  );
  const created = await client.create({
    source: "live",
    track_relationships: relationships,
  });
  expect(created.track_relationships).toEqual(relationships);
  expect(bodies[0]).toMatchObject({ track_relationships: relationships });

  const uploadRequests: unknown[] = [];
  client.create = async (request) => {
    uploadRequests.push(request);
    return { id: "r2", event_cursor: 0 } as never;
  };
  client.createUploader = () =>
    ({
      start: async () => undefined,
      finalize: async () => undefined,
      dispose: () => undefined,
    }) as never;
  client.get = async () => ({ id: "r2", event_cursor: 0 }) as never;
  await client.uploadRecording({
    source: new Uint8Array(4).fill(1),
    trackRelationships: relationships,
    chunkSizeBytes: 1024,
    storage: new MemoryStore(),
    destination: "local",
  });
  expect(uploadRequests[0]).toMatchObject({ track_relationships: relationships });
});

test("transcript review forwards include_echo and keeps default calls unchanged", async () => {
  const urls: string[] = [];
  const client = new RecordingsClient(
    new SdkTransport({
      baseUrl: "https://sap.test",
      fetch: async (input) => {
        urls.push(String(input));
        return new Response(JSON.stringify({ parts: [] }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        });
      },
    }),
  );
  await client.transcript("r1");
  await client.transcript("r1", { includeEcho: true });
  expect(urls).toEqual([
    "https://sap.test/v1/recordings/r1/transcript",
    "https://sap.test/v1/recordings/r1/transcript?include_echo=true",
  ]);
});

test("live recording creation forwards declared track relationships", async () => {
  const { LiveRecordingController } = await import("../src/live");
  const bodies: unknown[] = [];
  const client = {
    create: async (body: unknown) => {
      bodies.push(body);
      throw new Error("stop after create");
    },
  } as unknown as RecordingsClient;
  const controller = new LiveRecordingController(client, {
    trackRelationships: relationships,
  });
  await expect(controller.start()).rejects.toThrow("stop after create");
  expect(bodies[0]).toMatchObject({ track_relationships: relationships });
});
