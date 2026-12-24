import { expect, test } from "bun:test";
import { LiveRecordingController } from "../src/live";
import type { RecordingsClient } from "../src/recordings";

test("live start failure deletes the server recording and clears state", async () => {
  const deleted: string[] = [];
  let snapshotStatus = "";
  const fakeClient = {
    sdkTransport: {
      config: { credentials: { getAccessToken: () => "token" } },
      webSocketBaseUrl: "ws://sap.test",
      baseUrl: "https://sap.test",
    },
    create: async () => ({ id: "rec-1", event_cursor: 0 }),
    delete: async (id: string) => {
      deleted.push(id);
    },
  } as unknown as RecordingsClient;
  const originalMediaDevices = Object.getOwnPropertyDescriptor(navigator, "mediaDevices");
  Object.defineProperty(navigator, "mediaDevices", {
    configurable: true,
    value: {
      getUserMedia: async () => {
        throw new Error("microphone denied");
      },
    },
  });
  try {
    const controller = new LiveRecordingController(fakeClient, {
      localTranscription: { language: "en" },
    });
    controller.subscribe((state) => {
      snapshotStatus = state.status;
    });
    await expect(controller.start()).rejects.toThrow("microphone denied");
    expect(deleted).toEqual(["rec-1"]);
    expect(controller.getState().status).toBe("error");
    expect(controller.getState().recordingId).toBeNull();
    expect(controller.getState().error).toBe("microphone denied");
    expect(snapshotStatus).toBe("error");
  } finally {
    if (originalMediaDevices === undefined) Reflect.deleteProperty(navigator, "mediaDevices");
    else Object.defineProperty(navigator, "mediaDevices", originalMediaDevices);
  }
});
