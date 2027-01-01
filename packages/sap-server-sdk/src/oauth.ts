/**
 * OAuth client-credentials token acquisition for server SDK callers.
 *
 * Each helper returns the existing `CredentialProvider` function type so it can
 * be passed directly as `createSapClient({ credential }).credential`. Tokens are
 * cached until shortly before `expires_in` and refreshed once when SAP returns
 * 401 or when forced by the transport.
 */
import {
  SapApiError,
  SapConnectionError,
  type CredentialProvider,
  type FetchLike,
} from "./transport";

export type OAuthPrivateKeyAlgorithm =
  | "RS256"
  | "RS384"
  | "RS512"
  | "PS256"
  | "PS384"
  | "PS512"
  | "ES256"
  | "ES384";

interface OAuthCommonOptions {
  /** SAP base URL, used to derive `<baseUrl>/oauth/token` unless `tokenEndpoint` is set. */
  baseUrl?: string;
  /** Explicit token endpoint URL. */
  tokenEndpoint?: string;
  /** Requested space-delimited scopes, bounded by the client's allowed scopes. */
  scopes?: string[];
  fetch?: FetchLike;
  /** Renew this many seconds before expiry. Defaults to 60 seconds. */
  refreshLeewaySeconds?: number;
  /** Clock override for expiry tests. */
  now?: () => number;
}

export interface OAuthClientSecretOptions extends OAuthCommonOptions {
  clientId: string;
  clientSecret: string;
  /** `client_secret_basic` (default) or `client_secret_post`. */
  authMethod?: "client_secret_basic" | "client_secret_post";
}

export interface OAuthPrivateKeyJwtOptions extends OAuthCommonOptions {
  clientId: string;
  /** PKCS#8 PEM private key (RSA or EC P-256/P-384). */
  privateKeyPem: string;
  /** Algorithm used in the JWT header; must be in the client's allowed algorithms. */
  algorithm?: OAuthPrivateKeyAlgorithm;
  /** Key identifier registered on the OAuth client. */
  keyId: string;
  /** Assertion audience. Defaults to the token endpoint URL. */
  audience?: string;
}

export interface OAuthWorkloadOptions extends OAuthCommonOptions {
  clientId: string;
  /** Trusted workload OIDC token, or a provider that reads a fresh token. */
  workloadToken: string | (() => string | Promise<string>);
}

interface TokenEndpointResponse {
  access_token?: unknown;
  token_type?: unknown;
  expires_in?: unknown;
  scope?: unknown;
}

function tokenEndpointFrom(options: OAuthCommonOptions): string {
  if (options.tokenEndpoint) return options.tokenEndpoint;
  if (!options.baseUrl) throw new Error("baseUrl or tokenEndpoint is required");
  return `${options.baseUrl.replace(/\/$/, "")}/oauth/token`;
}

function scopeValue(scopes?: string[]): string | undefined {
  if (!scopes || scopes.length === 0) return undefined;
  return scopes.join(" ");
}

function base64Url(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
}

function base64UrlText(value: string): string {
  return base64Url(new TextEncoder().encode(value));
}

function decodePem(pem: string): Uint8Array<ArrayBuffer> {
  const body = pem
    .replace(/-----BEGIN [^-]+-----/g, "")
    .replace(/-----END [^-]+-----/g, "")
    .replace(/\s+/g, "");
  const binary = atob(body);
  const bytes = new Uint8Array(new ArrayBuffer(binary.length));
  for (let index = 0; index < binary.length; index++) {
    bytes[index] = binary.charCodeAt(index);
  }
  return bytes;
}

