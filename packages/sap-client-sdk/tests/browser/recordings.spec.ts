import { expect, test } from "@playwright/test";
import { gotoHarness } from "./helpers";

type AnySdk = Record<string, any>;

test.describe("recordings end-to-end (browser)", () => {
  test("uploads checksummed audio through OPFS and retrieves it", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const bytes = new Uint8Array(4096);
      for (let index = 0; index < bytes.length; index++) bytes[index] = index % 251;
      const snapshot = await client.uploadRecording({
        source: bytes,
        title: "browser.wav",
        mediaType: "audio/wav",
        chunkSizeBytes: 1024,
      });
      const audio = new Uint8Array(await client.audio(snapshot.id));
      const probe = sdk.createStorage();
      await probe.init(snapshot.id);
      const localAfterUpload = await probe.getState();
      probe.dispose?.();
      const dirty = sdk.createStorage();
      await dirty.init(snapshot.id);
      await dirty.appendChunk(sdk.encodeFrame(0, new Uint8Array(4).buffer, sdk.FRAME_AUDIO), 0);
      dirty.dispose?.();
      const server = await fetch(`/__recordings/${snapshot.id}`).then((response) => response.json());
      const list = await client.list();
      await client.delete(snapshot.id);
      const deleted = await fetch(`/v1/recordings/${snapshot.id}`).then((response) => response.status);
      const probeAfterDelete = sdk.createStorage();
      await probeAfterDelete.init(snapshot.id);
      const localAfterDelete = await probeAfterDelete.getState();
      probeAfterDelete.dispose?.();
      return {
        id: snapshot.id,
        serverBytes: server.bytes,
        serverChunks: server.chunkCount,
        audioMatches:
          audio.length === bytes.length && audio.every((value, index) => value === bytes[index]),
        listed: list.items.some((item: { id: string }) => item.id === snapshot.id),
        deleted,
        localPendingAfterUpload: localAfterUpload.pendingChunks.length,
        localHighestAfterUpload: localAfterUpload.highestAckedSequence,
        localPendingAfterDelete: localAfterDelete.pendingChunks.length,
      };
    });
    expect(result.id).toMatch(/^rec-/);
    expect(result.serverBytes).toBe(4096);
    expect(result.serverChunks).toBe(4);
    expect(result.audioMatches).toBe(true);
    expect(result.listed).toBe(true);
    expect(result.deleted).toBe(404);
    expect(result.localPendingAfterUpload).toBe(0);
    expect(result.localHighestAfterUpload).toBe(-1);
    expect(result.localPendingAfterDelete).toBe(0);
  });

  test("falls back to HTTP chunks when the WebSocket is unreachable", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const baseUrl = window.location.origin;
      // Fail the socket attempt immediately so the fallback is deterministic and
      // never depends on the browser's TCP connection timeout.
      class UnreachableWebSocket {
        readyState = 0;
        onopen: (() => void) | null = null;
        onerror: ((event: unknown) => void) | null = null;
        onclose: ((event: { code: number; reason: string; wasClean: boolean }) => void) | null =
          null;
        onmessage: ((event: unknown) => void) | null = null;
        constructor(_url: string) {
          queueMicrotask(() => {
            this.readyState = 3;
            this.onerror?.({});
            this.onclose?.({ code: 1006, reason: "", wasClean: false });
          });
        }
        send(_data: unknown) {}
        close() {
          this.readyState = 3;
        }
      }
      const transport = new sdk.SdkTransport({
        baseUrl,
        webSocketBaseUrl: "ws://127.0.0.1:3999",
        WebSocket: UnreachableWebSocket as unknown as typeof WebSocket,
      });
      const client = new sdk.RecordingsClient(transport);
      const bytes = new Uint8Array(3000).fill(42);
      const recording = await client.create({
        source: "upload",
        expected_size_bytes: bytes.byteLength,
      });
      const uploader = client.createUploader(recording.id, {
        bytes,
        chunkSizeBytes: 1024,
        storage: sdk.createStorage(),
        fallbackFailureThreshold: 1,
      });
      await uploader.start();
      const state = uploader.getState();
      await uploader.finalize();
      const server = await fetch(`/__recordings/${recording.id}`).then((response) => response.json());
      return { path: state.path, serverBytes: server.bytes, checksum: server.checksum };
    });
    expect(result.path).toBe("fallback");
    expect(result.serverBytes).toBe(3000);
    expect(result.checksum).toMatch(/^[0-9a-f]{64}$/);
  });

  test("browser chunk store persists pending frames across reload", async ({ page }) => {
    await gotoHarness(page);
    const id = `store-${Math.random().toString(36).slice(2)}`;
    const before = await page.evaluate(async (storeId) => {
      const sdk = window.sdk as unknown as AnySdk;
      const store = sdk.createStorage();
      await store.init(storeId);
      for (let seq = 0; seq < 32; seq++) {
        const frame = sdk.encodeFrame(seq, new Uint8Array(1024).fill(seq).buffer, sdk.FRAME_AUDIO);
        await store.appendChunk(frame, seq);
      }
      const state = await store.getState();
      return { pending: state.pendingChunks.length, highest: state.highestAckedSequence };
    }, id);
    expect(before.pending).toBe(32);
    await page.reload();
    await page.waitForFunction(() => window.sdk !== undefined);
    const after = await page.evaluate(async (storeId) => {
      const sdk = window.sdk as unknown as AnySdk;
      const store = sdk.createStorage();
      await store.init(storeId);
      const state = await store.getState();
      return { pending: state.pendingChunks.length, highest: state.highestAckedSequence };
    }, id);
    expect(after).toEqual(before);
  });

  test("resumes an interrupted upload after a page reload using durable storage", async ({
    page,
  }) => {
    await gotoHarness(page);
    const recordingId = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const bytes = new Uint8Array(96 * 1024);
      for (let index = 0; index < bytes.length; index++) bytes[index] = (index * 31) % 256;
      const recording = await client.create({
        source: "upload",
        expected_size_bytes: bytes.length,
      });
      const uploader = client.createUploader(recording.id, {
        bytes,
        chunkSizeBytes: 1024,
        storage: sdk.createStorage(),
      });
      void uploader.start();
      return recording.id;
    });
    let chunkCount = 0;
    const deadline = Date.now() + 5000;
    while (chunkCount === 0 && Date.now() < deadline) {
      chunkCount = await page.evaluate(async (id) => {
        const response = await fetch(`/__recordings/${id}`);
        return response.ok ? (await response.json()).chunkCount : 0;
      }, recordingId);
      if (chunkCount === 0) await page.waitForTimeout(5);
    }
    expect(chunkCount).toBeGreaterThan(0);
    await page.reload();
    await page.waitForFunction(() => window.sdk !== undefined);
    const result = await page.evaluate(async (id) => {
      const sdk = window.sdk as unknown as AnySdk;
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const bytes = new Uint8Array(96 * 1024);
      for (let index = 0; index < bytes.length; index++) bytes[index] = (index * 31) % 256;
      const uploader = client.createUploader(id, {
        bytes,
        chunkSizeBytes: 1024,
        storage: sdk.createStorage(),
      });
      await uploader.start();
      await uploader.finalize();
      const server = await fetch(`/__recordings/${id}`).then((response) => response.json());
      return { bytes: server.bytes, chunks: server.chunkCount };
    }, recordingId);
    expect(result.bytes).toBe(96 * 1024);
    expect(result.chunks).toBe(96);
  });

  test("observer receives provisional, final, and replaced transcript events", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const client = new sdk.RecordingsClient(
        new sdk.SdkTransport({ baseUrl: window.location.origin }),
      );
      const recording = await client.create({
        source: "upload",
        expected_size_bytes: 4,
      });
      const observer = client.observe(recording.id);
      const seen: string[] = [];
      observer.subscribe((state: any) => {
        if (state.snapshot?.status) seen.push(state.snapshot.status);
      });
      await observer.connect();
      const push = async (status: string, text: string) => {
        await fetch(`/__recordings/${recording.id}/transcript`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ status, text }),
        });
      };
      const until = async (predicate: () => boolean) => {
        const deadline = Date.now() + 5000;
        while (!predicate()) {
          if (Date.now() > deadline) throw new Error("condition timed out");
          await new Promise((resolve) => setTimeout(resolve, 25));
        }
      };
      await push("provisional", "hello");
      await until(() => observer.getState().snapshot?.provisional?.utterances?.[0]?.text === "hello");
      await push("final", "hello world");
      await until(
        () =>
          observer.getState().snapshot?.parts?.[0]?.transcript?.utterances?.[0]?.text ===
          "hello world",
      );
      await push("final", "hello world!");
      await until(
        () =>
          observer.getState().snapshot?.parts?.[0]?.transcript?.utterances?.[0]?.text ===
          "hello world!",
      );
      const revisions = await client.revisions(recording.id);
      const status = observer.getState().snapshot?.status;
      observer.close();
      await client.delete(recording.id);
      return { status, seen, revisions: revisions.revisions.length };
    });
    expect(result.status).toBe("ready");
    expect(result.seen).toContain("uploading");
    expect(result.seen).toContain("ready");
    expect(result.revisions).toBe(2);
  });

  test("draft revisions upsert and stale revisions are ignored", async ({ page }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const transport = new sdk.SdkTransport({ baseUrl: window.location.origin });
      const client = new sdk.RecordingsClient(transport);
      const recording = await client.create({
        source: "live",
        draft_mode: "client",
      });
      const url = await transport.webSocketUrl(`/v1/recordings/${recording.id}/stream`);
      const ws = new WebSocket(url);
      const messages: any[] = [];
      ws.onmessage = (event) => {
        if (typeof event.data === "string") messages.push(JSON.parse(event.data));
      };
      await new Promise<void>((resolve, reject) => {
        ws.onopen = () => resolve();
        ws.onerror = () => reject(new Error("websocket failed"));
      });
      ws.send(JSON.stringify({ type: "authenticate", ticket: "mock-live-ticket" }));
      const until = async (predicate: () => boolean) => {
        const deadline = Date.now() + 5000;
        while (!predicate()) {
          if (Date.now() > deadline) throw new Error("condition timed out");
          await new Promise((resolve) => setTimeout(resolve, 20));
        }
      };
      await until(() => messages.some((message) => message.type === "snapshot"));
      const draft = {
        draft_id: "11111111-1111-4111-8111-111111111111",
        stream_id: 0,
        channel_index: 0,
        start_ms: 0,
        end_ms: 100,
        text: "newer",
        revision: 2,
      };
      ws.send(JSON.stringify({ type: "draft", draft }));
      await until(() => messages.some((message) => message.type === "draft_ack" && message.revision === 2));
      ws.send(JSON.stringify({ type: "draft", draft: { ...draft, revision: 1, text: "stale" } }));
      await until(() => messages.some((message) => message.type === "draft_ack" && message.revision === 1));
      const acks = messages.filter((message) => message.type === "draft_ack");
      const transcript = await client.transcript(recording.id);
      ws.close();
      await client.delete(recording.id);
      return {
        applied: acks.map((ack) => ack.applied),
        drafts: transcript.drafts,
      };
    });
    expect(result.applied).toEqual([true, false]);
    expect(result.drafts).toHaveLength(1);
    expect(result.drafts[0].text).toBe("newer");
  });

  test("React hooks render live recording transcript updates", async ({ page }) => {
    await page.goto("/react.html");
    await page.waitForFunction(() => (window as any).__recordingId !== undefined);
    const id = await page.evaluate(() => (window as any).__recordingId as string);
    await page.evaluate(async (recordingId) => {
      await fetch(`/__recordings/${recordingId}/transcript`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ status: "final", text: "react works" }),
      });
    }, id);
    await page.waitForFunction(
      () =>
        document.querySelector("#text")?.textContent === "react works" &&
        document.querySelector("#status")?.textContent === "ready",
    );
    await expect(page.locator("#text")).toHaveText("react works");
    await expect(page.locator("#status")).toHaveText("ready");
  });

  test("React useLocalTranscription reuses one session and closes it on unmount", async ({
    page,
  }) => {
    await page.goto("/react.html");
    await page.waitForFunction(
      () => Number((window as any).__localRenderCount ?? 0) >= 3,
    );
    const before = await page.evaluate(async () => {
      const target = window as any;
      await target.__localSession.load();
      return {
        sessionCount: target.__localSessionCount as number,
        renders: target.__localRenderCount as number,
      };
    });
    expect(before.renders).toBeGreaterThanOrEqual(3);
    expect(before.sessionCount).toBe(1);
    await page.evaluate(() => {
      (window as any).__unmountLocal();
    });
    await page.waitForFunction(() => (window as any).__localCloses === 1);
    const after = await page.evaluate(() => ({
      closes: (window as any).__localCloses as number,
      sessionCount: (window as any).__localSessionCount as number,
    }));
    expect(after.closes).toBe(1);
    expect(after.sessionCount).toBe(1);
  });


  test("React useLocalTranscriber loads, transcribes, and closes on unmount", async ({
    page,
  }) => {
    await page.goto("/react.html");
    await page.waitForFunction(
      () => document.querySelector("#hook-status")?.textContent === "ready",
    );
    const result = await page.evaluate(async () => {
      const hook = (window as any).__localTranscriberHook;
      const output = await hook.transcribe(new Float32Array(1600));
      return { text: output.text, words: output.words.length, model: hook.transcriber?.modelId };
    });
    expect(result).toEqual({ text: "hook text", words: 1, model: "hook-local-model" });
    await page.evaluate(() => (window as any).__unmountHook());
    await page.waitForFunction(() => (window as any).__hookCloses === 1);
    expect(await page.evaluate(() => (window as any).__hookCloses as number)).toBe(1);
  });

  test("local transcription provider gates drafts on committed audio and uses proxy assets", async ({
    page,
  }) => {
    await gotoHarness(page);
    const result = await page.evaluate(async () => {
      const sdk = window.sdk as unknown as AnySdk;
      const provider = sdk.fromSegmentFunction(async (pcm: Float32Array) => `len:${pcm.length}`);
      const updates: any[] = [];
      const session = new sdk.LocalTranscriptionSession(
        { language: "fr", provider },
        (update: any) => updates.push(update),
      );
      await session.transcribeFrame({
        samples: Float32Array.of(0.1, 0.2),
        sampleRate: 16000,
        startMs: 0,
        endMs: 100,
        streamId: 0,
        channelIndex: 0,
      });
      const beforeCommit = updates.length;
      session.setCommittedMs(100);
      await new Promise((resolve) => setTimeout(resolve, 0));
      const assets = sdk.createProxyAssetResolver(window.location.origin, "test-model");
      const url = await assets.url("model.bin");
      const bytes = await assets.bytes("model.bin");
      return {
        beforeCommit,
        afterCommit: updates.length,
        text: updates[0]?.text,
        url,
        bytes: [...new Uint8Array(bytes)],
      };
    });
    expect(result.beforeCommit).toBe(0);
    expect(result.afterCommit).toBe(1);
    expect(result.text).toBe("len:2");
    expect(result.url).toContain("/v1/models/test-model/files/model.bin");
    expect(result.bytes).toEqual([1, 2, 3, 4]);
  });
});
