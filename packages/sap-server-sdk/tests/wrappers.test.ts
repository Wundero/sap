import { describe, expect, test } from "bun:test";

import { createSapClient } from "../src/index";

function json(status: number, body: unknown = {}): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

interface Captured {
  url: string;
  method: string;
  headers: Headers;
  body: unknown;
}

function capture(responder: (request: Captured) => Response | Promise<Response>) {
  const requests: Captured[] = [];
  const fetch = async (input: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
    const request: Captured = {
      url: String(input),
      method: init?.method ?? "GET",
      headers: new Headers(init?.headers),
      body: init?.body,
    };
    requests.push(request);
    return responder(request);
  };
  return { fetch, requests };
}

describe("remaining public wrappers", () => {
  test("manages email contacts, preferences, panel messages, and unsubscribe", async () => {
    const { fetch, requests } = capture((request) => {
      if (request.url.endsWith("/v1/contacts") && request.method === "GET") {
        return json(200, { items: [] });
      }
      if (request.url.endsWith("/v1/contacts") && request.method === "POST") {
        return json(201, {
          id: "contact-1",
          purpose: "billing",
          address: "billing@example.test",
          verified: false,
          verified_at: null,
          created_at: "2026-12-31T00:00:00Z",
          updated_at: "2026-12-31T00:00:00Z",
        });
      }
      if (request.url.includes("/preferences")) {
        return json(200, {
          contact_id: "contact-1",
          address: "billing@example.test",
          budget_alert: false,
          credential_created: true,
          credential_expiring: true,
        });
      }
      if (request.url.endsWith("/verify")) {
        return json(202, { accepted: true, expires_in_seconds: 3600 });
      }
      if (request.url.endsWith("/v1/email/messages")) {
        return json(202, { accepted: true, expires_in_seconds: null });
      }
      if (request.url.endsWith("/verifications/confirm")) {
        return json(200, {
          verified: true,
          purpose: "contact",
          tenant_id: "tenant-1",
          contact_id: "contact-1",
        });
      }
      if (request.url.endsWith("/unsubscribe")) {
        return json(200, { unsubscribed: true });
      }
      return new Response(null, { status: 204 });
    });
    const client = createSapClient({
      baseUrl: "https://sap.example.com/",
      credential: "sapk_test",
      fetch,
    });

    const created = await client.contacts.create({
      purpose: "billing",
      address: "billing@example.test",
    });
    expect(created.id).toBe("contact-1");
    expect((await client.contacts.list()).items).toEqual([]);
    expect(
      (await client.contacts.resendVerification("contact-1")).expires_in_seconds,
    ).toBe(3600);
    expect(
      (await client.contacts.updatePreferences("contact-1", { budget_alert: false }))
        .budget_alert,
    ).toBe(false);
    expect(
      (await client.email.sendMessage({
        message_type: "team_invite",
        recipient: "invitee@example.test",
        token: "invite-token",
      })).accepted,
    ).toBe(true);
    expect((await client.email.confirmVerification("verify-token")).verified).toBe(true);
    expect((await client.email.unsubscribe("unsubscribe-token")).unsubscribed).toBe(true);
    await client.contacts.delete("contact-1");
    expect(requests.map((request) => `${request.method} ${new URL(request.url).pathname}`)).toEqual([
      "POST /v1/contacts",
      "GET /v1/contacts",
      "POST /v1/contacts/contact-1/verify",
      "PUT /v1/contacts/contact-1/preferences",
      "POST /v1/email/messages",
      "POST /v1/email/verifications/confirm",
      "POST /v1/email/unsubscribe",
      "DELETE /v1/contacts/contact-1",
    ]);
  });

  test("manages budget alert settings, active state, and history", async () => {
    const { fetch, requests } = capture((request) => {
      if (request.url.endsWith("/v1/budget-alerts/history") && request.method === "GET") {
        return json(200, {
          items: [
            {
              id: "event-1",
              batch_id: "batch-1",
              tenant_id: "tenant-1",
              kind: "threshold",
              threshold_usd: "100",
              current_spend_usd: "150",
              limit_usd: null,
              period_start: "2026-12-01T00:00:00Z",
              triggered_at: "2026-12-31T00:00:00Z",
            },
          ],
        });
      }
      return json(200, {
        tenant_id: "tenant-1",
        admin_limit_usd: null,
        tenant_limit_usd: null,
        effective_limit_usd: null,
        current_spend_usd: "150",
        reserved_spend_usd: "0",
        period: {
          length: 1,
          unit: "month",
          start_date: "2026-12-01",
          period_start: "2026-12-01T00:00:00Z",
          next_reset_at: "2027-01-01T00:00:00Z",
        },
        alerts:
          request.method === "PUT"
            ? [
                { amount_usd: "1", active: true },
                { amount_usd: "100", active: true },
              ]
            : [{ amount_usd: "1", active: true }],
        updated_at: "2026-12-31T00:00:00Z",
      });
    });
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch,
    });
    expect((await client.spend.getAlerts()).alerts).toEqual([
      { amount_usd: "1", active: true },
    ]);
    const updated = await client.spend.setAlerts({
      alert_amounts_usd: ["1", "100"],
      reason: "growth",
    });
    expect(updated.alerts.map((alert) => alert.amount_usd)).toEqual(["1", "100"]);
    const history = await client.spend.alertHistory();
    expect(history.items[0]?.kind).toBe("threshold");
    expect(requests.map((request) => `${request.method} ${new URL(request.url).pathname}`)).toEqual([
      "GET /v1/budget-alerts",
      "PUT /v1/budget-alerts",
      "GET /v1/budget-alerts/history",
    ]);
    expect(JSON.parse(String(requests[1]?.body))).toEqual({
      alert_amounts_usd: ["1", "100"],
      reason: "growth",
    });
  });

  test("starts signup, recovers lost response, and confirms a show-once credential", async () => {
    const { fetch, requests } = capture((request) => {
      if (request.url.endsWith("/v1/signup") && request.method === "GET") {
        return json(200, { mode: "invite", invite_required: true });
      }
      if (request.url.endsWith("/v1/signup")) {
        return json(202, { accepted: true });
      }
      if (request.url.endsWith("/v1/signup/recover")) {
        return json(202, { accepted: true });
      }
      if (request.url.endsWith("/verifications/confirm")) {
        return json(200, {
          verified: true,
          purpose: "signup",
          tenant_id: "tenant-1",
          contact_id: null,
          signup_status: "active",
          credential: {
            tenant_id: "tenant-1",
            id: "key-1",
            principal_id: "principal-1",
            key: "sapk_once",
            scopes: ["apps:manage"],
          },
        });
      }
      return new Response(null, { status: 204 });
    });
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch,
    });
    const options = await client.signup.options();
    expect(options.mode).toBe("invite");
    expect(
      await client.signup.start({
        tenant_name: "Example Org",
        email: "person@example.test",
        invite_token: "invite-token",
      }),
    ).toEqual({ accepted: true });
    expect(await client.signup.recover({ email: "person@example.test" })).toEqual({
      accepted: true,
    });
    const confirmed = await client.email.confirmVerification("verify-token");
    expect(confirmed.signup_status).toBe("active");
    expect(confirmed.credential?.key).toBe("sapk_once");
    expect(requests.map((request) => `${request.method} ${new URL(request.url).pathname}`)).toEqual([
      "GET /v1/signup",
      "POST /v1/signup",
      "POST /v1/signup/recover",
      "POST /v1/email/verifications/confirm",
    ]);
  });

  test("lists and downloads model files with range and conditional headers", async () => {
    const { fetch, requests } = capture((request) => {
      if (request.url.endsWith("/v1/models")) {
        return json(200, {
          models: [
            {
              id: "whisper",
              name: "Whisper",
              version: "1",
              languages: ["en"],
              detects_language: false,
              memory_bytes: 1024,
              files: [
                {
                  name: "model.bin",
                  url: "https://models.example.com/model.bin",
                  sha256: "a".repeat(64),
                  media_type: "application/octet-stream",
                  size_bytes: 1024,
                },
              ],
            },
          ],
        });
      }
      if (request.headers.get("if-none-match") === '"cached"') {
        return new Response(null, { status: 304 });
      }
      return new Response(new Uint8Array([1, 2, 3]), {
        status: 206,
        headers: { "content-type": "application/octet-stream" },
      });
    });
    const client = createSapClient({ baseUrl: "https://sap.example.com/", credential: "sapk_test", fetch });

    const manifest = await client.models.list();
    expect(manifest.models[0]?.id).toBe("whisper");

    const file = await client.models.file(
      "whisper",
      "model file.bin",
      { range: "bytes=0-2" },
    );
    expect(file.status).toBe(206);
    expect(Array.from(new Uint8Array(await file.arrayBuffer()))).toEqual([1, 2, 3]);

    const notModified = await client.models.file("whisper", "model.bin", {
      ifNoneMatch: '"cached"',
    });
    expect(notModified.status).toBe(304);

    expect(requests[0]).toMatchObject({ url: "https://sap.example.com/v1/models", method: "GET" });
    expect(requests[1]?.url).toBe(
      "https://sap.example.com/v1/models/whisper/files/model%20file.bin",
    );
    expect(requests[1]?.headers.get("range")).toBe("bytes=0-2");
    expect(requests[2]?.headers.get("if-none-match")).toBe('"cached"');
  });

  test("gets a session transcript", async () => {
    const { fetch, requests } = capture(() =>
      json(200, {
        session_id: "session-1",
        status: "closed",
        final_job_id: "job-1",
        transcript: null,
        transcripts: [],
        provisional: null,
      }),
    );
    const client = createSapClient({ baseUrl: "https://sap.example.com", credential: "sapk_test", fetch });

    const transcript = await client.sessions.transcript("session-1");
    expect(transcript.session_id).toBe("session-1");
    expect(requests[0]?.url).toBe("https://sap.example.com/v1/sessions/session-1/transcript");
  });

  test("lists revisions and events, streams recording audio, finalizes, and uploads chunks", async () => {
    const chunk = new Uint8Array([9, 8, 7]);
    const { fetch, requests } = capture((request) => {
      if (request.url.includes("/transcript/revisions")) {
        return json(200, { revisions: [] });
      }
      if (request.url.includes("/audio")) {
        return new Response("audio-bytes", {
          status: 206,
          headers: { "content-type": "audio/wav", "content-range": "bytes 0-3/10" },
        });
      }
      if (request.url.includes("/events")) {
        return json(200, { event_cursor: 2, events: [] });
      }
      if (request.url.endsWith("/finalize")) {
        return json(200, { job_ids: ["job-1"] });
      }
      return json(200, {
        type: "chunk_ack",
        stream_id: 0,
        channel_index: 0,
        sequence_index: 1,
        watermark: 2,
        bytes_acked: 3,
      });
    });
    const client = createSapClient({ baseUrl: "https://sap.example.com", credential: "sapk_test", fetch });

    const revisions = await client.recordings.revisions("rec-1", {
      streamId: 1,
      channelIndex: 2,
    });
    expect(revisions.revisions).toEqual([]);
    expect(requests[0]?.url).toBe(
      "https://sap.example.com/v1/recordings/rec-1/transcript/revisions?stream_id=1&channel_index=2",
    );

    const audio = await client.recordings.audio(
      "rec-1",
      { streamId: 1, channelIndex: 2, range: "bytes=0-3" },
    );
    expect(audio.status).toBe(206);
    expect(await audio.text()).toBe("audio-bytes");
    expect(requests[1]?.url).toBe(
      "https://sap.example.com/v1/recordings/rec-1/audio?stream_id=1&channel_index=2",
    );
    expect(requests[1]?.headers.get("range")).toBe("bytes=0-3");

    const events = await client.recordings.events("rec-1", { after: 4, limit: 10 });
    expect(events.event_cursor).toBe(2);
    expect(requests[2]?.url).toBe(
      "https://sap.example.com/v1/recordings/rec-1/events?after=4&limit=10",
    );

    const finalized = await client.recordings.finalize("rec-1", {
      checksum_sha256: "b".repeat(64),
    });
    expect(finalized.job_ids).toEqual(["job-1"]);
    expect(requests[3]?.method).toBe("POST");
    expect(JSON.parse(String(requests[3]?.body))).toEqual({
      checksum_sha256: "b".repeat(64),
    });

    const ack = await client.recordings.uploadChunk("rec-1", chunk);
    expect(ack.type).toBe("chunk_ack");
    expect(requests[4]?.headers.get("content-type")).toBe("application/octet-stream");
    expect(requests[4]?.headers.get("content-length")).toBe("3");
    expect(Array.from(requests[4]?.body as Uint8Array)).toEqual([9, 8, 7]);
  });

  test("uploads complete audio and speaker samples as raw binary bodies", async () => {
    const bytes = new Uint8Array([1, 2, 3, 4]);
    const { fetch, requests } = capture((request) => {
      if (request.url.includes("/v1/audio")) {
        return json(200, { id: "audio-1", size_bytes: 4, recording_id: "rec-1" });
      }
      if (request.method === "DELETE") {
        return new Response(null, { status: 204 });
      }
      return json(200, { id: "sample-1", audio_id: "audio-2" });
    });
    const client = createSapClient({ baseUrl: "https://sap.example.com", credential: "sapk_test", fetch });

    const uploaded = await client.audio.upload(bytes, {
      destination: "s3",
      contentType: "audio/wav",
    });
    expect(uploaded).toEqual({ id: "audio-1", size_bytes: 4, recording_id: "rec-1" });
    expect(requests[0]?.url).toBe("https://sap.example.com/v1/audio?destination=s3");
    expect(requests[0]?.method).toBe("POST");
    expect(requests[0]?.headers.get("content-type")).toBe("audio/wav");
    expect(requests[0]?.headers.get("content-length")).toBe("4");
    expect(requests[0]?.headers.get("idempotency-key")).toBeNull();
    expect(Array.from(requests[0]?.body as Uint8Array)).toEqual([1, 2, 3, 4]);

    const sample = await client.speakers.addSample("speaker-1", bytes, {
      destination: "local",
      contentType: "audio/pcm",
    });
    expect(sample).toEqual({ id: "sample-1", audio_id: "audio-2" });
    expect(requests[1]?.url).toBe(
      "https://sap.example.com/v1/speakers/speaker-1/samples?destination=local",
    );
    expect(requests[1]?.method).toBe("POST");
    expect(requests[1]?.headers.get("content-type")).toBe("audio/pcm");
    expect(requests[1]?.headers.get("content-length")).toBe("4");
    expect(requests[1]?.headers.get("idempotency-key")).toBeNull();

    await client.speakers.deleteSample("speaker-1", "sample-1");
    expect(requests[2]?.url).toBe(
      "https://sap.example.com/v1/speakers/speaker-1/samples/sample-1",
    );
    expect(requests[2]?.method).toBe("DELETE");
  });

  test("streams turn audio and cancels TTS synthesis", async () => {
    const { fetch, requests } = capture((request) => {
      if (request.url.includes("/audio")) {
        return new Response("turn-audio", {
          status: 202,
          headers: { "content-type": "audio/wav", "x-tts-request-id": "tts-1" },
        });
      }
      return new Response(null, { status: 204 });
    });
    const client = createSapClient({ baseUrl: "https://sap.example.com", credential: "sapk_test", fetch });

    const audio = await client.conversations.turnAudio("conv-1", "turn-1");
    expect(audio.status).toBe(202);
    expect(audio.headers.get("x-tts-request-id")).toBe("tts-1");
    expect(await audio.text()).toBe("turn-audio");
    expect(requests[0]?.url).toBe(
      "https://sap.example.com/v1/conversations/conv-1/turns/turn-1/audio",
    );
    expect(requests[0]?.method).toBe("POST");
    expect(requests[0]?.headers.get("idempotency-key")).toBeNull();

    await client.tts.cancel("tts-1");
    expect(requests[1]?.url).toBe("https://sap.example.com/v1/tts/stream/tts-1/cancel");
    expect(requests[1]?.method).toBe("POST");
    expect(requests[1]?.headers.get("idempotency-key")).toBeNull();
  });

  test("marks verify, rotate, redeliver, and stop mutations idempotent", async () => {
    const { fetch, requests } = capture((request) => {
      if (request.url.endsWith("/verify")) {
        return json(202, {
          dns_challenge: { name: "_sap-verification.example.com.", value: "token", required: true },
        });
      }
      if (request.url.endsWith("/rotate-secret")) {
        return json(200, { secret: "sapwhsec_new", previous_secret_expires_in: 86400 });
      }
      if (request.url.endsWith("/redeliver")) {
        return json(202, { id: "delivery-2" });
      }
      return new Response(null, { status: 204 });
    });
    const client = createSapClient({ baseUrl: "https://sap.example.com", credential: "sapk_test", fetch });

    const verified = await client.webhooks.verify("endpoint-1");
    expect(verified.dns_challenge.required).toBe(true);
    const rotated = await client.webhooks.rotateSecret("endpoint-1");
    expect(rotated.previous_secret_expires_in).toBe(86400);
    const redelivered = await client.webhooks.redeliver("delivery-1");
    expect(redelivered.id).toBe("delivery-2");
    await client.conversations.stop("conv-1");

    expect(requests).toHaveLength(4);
    for (const request of requests) {
      expect(request.headers.get("idempotency-key")).toBeTruthy();
    }
  });

  test("validates JSON inputs before sending across resource methods", async () => {
    let called = false;
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch: async () => {
        called = true;
        return json(200, {});
      },
    });
    const invalidCalls: Array<() => Promise<unknown>> = [
      () => client.recordings.create({ source: "bogus" as "live" }),
      () =>
        client.recordings.retranscribe("rec-1", {
          policy: "bad" as unknown as Record<string, unknown>,
        }),
      () => client.recordings.finalize("rec-1", { checksum_sha256: "abc" }),
      () => client.grants.createRecordingGrant("rec-1", { user_ref: "" }),
      () =>
        client.grants.createLiveTicket({
          resource_kind: "recording",
          resource_id: "22222222-2222-4222-8222-222222222222",
          operation: "download" as "stream",
        }),
      () => client.tts.stream({ text: "" }),
      () => client.tts.stream({ text: "ok", extra: true } as unknown as { text: string }),
      () => client.sessions.create({ draft_mode: "invalid" as "server" }),
      () => client.speakers.create({ external_id: "" }),
      () =>
        client.conversations.create({
          wake_phrases: "not-a-list" as unknown as string[],
        }),
      () => client.conversations.createTurn("conv-1", "   "),
      () => client.webhooks.create({ url: "not a url", event_types: [] }),
    ];

    for (const call of invalidCalls) {
      await expect(call()).rejects.toThrow();
    }
    expect(called).toBe(false);
  });

  test("rejects unknown input fields and invalid webhook event types", async () => {
    let called = false;
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential: "sapk_test",
      fetch: async () => {
        called = true;
        return json(200, {});
      },
    });
    await expect(
      client.sessions.create({ destination: "local", extra: true } as unknown as {
        destination?: string;
      }),
    ).rejects.toThrow();
    await expect(
      client.webhooks.create({
        url: "https://example.com/hook",
        event_types: ["job.canceled" as "job.created"],
      }),
    ).rejects.toThrow();
    await expect(
      client.grants.createLiveTicket({
        resource_kind: "recording",
        resource_id: "22222222-2222-4222-8222-222222222222",
        operation: "stream",
        extra: true,
      } as unknown as {
        resource_kind: "recording";
        resource_id: string;
        operation: "stream";
      }),
    ).rejects.toThrow();
    await expect(
      client.grants.createLiveTicket({
        resource_kind: "conversation",
        resource_id: "33333333-3333-4333-8333-333333333333",
        operation: "events" as "stream",
      }),
    ).rejects.toThrow();
    expect(called).toBe(false);
  });

  test("wraps new grant and TTS request routes", async () => {
    const { fetch, requests } = capture((request) => {
      if (request.url.includes("/tts/requests") && request.url.endsWith("/stream")) {
        return new Response("tts-audio", {
          status: 202,
          headers: { "content-type": "audio/wav", "x-tts-request-id": "tts-1" },
        });
      }
      if (request.url.endsWith("/grants")) {
        return json(200, { id: "grant-1", token: "sapg_secret", user_ref: "user-1" });
      }
      return json(200, { id: "tts-req-1" });
    });
    const client = createSapClient({ baseUrl: "https://sap.example.com", credential: "sapk_test", fetch });

    await client.speakers.createGrant("speaker-1", { user_ref: "user-1" });
    await client.conversations.createGrant("conv-1", { user_ref: "user-1" });
    const created = await client.tts.createRequest({ grant: { user_ref: "user-1" } });
    expect(created.id).toBe("tts-req-1");
    await client.tts.createGrant("tts-req-1", { user_ref: "user-1" });
    const audio = await client.tts.streamExisting("tts-req-1", { text: "hello" });
    expect(audio.status).toBe(202);
    expect(await audio.text()).toBe("tts-audio");

    expect(requests.map((request) => `${request.method} ${request.url}`)).toEqual([
      "POST https://sap.example.com/v1/speakers/speaker-1/grants",
      "POST https://sap.example.com/v1/conversations/conv-1/grants",
      "POST https://sap.example.com/v1/tts/requests",
      "POST https://sap.example.com/v1/tts/requests/tts-req-1/grants",
      "POST https://sap.example.com/v1/tts/requests/tts-req-1/stream",
    ]);
    for (const request of requests.slice(0, 4)) {
      expect(request.headers.get("idempotency-key")).toBeTruthy();
    }
    expect(requests[4]?.headers.get("idempotency-key")).toBeNull();
  });

  test("accepts recording event tickets and conversation stream tickets", async () => {
    const { fetch, requests } = capture(() =>
      json(200, { ticket: "sapt_secret", url: "/ws", expires_in_seconds: 90 }),
    );
    const client = createSapClient({ baseUrl: "https://sap.example.com", credential: "sapk_test", fetch });
    await client.grants.createLiveTicket({
      resource_kind: "recording",
      resource_id: "22222222-2222-4222-8222-222222222222",
      operation: "events",
    });
    await client.grants.createLiveTicket({
      resource_kind: "conversation",
      resource_id: "33333333-3333-4333-8333-333333333333",
      operation: "stream",
    });
    expect(requests.map((request) => JSON.parse(String(request.body)))).toEqual([
      { resource_kind: "recording", resource_id: "22222222-2222-4222-8222-222222222222", operation: "events" },
      { resource_kind: "conversation", resource_id: "33333333-3333-4333-8333-333333333333", operation: "stream" },
    ]);
  });

  test("reports tenant usage, costs, recording cost and CSV with encoded filters", async () => {
    const { fetch, requests } = capture((request) => {
      if (request.url.includes("/v1/recordings/rec-1/cost")) {
        return json(200, {
          recording_id: "rec-1",
          status: "adjusted",
          currency: "USD",
          amount_usd: "0.132",
          original_amount_usd: "0.121",
          adjustment_amount_usd: "0.011",
          unpriced: false,
          adjustments: [],
          latest_recorded_at: "2026-03-01T00:15:00Z",
        });
      }
      if (request.url.includes("format=csv")) {
        return new Response("bucket_start,amount_usd\n", {
          status: 200,
          headers: { "content-type": "text/csv" },
        });
      }
      if (request.url.includes("/v1/usage")) {
        return json(200, {
          rows: [],
          next_cursor: null,
          group_by: ["time"],
          step: "day",
          dollars_enabled: false,
        });
      }
      return json(200, {
        rows: [],
        next_cursor: "cursor-2",
        group_by: ["app"],
        step: "hour",
        dollars_enabled: true,
      });
    });
    const client = createSapClient({ baseUrl: "https://sap.example.com", credential: "sapk_test", fetch });

    const usage = await client.reporting.usage({
      from: "2026-03-01T00:00:00Z",
      to: "2026-04-01T00:00:00Z",
      appId: "app-1",
      userId: "user-1",
      recordingId: "rec-1",
      resourceType: "gpu_seconds",
      adjustmentsOnly: true,
      step: "day",
      groupBy: ["time", "app"],
      limit: 50,
      cursor: "cursor-1",
    });
    expect(usage.dollars_enabled).toBe(false);
    const costs = await client.reporting.costs({ groupBy: "app", step: "hour" });
    expect(costs.next_cursor).toBe("cursor-2");
    const recordingCost = await client.reporting.recordingCost("rec-1");
    expect(recordingCost.status).toBe("adjusted");
    const csv = await client.reporting.costsCsv({ groupBy: ["app"], limit: 10 });
    expect(csv.headers.get("content-type")).toBe("text/csv");
    expect(await csv.text()).toBe("bucket_start,amount_usd\n");
    await client.reporting.usageCsv();

    const usageQuery = new URL(requests[0]?.url ?? "");
    expect(usageQuery.pathname).toBe("/v1/usage");
    expect(usageQuery.searchParams.get("app_id")).toBe("app-1");
    expect(usageQuery.searchParams.get("user_id")).toBe("user-1");
    expect(usageQuery.searchParams.get("recording_id")).toBe("rec-1");
    expect(usageQuery.searchParams.get("resource_type")).toBe("gpu_seconds");
    expect(usageQuery.searchParams.get("adjustments_only")).toBe("true");
    expect(usageQuery.searchParams.get("group_by")).toBe("time,app");
    expect(usageQuery.searchParams.get("cursor")).toBe("cursor-1");
    expect(requests[1]?.url).toBe(
      "https://sap.example.com/v1/costs?step=hour&group_by=app",
    );
    expect(requests[2]?.url).toBe("https://sap.example.com/v1/recordings/rec-1/cost");
    expect(requests[3]?.url).toBe(
      "https://sap.example.com/v1/costs?group_by=app&limit=10&format=csv",
    );
    expect(requests[4]?.url).toBe("https://sap.example.com/v1/usage?format=csv");
  });
});
