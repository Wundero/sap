import { expect, test } from "@playwright/test";
import { gotoHarness } from "./helpers";

type AnySdk = Record<string, any>;

test.describe("live recording controller", () => {
  test.beforeEach(async ({ page }) => {
    await gotoHarness(page);
    await page.evaluate(() => window.__harness.patchGetUserMedia());
  });

  test("captures live audio, submits committed local drafts, and finalizes", async ({
    page,
  }) => {
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const provider = {
        async *transcribe(input: any) {
          for await (const frame of input.frames) {
            yield {
              text: `draft ${Math.round(frame.endMs)}`,
              startMs: frame.startMs,
              endMs: frame.endMs,
              final: true,
            };
          }
        },
      };
      const controller = await client.startLive({
        title: "live-test",
        timesliceMs: 100,
        localTranscription: { language: "fr", provider },
      });
      const recordingId = controller.recordingId;
      const until = async (predicate: () => Promise<boolean> | boolean) => {
        const deadline = Date.now() + 8000;
        while (!(await predicate())) {
          if (Date.now() > deadline) throw new Error("condition timed out");
          await new Promise((resolve) => setTimeout(resolve, 40));
        }
      };
      await until(async () => {
        const transcript = await fetch(`/v1/recordings/${recordingId}/transcript`).then((r) =>
          r.json(),
        );
        return transcript.drafts.length > 0;
      });
      const beforeStop = await fetch(`/v1/recordings/${recordingId}/transcript`).then((r) =>
        r.json(),
      );
      await controller.stop();
      const server = await fetch(`/__recordings/${recordingId}`).then((r) => r.json());
      const state = controller.getState();
      const probe = sdk.createStorage();
      await probe.init(recordingId);
      const localAfterStop = await probe.getState();
      probe.dispose?.();
      return {
        recordingId,
        draftText: beforeStop.drafts[0].text,
        bytes: server.bytes,
        status: server.status,
        stateStatus: state.status,
        localMode: state.localTranscription,
        localPendingAfterStop: localAfterStop.pendingChunks.length,
        localHighestAfterStop: localAfterStop.highestAckedSequence,
      };
    });
    expect(result.draftText).toMatch(/^draft \d+$/);
    expect(result.bytes).toBeGreaterThan(0);
    expect(result.status).toBe("processing");
    expect(result.stateStatus).toBe("done");
    expect(result.localMode).toBe("local");
    expect(result.localPendingAfterStop).toBe(0);
    expect(result.localHighestAfterStop).toBe(-1);
  });

  test("falls back when local transcription falls behind", async ({ page }) => {
    const localMode = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const provider = {
        async *transcribe(input: any) {
          for await (const frame of input.frames) {
            await new Promise(() => undefined);
            yield { text: String(frame.endMs), startMs: frame.startMs, endMs: frame.endMs };
          }
        },
      };
      const controller = await client.startLive({
        title: "lag-test",
        timesliceMs: 100,
        maxLocalLagMs: 200,
        localTranscription: { language: "fr", provider },
      });
      const deadline = Date.now() + 5000;
      while (controller.getState().localTranscription !== "fallback") {
        if (Date.now() > deadline) throw new Error("lag fallback timed out");
        await new Promise((resolve) => setTimeout(resolve, 40));
      }
      await controller.stop();
      return controller.getState().localTranscription;
    });
    expect(localMode).toBe("fallback");
  });

  test("falls back to server live transcription when the local provider fails", async ({
    page,
  }) => {
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const provider = {
        async *transcribe() {
          throw new Error("model failed");
          yield { text: "", startMs: 0, endMs: 0 };
        },
      };
      const controller = await client.startLive({
        title: "fallback-test",
        timesliceMs: 100,
        localTranscription: { language: "fr", provider },
      });
      const recordingId = controller.recordingId;
      const deadline = Date.now() + 8000;
      while (controller.getState().localTranscription !== "fallback") {
        if (Date.now() > deadline) {
          throw new Error(`fallback timed out: ${JSON.stringify(controller.getState())}`);
        }
        await new Promise((resolve) => setTimeout(resolve, 40));
      }
      await controller.stop();
      const events = await fetch(`/v1/recordings/${recordingId}/events`).then((r) => r.json());
      return {
        localMode: controller.getState().localTranscription,
        fallbackEvents: events.events.filter(
          (event: { type: string }) => event.type === "transcription_source",
        ).length,
      };
    });
    expect(result.localMode).toBe("fallback");
    expect(result.fallbackEvents).toBeGreaterThan(0);
  });
});
