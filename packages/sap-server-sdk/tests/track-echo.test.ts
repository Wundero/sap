import { describe, expect, test } from "bun:test";

import { createSapClient } from "../src/index";

function json(status: number, body: unknown = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

const relationships = [
  {
    local: { stream_id: 0, channel_index: 0 },
    remote: { stream_id: 0, channel_index: 1 },
  },
];

describe("track relationships and echo review", () => {
  test("sends declared track relationships on recording and session creation", async () => {
    const bodies: Array<{ url: string; body: unknown }> = [];
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch: async (input, init) => {
        bodies.push({ url: String(input), body: JSON.parse(String(init?.body)) });
        if (String(input).endsWith("/v1/recordings")) {
          return json(200, { id: "rec-1", track_relationships: relationships });
        }
        return json(200, { id: "session-1", recording_id: "rec-1" });
      },
    });
    await client.recordings.create({
      source: "upload",
      expected_size_bytes: 4,
      track_relationships: relationships,
    });
    await client.sessions.create({ track_relationships: relationships });
    expect(bodies).toEqual([
      {
        url: "https://sap.example.com/v1/recordings",
        body: {
          source: "upload",
          expected_size_bytes: 4,
          track_relationships: relationships,
        },
      },
      {
        url: "https://sap.example.com/v1/sessions",
        body: { track_relationships: relationships },
      },
    ]);
  });

  test("requests echo review with include_echo on transcripts and revisions", async () => {
    const urls: string[] = [];
    const client = createSapClient({
      baseUrl: "https://sap.example.com/",
      credential: "sapk_test",
      fetch: async (input) => {
        const url = String(input);
        urls.push(url);
        if (url.includes("/revisions")) return json(200, { revisions: [] });
        return json(200, {
          recording_id: "rec-1",
          status: "ready",
          parts: [],
          provisional: null,
          drafts: [],
        });
      },
    });
    await client.recordings.transcript("rec-1", { includeEcho: true });
    await client.recordings.revisions("rec-1", { includeEcho: true });
    await client.sessions.transcript("session-1", { includeEcho: true });
    expect(urls).toEqual([
      "https://sap.example.com/v1/recordings/rec-1/transcript?include_echo=true",
      "https://sap.example.com/v1/recordings/rec-1/transcript/revisions?include_echo=true",
      "https://sap.example.com/v1/sessions/session-1/transcript?include_echo=true",
    ]);
  });

  test("keeps existing transcript calls unchanged without options", async () => {
    const urls: string[] = [];
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch: async (input) => {
        const url = String(input);
        urls.push(url);
        return json(200, {});
      },
    });
    await client.recordings.transcript("rec-1");
    await client.sessions.transcript("session-1");
    expect(urls).toEqual([
      "https://sap.example.com/v1/recordings/rec-1/transcript",
      "https://sap.example.com/v1/sessions/session-1/transcript",
    ]);
  });
});
