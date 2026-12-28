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

test("create clients return the Created* responses from the API", async () => {
  const requests: Array<{ url: string; method?: string; body?: string }> = [];
  const speaker = {
    id: "11111111-1111-4111-8111-111111111111",
    external_id: "ext-1",
    grant: {
      id: "22222222-2222-4222-8222-222222222222",
      token: "sapg_secret",
      user_ref: "user-1",
    },
  };
  const job = {
    id: "33333333-3333-4333-8333-333333333333",
    queue: "default",
    priority: 5,
  };
  const fakeFetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = String(input);
    requests.push({
      url,
      method: init?.method,
      body: typeof init?.body === "string" ? init.body : undefined,
    });
    const body = url.endsWith("/v1/speakers") ? speaker : job;
    return new Response(JSON.stringify(body), {
      status: 201,
      headers: { "Content-Type": "application/json" },
    });
  }) as typeof fetch;
  const transport = new SdkTransport({ baseUrl: "https://sap.test", fetch: fakeFetch });

  const createdSpeaker = await new SpeakersClient(transport).create("ext-1", "Alice");
  expect(createdSpeaker).toEqual(speaker);
  expect(createdSpeaker.grant?.token).toBe("sapg_secret");

  const createdJob = await new AsyncJobsClient(transport).createJob(job.id, { language: "en" });
  expect(createdJob).toEqual(job);
  expect(createdJob.queue).toBe("default");
  expect(createdJob.priority).toBe(5);
  expect(requests).toEqual([
    {
      url: "https://sap.test/v1/speakers",
      method: "POST",
      body: JSON.stringify({ external_id: "ext-1", display_name: "Alice" }),
    },
    {
      url: "https://sap.test/v1/jobs",
      method: "POST",
      body: JSON.stringify({ audio_id: job.id, policy: { language: "en" } }),
    },
  ]);
});
