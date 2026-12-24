/** HTTP and WebSocket transport with a credential-provider seam. */

export type FetchLike = (
  input: RequestInfo | URL,
  init?: RequestInit,
) => Promise<Response>;

export interface CredentialProvider {
  /** Return a bearer access token, if authentication is configured. */
  getAccessToken?(): string | Promise<string>;
  /** Return additional headers for HTTP requests. */
  getHeaders?(): Record<string, string> | Promise<Record<string, string>>;
  /**
   * Refresh credentials after a 401. The auth pass replaces the stub; returning
   * a token retries the request once.
   */
  refresh?(): Promise<string | undefined>;
}

export interface ClientConfig {
  /** Server HTTP base URL, e.g. https://sap.example.com. */
  baseUrl: string;
  /** Optional override for WebSocket base URL. */
  webSocketBaseUrl?: string;
  credentials?: CredentialProvider;
  /** Test seams. */
  fetch?: FetchLike;
  WebSocket?: typeof WebSocket;
}

export class SdkTransport {
  public readonly config: ClientConfig;
  private readonly fetchImpl: FetchLike;
  private readonly webSocketImpl: typeof WebSocket;

  public constructor(config: ClientConfig) {
    this.config = config;
    this.fetchImpl = config.fetch ?? globalThis.fetch.bind(globalThis);
    this.webSocketImpl = config.WebSocket ?? globalThis.WebSocket;
  }

  public get baseUrl(): string {
    return this.config.baseUrl.replace(/\/+$/, "");
  }

  public get webSocketBaseUrl(): string {
    return (
      this.config.webSocketBaseUrl?.replace(/\/+$/, "") ??
      this.baseUrl.replace(/^http/, "ws")
    );
  }

  public async headers(
    extra: Record<string, string> = {},
    tokenOverride?: string,
  ): Promise<Record<string, string>> {
    const credentials = this.config.credentials;
    const provided = credentials?.getHeaders ? await credentials.getHeaders() : {};
    const token =
      tokenOverride ??
      (credentials?.getAccessToken ? await credentials.getAccessToken() : undefined);
    return {
      ...(token ? { Authorization: `Bearer ${token}` } : {}),
      ...provided,
      ...extra,
    };
  }

  /** Perform an HTTP request using the configured fetch implementation. */
  public fetch(input: RequestInfo | URL, init?: RequestInit): Promise<Response> {
    return this.fetchImpl(input, init);
  }

  public async webSocketUrl(path: string): Promise<string> {
    const token = await this.config.credentials?.getAccessToken?.();
    const separator = path.includes("?") ? "&" : "?";
    return `${this.webSocketBaseUrl}${path}${token ? `${separator}access_token=${encodeURIComponent(token)}` : ""}`;
  }

  public openWebSocket(url: string): WebSocket {
    return new this.webSocketImpl(url);
  }

  public async request(path: string, init: RequestInit = {}): Promise<Response> {
    const execute = async (tokenOverride?: string): Promise<Response> => {
      const headers = new Headers();
      if (init.body instanceof ArrayBuffer || init.body instanceof Uint8Array) {
        headers.set("Content-Type", "application/octet-stream");
      } else if (init.body !== undefined) {
        headers.set("Content-Type", "application/json");
      }
      const authHeaders = await this.headers({}, tokenOverride);
      for (const [key, value] of Object.entries(authHeaders)) headers.set(key, value);
      if (init.headers !== undefined) {
        for (const [key, value] of new Headers(init.headers)) headers.set(key, value);
      }
      const merged: Record<string, string> = {};
      for (const [key, value] of headers) {
        merged[canonicalHeaderName(key)] = value;
      }
      return this.fetchImpl(`${this.baseUrl}${path}`, { ...init, headers: merged });
    };
    let response = await execute();
    if (response.status === 401 && this.config.credentials?.refresh) {
      const refreshed = await this.config.credentials.refresh();
      response = await execute(refreshed);
    }
    return response;
  }

  public async json<T>(path: string, init: RequestInit = {}): Promise<T> {
    const response = await this.request(path, init);
    if (!response.ok) {
      throw await SdkRequestError.fromResponse(response);
    }
    return (await response.json()) as T;
  }
}

export class SdkRequestError extends Error {
  public constructor(
    public readonly status: number,
    message: string,
    public readonly code?: string,
  ) {
    super(message);
    this.name = "SdkRequestError";
  }

  public static async fromResponse(response: Response): Promise<SdkRequestError> {
    let message = `request failed with HTTP ${response.status}`;
    let code: string | undefined;
    try {
      const body = (await response.json()) as Record<string, unknown>;
      if (typeof body.error === "string") message = body.error;
      if (typeof body.code === "string") code = body.code;
    } catch {
      // Non-JSON error body; keep the status message.
    }
    return new SdkRequestError(response.status, message, code);
  }
}

function canonicalHeaderName(name: string): string {
  if (name === "authorization") return "Authorization";
  if (name === "content-type") return "Content-Type";
  return name;
}
