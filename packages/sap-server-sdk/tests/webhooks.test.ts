import { describe, expect, test } from "bun:test";

import type { SapKnownEvent, SapUnknownEvent } from "../src/types";
import {
  WebhookError,
  createSapWebhookHandler,
  verifyWebhookRequest,
} from "../src/webhooks";

const secret = "sapwhsec_test_secret";

async function signed(body: string, timestamp = Math.floor(Date.now() / 1000)): Promise<Request> {
  const key = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const message = new TextEncoder().encode(`${timestamp}.${body}`);
  const signature = await crypto.subtle.sign("HMAC", key, message);
  const hex = [...new Uint8Array(signature)].map((byte) => byte.toString(16).padStart(2, "0")).join("");
  return new Request("https://app.example.com/webhook", {
    method: "POST",
    headers: {
      "content-type": "application/json",
      "sap-signature": `t=${timestamp},v1=${hex}`,
    },
    body,
  });
}

const ready = JSON.stringify({
  id: "evt_1",
  type: "transcript.ready",
  createdAt: "2026-12-23T10:00:00.000Z",
  data: { transcript_id: "tr_1", job_id: "job_1" },
});

describe("webhook verification", () => {
  test("verifies exact bytes and returns a typed event", async () => {
    const event = await verifyWebhookRequest(await signed(ready), { secrets: secret });
    expect(event.type).toBe("transcript.ready");
    if (event.known && event.type === "transcript.ready") {
      expect(event.data.transcript_id).toBe("tr_1");
    }
  });

  test("rejects wrong signatures, stale timestamps, and invalid event data", async () => {
    const wrong = await signed(ready);
    wrong.headers.set("sap-signature", wrong.headers.get("sap-signature")!.replace(/v1=.*/, "v1=00"));
    await expect(verifyWebhookRequest(wrong, { secrets: secret })).rejects.toMatchObject({
      code: "invalid_signature",
      status: 401,
    });

    const stale = await signed(ready, Math.floor(Date.now() / 1000) - 1000);
    await expect(verifyWebhookRequest(stale, { secrets: secret })).rejects.toMatchObject({
      code: "stale_signature",
      status: 401,
    });

    const invalid = await signed(
      JSON.stringify({ id: "e", type: "transcript.ready", createdAt: "now", data: {} }),
    );
    await expect(verifyWebhookRequest(invalid, { secrets: secret })).rejects.toMatchObject({
      code: "invalid_event",
      status: 400,
    });
  });

  test("accepts signatures from either secret during rotation", async () => {
    const request = await signed(ready);
    const event = await verifyWebhookRequest(request, { secrets: [secret, "new-secret"] });
    expect(event.type).toBe("transcript.ready");
  });

  test("handler answers endpoint verification without invoking the event handler", async () => {
    let called = false;
    const body = JSON.stringify({
      id: "verify_1",
      type: "webhook.endpoint.verification",
      createdAt: "2026-12-23T10:00:00.000Z",
      data: { challenge: "challenge-123" },
    });
    const handler = createSapWebhookHandler({
      secrets: secret,
      handle: () => {
        called = true;
      },
    });
    const response = await handler(await signed(body));
    expect(response.status).toBe(200);
    expect(await response.json()).toEqual({ challenge: "challenge-123" });
    expect(called).toBe(false);
  });

  test("handler acknowledges unknown events and reports handler failures", async () => {
    let unknown: SapUnknownEvent | undefined;
    const unknownBody = JSON.stringify({
      id: "evt_new",
      type: "conversation.completed",
      createdAt: "2026-12-23T10:00:00.000Z",
      data: { conversation_id: "c1" },
    });
    const acknowledge = createSapWebhookHandler({
      secrets: secret,
      handle: () => {},
      onUnknown: (event) => {
        unknown = event;
      },
    });
    expect((await acknowledge(await signed(unknownBody))).status).toBe(204);
    expect(unknown?.type).toBe("conversation.completed");

    const fail = createSapWebhookHandler({
      secrets: secret,
      handle: () => {
        throw new Error("database unavailable");
      },
    });
    expect((await fail(await signed(ready))).status).toBe(500);
  });

  test("accepts job.created events for assembly jobs without audio_id", async () => {
    const body = JSON.stringify({
      id: "evt_assembly",
      type: "job.created",
      createdAt: "2026-12-23T10:00:00.000Z",
      data: { job_id: "job_1", audio_id: null },
    });
    const event = await verifyWebhookRequest(await signed(body), { secrets: secret });
    expect(event.known).toBe(true);
    if (event.known && event.type === "job.created") {
      expect(event.data.audio_id).toBeNull();
    }
  });

  test("rejects oversized chunked webhook bodies before signature verification", async () => {
    const chunk = new Uint8Array(600_000);
    const request = new Request("https://app.example.com/webhook", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: new ReadableStream<Uint8Array>({
        start(controller) {
          controller.enqueue(chunk);
          controller.enqueue(chunk);
          controller.close();
        },
      }),
      duplex: "half",
    } as RequestInit);
    await expect(verifyWebhookRequest(request, { secrets: secret })).rejects.toMatchObject({
      code: "payload_too_large",
      status: 413,
    });
  });

  test("rejects declared oversized Content-Length before reading the body", async () => {
    let pulled = false;
    const request = new Request("https://app.example.com/webhook", {
      method: "POST",
      headers: {
        "content-type": "application/json",
        "content-length": "1048577",
      },
      body: new ReadableStream<Uint8Array>({
        pull(controller) {
          pulled = true;
          controller.enqueue(new Uint8Array([123, 125]));
          controller.close();
        },
      }),
      duplex: "half",
    } as RequestInit);
    await expect(verifyWebhookRequest(request, { secrets: secret })).rejects.toMatchObject({
      code: "payload_too_large",
      status: 413,
    });
    expect(pulled).toBe(false);
  });

  test("low-level verification rejects endpoint challenges as documented", async () => {
    const request = await signed(
      JSON.stringify({
        id: "verify_1",
        type: "webhook.endpoint.verification",
        createdAt: "now",
        data: { challenge: "x" },
      }),
    );
    await expect(verifyWebhookRequest(request, { secrets: secret })).rejects.toBeInstanceOf(
      WebhookError,
    );
  });
});
