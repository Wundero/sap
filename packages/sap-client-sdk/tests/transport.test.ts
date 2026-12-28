import { expect, test } from "bun:test";
import { AsyncJobsClient, SpeakersClient } from "../src/clients";
import { SdkTransport } from "../src/transport";

function headerEntries(headers: HeadersInit | undefined): Array<[string, string]> {
  return [...new Headers(headers).entries()];
}

test("binary client uploads replace default content type instead of duplicating it", async () => {
  const calls: Array<{ headers: Array<[string, string]> }> = [];
  const fakeFetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    calls.push({ headers: headerEntries(init?.headers) });
    return new Response(JSON.stringify({ id: "a1", size_bytes: 4 }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const transport = new SdkTransport({ baseUrl: "https://sap.test", fetch: fakeFetch });
  const jobs = new AsyncJobsClient(transport);
  await jobs.uploadAudio(new Blob([new Uint8Array(4)], { type: "audio/wav" }));
  await jobs.uploadAudio(new Uint8Array(4), { mediaType: "audio/webm" });
  expect(calls[0]?.headers.filter(([key]) => key === "content-type")).toEqual([
    ["content-type", "audio/wav"],
  ]);
  expect(calls[1]?.headers.filter(([key]) => key === "content-type")).toEqual([
    ["content-type", "audio/webm"],
  ]);

  const speakers = new SpeakersClient(transport);
  await speakers.addSample("speaker-1", new Uint8Array(4), { contentType: "audio/wav" });
  expect(calls[2]?.headers.filter(([key]) => key === "content-type")).toEqual([
    ["content-type", "audio/wav"],
  ]);
});

test("speaker creation sends candidate names", async () => {
  const bodies: string[] = [];
  const fakeFetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    bodies.push(String(init?.body));
    return new Response(JSON.stringify({ id: "s1", external_id: "alice" }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const transport = new SdkTransport({ baseUrl: "https://sap.test", fetch: fakeFetch });
  const speakers = new SpeakersClient(transport);
  await speakers.create("alice", "Alice", ["Dr. Alice Smith", "Alice Smith"]);
  expect(JSON.parse(bodies[0] ?? "{}")).toEqual({
    external_id: "alice",
    display_name: "Alice",
    candidate_names: ["Dr. Alice Smith", "Alice Smith"],
  });
});

test("transport retries with the token returned by refresh", async () => {
  const auths: Array<string | null> = [];
  const fakeFetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    const headers = new Headers(init?.headers);
    auths.push(headers.get("authorization"));
    if (auths.length === 1) {
      return new Response(JSON.stringify({ error: "expired" }), { status: 401 });
    }
    return new Response(JSON.stringify({ ok: true }), {
      status: 200,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const transport = new SdkTransport({
    baseUrl: "https://sap.test",
    fetch: fakeFetch,
    credentials: {
      getAccessToken: () => "old-token",
      refresh: async () => "new-token",
    },
  });
  const result = await transport.json<{ ok: boolean }>("/v1/test");
  expect(result.ok).toBe(true);
  expect(auths).toEqual(["Bearer old-token", "Bearer new-token"]);
});
