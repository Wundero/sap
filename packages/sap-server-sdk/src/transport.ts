export type CredentialProvider = (forceRefresh?: boolean) => string | Promise<string>;
export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export type SapApiErrorCode =
  | "unauthorized"
  | "forbidden"
  | "quota_exceeded"
  | "rate_limited"
  | "request_failed"
  | (string & {});

export class SapApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: SapApiErrorCode,
    override readonly message: string,
    readonly requestId: string | null = null,
    readonly details: unknown = null,
  ) {
    super(message);
    this.name = "SapApiError";
  }
}

export class SapConnectionError extends Error {
  constructor(message: string, override readonly cause?: unknown) {
    super(message);
    this.name = "SapConnectionError";
  }
}

export interface RetryOptions {
  maxAttempts?: number;
  baseDelayMs?: number;
  maxDelayMs?: number;
}

export interface TransportOptions {
  baseUrl: string;
  credential: string | CredentialProvider;
  fetch?: FetchLike;
  retry?: RetryOptions;
  timeoutMs?: number;
}

export interface RequestOptions {
  signal?: AbortSignal;
  idempotencyKey?: string;
  timeoutMs?: number;
  headers?: HeadersInit;
}

export interface PreparedBody {
  body: BodyInit | undefined;
  contentType?: string;
  contentLength?: string;
}

interface InternalRequest {
  method: string;
  path: string;
  body?: unknown;
  rawBody?: BodyInit | null;
  contentType?: string;
  idempotent?: boolean;
  options?: RequestOptions;
}

const RETRYABLE = new Set([408, 429, 500, 502, 503, 504]);

function isRetryableStatus(status: number): boolean {
  return RETRYABLE.has(status);
}

function retryDelay(response: Response, attempt: number, options: Required<RetryOptions>): number {
  const after = response.headers.get("retry-after");
  if (after) {
    if (/^\d+$/.test(after)) {
      return Math.min(options.maxDelayMs, Number(after) * 1000);
    }
    const date = Date.parse(after);
    if (!Number.isNaN(date)) {
      return Math.min(options.maxDelayMs, Math.max(0, date - Date.now()));
    }
  }
  const base = Math.min(options.maxDelayMs, options.baseDelayMs * 2 ** (attempt - 1));
  return Math.min(
    options.maxDelayMs,
    base + Math.floor(Math.random() * base * 0.2),
  );
}

function wait(ms: number, signal?: AbortSignal): Promise<void> {
  if (ms <= 0) return Promise.resolve();
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(signal.reason);
      return;
    }
    const timer = setTimeout(() => {
      signal?.removeEventListener("abort", abort);
      resolve();
    }, ms);
    const abort = () => {
      clearTimeout(timer);
      reject(signal?.reason);
    };
    signal?.addEventListener("abort", abort, { once: true });
  });
}

function bodyLength(body: BodyInit): string | undefined {
  if (typeof body === "string") return String(new TextEncoder().encode(body).byteLength);
  if (body instanceof Blob) return String(body.size);
  if (body instanceof ArrayBuffer) return String(body.byteLength);
  if (ArrayBuffer.isView(body)) return String(body.byteLength);
  return undefined;
}

export function prepareBody(request: Pick<InternalRequest, "body" | "rawBody" | "contentType">): PreparedBody {
  if (request.rawBody !== undefined) {
    const body = request.rawBody ?? undefined;
    return {
      body,
      contentType: request.contentType,
      contentLength: body === undefined ? undefined : bodyLength(body),
    };
  }
  if (request.body !== undefined) {
    return { body: JSON.stringify(request.body), contentType: "application/json" };
  }
  return { body: undefined };
}

interface ParsedErrorPayload {
  code?: string;
  message?: string;
  requestId?: string;
  details?: unknown;
}

