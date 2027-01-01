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

export type OAuthAwsPartition =
  | "aws"
  | "aws-cn"
  | "aws-us-gov"
  | "aws-iso"
  | "aws-iso-b"
  | "aws-iso-e"
  | "aws-iso-f";

export interface OAuthAwsRoleCredentials {
  accessKeyId: string;
  secretAccessKey: string;
  sessionToken: string;
}

export interface OAuthAwsRoleOptions extends OAuthCommonOptions {
  /** sap `aws_role` OAuth client id mapped to the exact IAM role ARN. */
  clientId: string;
  /** AWS region of the assumed role's STS endpoint. */
  region: string;
  /** AWS partition used to derive the default STS host. Defaults to `aws`. */
  partition?: OAuthAwsPartition;
  /** Explicit STS host used for signing, matching SAP's configured endpoint. */
  stsHost?: string;
  /** Temporary STS credentials, or a provider returning fresh credentials. */
  credentials:
    | OAuthAwsRoleCredentials
    | (() => OAuthAwsRoleCredentials | Promise<OAuthAwsRoleCredentials>);
}

/** Client assertion type for SigV4-signed AWS STS GetCallerIdentity requests. */
export const OAUTH_AWS_STS_ASSERTION_TYPE =
  "urn:sap:oauth:client-assertion-type:aws-sigv4-sts";
const AWS_STS_GET_CALLER_IDENTITY_BODY = "Action=GetCallerIdentity&Version=2011-06-15";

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

function utf8(value: string): Uint8Array<ArrayBuffer> {
  const encoded = new TextEncoder().encode(value);
  const bytes = new Uint8Array(new ArrayBuffer(encoded.length));
  bytes.set(encoded);
  return bytes;
}

async function sha256Hex(value: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", utf8(value));
  return bytesToHex(new Uint8Array(digest));
}

function bytesToHex(bytes: Uint8Array): string {
  let output = "";
  for (const byte of bytes) output += byte.toString(16).padStart(2, "0");
  return output;
}

async function hmacSha256(key: Uint8Array, value: string): Promise<Uint8Array<ArrayBuffer>> {
  const keyBytes = new Uint8Array(new ArrayBuffer(key.length));
  keyBytes.set(key);
  const cryptoKey = await crypto.subtle.importKey(
    "raw",
    keyBytes,
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const signature = await crypto.subtle.sign("HMAC", cryptoKey, utf8(value));
  const bytes = new Uint8Array(new ArrayBuffer(signature.byteLength));
  bytes.set(new Uint8Array(signature));
  return bytes;
}

function awsPartitionSuffix(partition: OAuthAwsPartition): string {
  switch (partition) {
    case "aws":
    case "aws-us-gov":
      return "amazonaws.com";
    case "aws-cn":
      return "amazonaws.com.cn";
    case "aws-iso":
      return "c2s.ic.gov";
    case "aws-iso-b":
      return "sc2s.sgov.gov";
    case "aws-iso-e":
      return "cloud.adc-e.uk";
    case "aws-iso-f":
      return "csp.hci.ic.gov";
  }
}

function awsStsHost(options: OAuthAwsRoleOptions): string {
  if (options.stsHost) return options.stsHost;
  return `sts.${options.region}.${awsPartitionSuffix(options.partition ?? "aws")}`;
}

function amzDate(seconds: number): string {
  const iso = new Date(seconds * 1000).toISOString();
  return `${iso.slice(0, 19).replaceAll("-", "").replaceAll(":", "")}Z`;
}

async function signAwsStsAssertion(
  credentials: OAuthAwsRoleCredentials,
  region: string,
  host: string,
  nowSeconds: number,
): Promise<string> {
  const timestamp = amzDate(nowSeconds);
  const date = timestamp.slice(0, 8);
  const contentType = "application/x-www-form-urlencoded";
  const lowerHeaders: Record<string, string> = {
    "content-type": contentType,
    host,
    "x-amz-date": timestamp,
    "x-amz-security-token": credentials.sessionToken,
  };
  const names = Object.keys(lowerHeaders).sort();
  const canonicalHeaders = names
    .map((name) => `${name}:${lowerHeaders[name]}\n`)
    .join("");
  const signedHeaders = names.join(";");
  const canonicalRequest = [
    "POST",
    "/",
    "",
    canonicalHeaders,
    signedHeaders,
    await sha256Hex(AWS_STS_GET_CALLER_IDENTITY_BODY),
  ].join("\n");
  const scope = `${date}/${region}/sts/aws4_request`;
  const stringToSign = [
    "AWS4-HMAC-SHA256",
    timestamp,
    scope,
    await sha256Hex(canonicalRequest),
  ].join("\n");
  let key = await hmacSha256(utf8(`AWS4${credentials.secretAccessKey}`), date);
  key = await hmacSha256(key, region);
  key = await hmacSha256(key, "sts");
  key = await hmacSha256(key, "aws4_request");
  const signature = bytesToHex(await hmacSha256(key, stringToSign));
  const authorization = `AWS4-HMAC-SHA256 Credential=${credentials.accessKeyId}/${scope}, SignedHeaders=${signedHeaders}, Signature=${signature}`;
  return JSON.stringify({
    authorization,
    headers: {
      "content-type": contentType,
      "x-amz-date": timestamp,
      "x-amz-security-token": credentials.sessionToken,
    },
  });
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


/**
 * Acquires SAP tokens for an AWS IAM role client by signing a short-lived
 * `GetCallerIdentity` request with temporary STS credentials. The service is
 * responsible for assuming the role and supplying fresh temporary credentials.
 */
export function createOAuthAwsRoleCredential(options: OAuthAwsRoleOptions): CredentialProvider {
  const now = options.now ?? (() => Date.now());
  const host = awsStsHost(options);
  return cachedCredential(options, async (endpoint, fetchImpl) => {
    const credentials =
      typeof options.credentials === "function"
        ? await options.credentials()
        : options.credentials;
    if (
      !credentials.accessKeyId ||
      !credentials.secretAccessKey ||
      !credentials.sessionToken
    ) {
      throw new Error("AWS role credentials require accessKeyId, secretAccessKey, and sessionToken");
    }
    const assertion = await signAwsStsAssertion(
      credentials,
      options.region,
      host,
      Math.floor(now() / 1000),
    );
    const body = new URLSearchParams({
      grant_type: "client_credentials",
      client_id: options.clientId,
      client_assertion_type: OAUTH_AWS_STS_ASSERTION_TYPE,
      client_assertion: assertion,
    });
    const scope = scopeValue(options.scopes);
    if (scope) body.set("scope", scope);
    return tokenRequest(fetchImpl, endpoint, body, formHeaders());
  });
}