function algorithmParameters(algorithm: OAuthPrivateKeyAlgorithm): {
  importParams: RsaHashedImportParams | EcKeyImportParams;
  signParams: AlgorithmIdentifier | RsaPssParams | EcdsaParams;
  hash: string;
} {
  switch (algorithm) {
    case "RS256":
      return {
        importParams: { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
        signParams: { name: "RSASSA-PKCS1-v1_5" },
        hash: "SHA-256",
      };
    case "RS384":
      return {
        importParams: { name: "RSASSA-PKCS1-v1_5", hash: "SHA-384" },
        signParams: { name: "RSASSA-PKCS1-v1_5" },
        hash: "SHA-384",
      };
    case "RS512":
      return {
        importParams: { name: "RSASSA-PKCS1-v1_5", hash: "SHA-512" },
        signParams: { name: "RSASSA-PKCS1-v1_5" },
        hash: "SHA-512",
      };
    case "PS256":
      return {
        importParams: { name: "RSA-PSS", hash: "SHA-256" },
        signParams: { name: "RSA-PSS", saltLength: 32 },
        hash: "SHA-256",
      };
    case "PS384":
      return {
        importParams: { name: "RSA-PSS", hash: "SHA-384" },
        signParams: { name: "RSA-PSS", saltLength: 48 },
        hash: "SHA-384",
      };
    case "PS512":
      return {
        importParams: { name: "RSA-PSS", hash: "SHA-512" },
        signParams: { name: "RSA-PSS", saltLength: 64 },
        hash: "SHA-512",
      };
    case "ES256":
      return {
        importParams: { name: "ECDSA", namedCurve: "P-256" },
        signParams: { name: "ECDSA", hash: "SHA-256" },
        hash: "SHA-256",
      };
    case "ES384":
      return {
        importParams: { name: "ECDSA", namedCurve: "P-384" },
        signParams: { name: "ECDSA", hash: "SHA-384" },
        hash: "SHA-384",
      };
  }
}

async function tokenRequest(
  fetchImpl: FetchLike,
  endpoint: string,
  body: URLSearchParams,
  headers: Headers,
): Promise<{ accessToken: string; expiresIn: number }> {
  let response: Response;
  try {
    response = await fetchImpl(endpoint, {
      method: "POST",
      headers,
      body: body.toString(),
    });
  } catch (error) {
    throw new SapConnectionError("SAP token request could not be completed", error);
  }
  let payload: unknown = null;
  try {
    payload = await response.json();
  } catch {
    // Keep HTTP status if the token endpoint returned a non-JSON body.
  }
  if (!response.ok) {
    const error = (payload ?? {}) as Record<string, unknown>;
    const code = typeof error.error === "string" ? error.error : "token_request_failed";
    const message =
      typeof error.error_description === "string"
        ? error.error_description
        : typeof error.error === "string"
          ? error.error
          : `SAP token request failed with HTTP ${response.status}`;
    throw new SapApiError(response.status, code, message, null, payload);
  }
  const parsed = (payload ?? {}) as TokenEndpointResponse;
  if (typeof parsed.access_token !== "string" || parsed.access_token.length === 0) {
    throw new SapApiError(500, "invalid_token_response", "SAP token endpoint returned no access_token");
  }
  const expiresIn =
    typeof parsed.expires_in === "number" && Number.isFinite(parsed.expires_in)
      ? Math.max(0, parsed.expires_in)
      : 900;
  return { accessToken: parsed.access_token, expiresIn };
}

function cachedCredential(
  options: OAuthCommonOptions,
  acquire: (endpoint: string, fetchImpl: FetchLike) => Promise<{ accessToken: string; expiresIn: number }>,
): CredentialProvider {
  const endpoint = tokenEndpointFrom(options);
  const fetchImpl = options.fetch ?? globalThis.fetch;
  if (!fetchImpl) throw new Error("No fetch implementation available");
  const now = options.now ?? (() => Date.now());
  const leewayMs = (options.refreshLeewaySeconds ?? 60) * 1000;
  let cached: { token: string; expiresAt: number } | null = null;
  let inflight: Promise<string> | null = null;

  const load = async (): Promise<string> => {
    const result = await acquire(endpoint, fetchImpl);
    cached = {
      token: result.accessToken,
      expiresAt: now() + result.expiresIn * 1000,
    };
    return result.accessToken;
  };

  return async (forceRefresh = false) => {
    if (forceRefresh) cached = null;
    if (cached && now() < cached.expiresAt - leewayMs) return cached.token;
    if (inflight) return inflight;
    inflight = load().finally(() => {
      inflight = null;
    });
    return inflight;
  };
}

function formHeaders(extra?: Headers): Headers {
  const headers = new Headers(extra);
  headers.set("content-type", "application/x-www-form-urlencoded");
  return headers;
}

/** Acquires tokens with `client_secret_basic` or `client_secret_post`. */
export function createOAuthClientSecretCredential(
  options: OAuthClientSecretOptions,
): CredentialProvider {
  const authMethod = options.authMethod ?? "client_secret_basic";
  return cachedCredential(options, async (endpoint, fetchImpl) => {
    const body = new URLSearchParams({ grant_type: "client_credentials" });
    const scope = scopeValue(options.scopes);
    if (scope) body.set("scope", scope);
    const headers = formHeaders();
    if (authMethod === "client_secret_basic") {
      headers.set(
        "authorization",
        `Basic ${btoa(`${options.clientId}:${options.clientSecret}`)}`,
      );
    } else {
      body.set("client_id", options.clientId);
      body.set("client_secret", options.clientSecret);
    }
    return tokenRequest(fetchImpl, endpoint, body, headers);
  });
}

/** Acquires tokens with a signed `private_key_jwt` assertion (RS/PS/ES algorithms). */
export function createOAuthPrivateKeyJwtCredential(
  options: OAuthPrivateKeyJwtOptions,
): CredentialProvider {
  const algorithm = options.algorithm ?? "RS256";
  const params = algorithmParameters(algorithm);
  const endpoint = tokenEndpointFrom(options);
  let importedKey: Promise<CryptoKey> | null = null;
  const privateKey = () => {
    importedKey ??= crypto.subtle.importKey(
      "pkcs8",
      decodePem(options.privateKeyPem),
      params.importParams,
      false,
      ["sign"],
    );
    return importedKey;
  };
  const now = options.now ?? (() => Date.now());
  return cachedCredential(options, async (tokenEndpoint, fetchImpl) => {
    const issuedAt = Math.floor(now() / 1000);
    const header = { alg: algorithm, typ: "JWT", kid: options.keyId };
    const claims = {
      iss: options.clientId,
      sub: options.clientId,
      aud: options.audience ?? tokenEndpoint,
      iat: issuedAt,
      exp: issuedAt + 300,
      jti: crypto.randomUUID(),
    };
    const signingInput = `${base64UrlText(JSON.stringify(header))}.${base64UrlText(JSON.stringify(claims))}`;
    const signature = await crypto.subtle.sign(
      params.signParams,
      await privateKey(),
      new TextEncoder().encode(signingInput),
    );
    const assertion = `${signingInput}.${base64Url(new Uint8Array(signature))}`;
    const body = new URLSearchParams({
      grant_type: "client_credentials",
      client_id: options.clientId,
      client_assertion_type: "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
      client_assertion: assertion,
    });
    const scope = scopeValue(options.scopes);
    if (scope) body.set("scope", scope);
    return tokenRequest(fetchImpl, endpoint, body, formHeaders());
  });
}

/** Acquires tokens using a trusted cloud workload OIDC token. */
export function createOAuthWorkloadCredential(options: OAuthWorkloadOptions): CredentialProvider {
  return cachedCredential(options, async (endpoint, fetchImpl) => {
    const assertion =
      typeof options.workloadToken === "function"
        ? await options.workloadToken()
        : options.workloadToken;
    const body = new URLSearchParams({
      grant_type: "client_credentials",
      client_id: options.clientId,
      client_assertion_type: "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
      client_assertion: assertion,
    });
    const scope = scopeValue(options.scopes);
    if (scope) body.set("scope", scope);
    return tokenRequest(fetchImpl, endpoint, body, formHeaders());
  });
}