function parseErrorPayload(payload: unknown): ParsedErrorPayload {
  if (!payload || typeof payload !== "object" || Array.isArray(payload)) return {};
  const record = payload as Record<string, unknown>;
  const parsed: ParsedErrorPayload = {};
  if (typeof record.code === "string" && record.code.length > 0) parsed.code = record.code;
  if (typeof record.message === "string" && record.message.length > 0) {
    parsed.message = record.message;
  }
  if (typeof record.request_id === "string" && record.request_id.length > 0) {
    parsed.requestId = record.request_id;
  } else if (typeof record.requestId === "string" && record.requestId.length > 0) {
    parsed.requestId = record.requestId;
  }
  if (Object.hasOwn(record, "details")) parsed.details = record.details;

  const error = record.error;
  if (typeof error === "string" && error.length > 0) {
    parsed.code ??= error;
    parsed.message ??= error;
  } else if (error && typeof error === "object" && !Array.isArray(error)) {
    const nested = parseErrorPayload(error);
    parsed.code ??= nested.code;
    parsed.message ??= nested.message;
    parsed.requestId ??= nested.requestId;
    if (parsed.details === undefined && nested.details !== undefined) {
      parsed.details = nested.details;
    }
  }
  return parsed;
}

async function discardResponse(response: Response): Promise<void> {
  try {
    await response.body?.cancel();
  } catch {
    // The lifetime wrapper or transport may already have closed the stream.
  }
}

export class Transport {
  private readonly fetchImpl: FetchLike;
  private readonly credential: CredentialProvider;
  private readonly retry: Required<RetryOptions>;
  private readonly timeoutMs: number;

  constructor(private readonly options: TransportOptions) {
    this.fetchImpl = options.fetch ?? globalThis.fetch;
    if (!this.fetchImpl) throw new Error("No fetch implementation available");
    this.credential =
      typeof options.credential === "string" ? () => options.credential as string : options.credential;
    this.retry = {
      maxAttempts: options.retry?.maxAttempts ?? 3,
      baseDelayMs: options.retry?.baseDelayMs ?? 250,
      maxDelayMs: options.retry?.maxDelayMs ?? 5_000,
    };
    this.timeoutMs = options.timeoutMs ?? 30_000;
  }

  async requestRaw(request: InternalRequest): Promise<Response> {
    const prepared = prepareBody(request);
    let credentialRetried = false;

    for (let attempt = 1; ; attempt++) {
      const token = await this.credential(credentialRetried);
      const response = await this.send(request, prepared, undefined, token, attempt).catch(
        async (error) => {
          if (error instanceof CallerAbort || !this.canRetry(request, undefined, attempt)) {
            throw error;
          }
          await wait(retryDelay(new Response(), attempt, this.retry), request.options?.signal);
          return null;
        },
      );
      if (response === null) continue;
      if (response.status === 401 && !credentialRetried && this.canRetry(request, undefined, attempt)) {
        credentialRetried = true;
        attempt--;
        await discardResponse(response);
        continue;
      }
      if (response.ok || response.status === 304) return response;
      if (response.status === 401) {
        throw await this.error(response, "unauthorized", "SAP rejected the credential");
      }
      if (this.canRetry(request, undefined, attempt) && isRetryableStatus(response.status)) {
        const delay = retryDelay(response, attempt, this.retry);
        await discardResponse(response);
        await wait(delay, request.options?.signal);
        continue;
      }
      throw await this.error(response, "request_failed", `SAP request failed with HTTP ${response.status}`);
    }
  }

  async request<T>(request: InternalRequest): Promise<T> {
    const key =
      request.idempotent === true
        ? (request.options?.idempotencyKey ?? crypto.randomUUID())
        : undefined;
    const prepared = prepareBody(request);
    let credentialRetried = false;

    for (let attempt = 1; ; attempt++) {
      const token = await this.credential(credentialRetried);
      const response = await this.send(request, prepared, key, token, attempt).catch(async (error) => {
        if (error instanceof CallerAbort || !this.canRetry(request, key, attempt)) throw error;
        await wait(retryDelay(new Response(), attempt, this.retry), request.options?.signal);
        return null;
      });
      if (response === null) continue;

      if (response.status === 401 && !credentialRetried && this.canRetry(request, key, attempt)) {
        credentialRetried = true;
        attempt--;
        await discardResponse(response);
        continue;
      }
      if (response.ok) {
        if (response.status === 204) {
          await discardResponse(response);
          return undefined as T;
        }
        return (await response.json()) as T;
      }
      if (response.status === 401) {
        throw await this.error(response, "unauthorized", "SAP rejected the credential");
      }
      if (this.canRetry(request, key, attempt) && isRetryableStatus(response.status)) {
        const delay = retryDelay(response, attempt, this.retry);
        await discardResponse(response);
        await wait(delay, request.options?.signal);
        continue;
      }
      throw await this.error(response, "request_failed", `SAP request failed with HTTP ${response.status}`);
    }
  }

  private canRetry(request: InternalRequest, key: string | undefined, attempt: number): boolean {
    if (attempt >= this.retry.maxAttempts) return false;
    if (request.options?.signal?.aborted) return false;
    if (request.method === "GET") return true;
    return request.idempotent === true && key !== undefined;
  }

  private async send(
    request: InternalRequest,
    prepared: PreparedBody,
    key: string | undefined,
    token: string,
    _attempt: number,
  ): Promise<Response> {
    const controller = new AbortController();
    const external = request.options?.signal;
    if (external?.aborted) throw new CallerAbort(external.reason);
    const abort = () => controller.abort(external?.reason);
    external?.addEventListener("abort", abort, { once: true });
    const timeoutMs = request.options?.timeoutMs ?? this.timeoutMs;
    const timer = setTimeout(() => controller.abort(new Error("request timeout")), timeoutMs);
    let cleaned = false;
    const cleanup = () => {
      if (cleaned) return;
      cleaned = true;
      clearTimeout(timer);
      external?.removeEventListener("abort", abort);
    };
    const abortError = () =>
      external?.aborted
        ? new CallerAbort(external.reason)
        : new SapConnectionError("SAP request timed out", controller.signal.reason);
    try {
      const headers = new Headers(request.options?.headers);
      if (prepared.contentType && !headers.has("content-type")) {
        headers.set("content-type", prepared.contentType);
      }
      if (prepared.contentLength && !headers.has("content-length")) {
        headers.set("content-length", prepared.contentLength);
      }
      headers.set("authorization", `Bearer ${token}`);
      if (key) headers.set("idempotency-key", key);
      const response = await this.fetchImpl(
        `${this.options.baseUrl.replace(/\/$/, "")}${request.path}`,
        {
          method: request.method,
          headers,
          body: prepared.body,
          signal: controller.signal,
        },
      );
      if (!response.body || response.status === 204 || response.status === 304) {
        cleanup();
        return response;
      }
      const reader = response.body.getReader();
      let finished = false;
      const fail = (value: ReadableStreamDefaultController<Uint8Array>) => {
        if (finished) return;
        finished = true;
        cleanup();
        value.error(abortError());
        void reader.cancel(controller.signal.reason).catch(() => {});
      };
      const stream = new ReadableStream<Uint8Array>({
        start: (streamController) => {
          if (controller.signal.aborted) {
            fail(streamController);
            return;
          }
          const onAbort = () => fail(streamController);
          controller.signal.addEventListener("abort", onAbort, { once: true });
          void (async () => {
            try {
              while (true) {
                const chunk = await reader.read();
                if (finished) return;
                if (chunk.done) {
                  finished = true;
                  controller.signal.removeEventListener("abort", onAbort);
                  cleanup();
                  streamController.close();
                  return;
                }
                streamController.enqueue(chunk.value);
              }
            } catch (error) {
              if (finished) return;
              finished = true;
              controller.signal.removeEventListener("abort", onAbort);
              cleanup();
              streamController.error(controller.signal.aborted ? abortError() : error);
            }
          })();
        },
        cancel: (reason) => {
          finished = true;
          cleanup();
          return reader.cancel(reason);
        },
      });
      return new Response(stream, {
        status: response.status,
        statusText: response.statusText,
        headers: response.headers,
      });
    } catch (error) {
      cleanup();
      if (external?.aborted) throw new CallerAbort(external.reason);
      if (controller.signal.aborted) {
        throw new SapConnectionError("SAP request timed out", controller.signal.reason);
      }
      throw new SapConnectionError("SAP request could not be completed", error);
    }
  }

  private async error(response: Response, fallback: string, message: string): Promise<SapApiError> {
    let payload: unknown = null;
    try {
      payload = await response.json();
    } catch {
      // Keep the HTTP status and fallback message when the body is not JSON.
    }
    const parsed = parseErrorPayload(payload);
    const headerRequestId = response.headers.get("x-request-id");
    return new SapApiError(
      response.status,
      parsed.code ?? fallback,
      parsed.message ?? message,
      headerRequestId ?? parsed.requestId ?? null,
      parsed.details === undefined ? payload : parsed.details,
    );
  }
}

export class CallerAbort extends Error {
  constructor(cause?: unknown) {
    super("Request was aborted by the caller", { cause });
    this.name = "AbortError";
  }
}
