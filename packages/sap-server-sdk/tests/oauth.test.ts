import { describe, expect, test } from "bun:test";
import { createHash, createHmac } from "node:crypto";

import {
  createOAuthAwsRoleCredential,
  createOAuthClientSecretCredential,
  createOAuthPrivateKeyJwtCredential,
  createOAuthWorkloadCredential,
  createSapClient,
  OAUTH_AWS_STS_ASSERTION_TYPE,
} from "../src/index";

function expectedAwsStsAuthorization(
  accessKeyId: string,
  secretAccessKey: string,
  sessionToken: string,
  region: string,
  host: string,
  timestamp: string,
): string {
  const date = timestamp.slice(0, 8);
  const body = "Action=GetCallerIdentity&Version=2011-06-15";
  const headers: Record<string, string> = {
    "content-type": "application/x-www-form-urlencoded",
    host,
    "x-amz-date": timestamp,
    "x-amz-security-token": sessionToken,
  };
  const names = Object.keys(headers).sort();
  const canonicalHeaders = names.map((name) => `${name}:${headers[name]}\n`).join("");
  const signedHeaders = names.join(";");
  const sha256 = (value: string) => createHash("sha256").update(value).digest("hex");
  const canonicalRequest = [
    "POST",
    "/",
    "",
    canonicalHeaders,
    signedHeaders,
    sha256(body),
  ].join("\n");
  const scope = `${date}/${region}/sts/aws4_request`;
  const stringToSign = [
    "AWS4-HMAC-SHA256",
    timestamp,
    scope,
    sha256(canonicalRequest),
  ].join("\n");
  let key: Buffer = createHmac("sha256", `AWS4${secretAccessKey}`).update(date).digest();
  key = createHmac("sha256", key).update(region).digest();
  key = createHmac("sha256", key).update("sts").digest();
  key = createHmac("sha256", key).update("aws4_request").digest();
  const signature = createHmac("sha256", key).update(stringToSign).digest("hex");
  return `AWS4-HMAC-SHA256 Credential=${accessKeyId}/${scope}, SignedHeaders=${signedHeaders}, Signature=${signature}`;
}

function json(status: number, body: unknown): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

function base64Url(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replaceAll("=", "");
}

function base64UrlDecode(value: string): Uint8Array<ArrayBuffer> {
  const padded = value.replaceAll("-", "+").replaceAll("_", "/") + "=".repeat((4 - (value.length % 4)) % 4);
  const binary = atob(padded);
  const bytes = new Uint8Array(new ArrayBuffer(binary.length));
  for (let index = 0; index < binary.length; index++) bytes[index] = binary.charCodeAt(index);
  return bytes;
}

function decodeJwtPart(value: string): Record<string, unknown> {
  return JSON.parse(new TextDecoder().decode(base64UrlDecode(value))) as Record<string, unknown>;
}

function toPem(der: ArrayBuffer, label: string): string {
  const bytes = new Uint8Array(der);
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  const lines = btoa(binary).match(/.{1,64}/g) ?? [];
  return `-----BEGIN ${label}-----\n${lines.join("\n")}\n-----END ${label}-----`;
}

describe("OAuth client credentials", () => {
  test("secret client uses Basic auth, caches, renews near expiry, and supports forced refresh", async () => {
    let now = 0;
    let calls = 0;
    const requests: Array<{ auth: string | null; body: string }> = [];
    const credential = createOAuthClientSecretCredential({
      baseUrl: "https://sap.example.com/",
      clientId: "client-1",
      clientSecret: "secret-1",
      scopes: ["jobs:read", "live:use"],
      now: () => now,
      fetch: async (url, init) => {
        calls++;
        expect(url).toBe("https://sap.example.com/oauth/token");
        const headers = new Headers(init?.headers);
        requests.push({ auth: headers.get("authorization"), body: String(init?.body) });
        return json(200, {
          access_token: `token-${calls}`,
          token_type: "Bearer",
          expires_in: 900,
          scope: "jobs:read live:use",
        });
      },
    });
    expect(await credential()).toBe("token-1");
    expect(await credential()).toBe("token-1");
    expect(calls).toBe(1);
    expect(requests[0]?.auth).toBe(`Basic ${btoa("client-1:secret-1")}`);
    const params = new URLSearchParams(requests[0]?.body);
    expect(params.get("grant_type")).toBe("client_credentials");
    expect(params.get("scope")).toBe("jobs:read live:use");
    expect(params.get("client_secret")).toBeNull();

    now = 850_000;
    expect(await credential()).toBe("token-2");
    expect(calls).toBe(2);
    expect(await credential(true)).toBe("token-3");
    expect(calls).toBe(3);
  });

  test("secret client supports client_secret_post", async () => {
    let bodySeen = "";
    let authSeen: string | null = null;
    const credential = createOAuthClientSecretCredential({
      tokenEndpoint: "https://sap.example.com/custom/token",
      clientId: "client-2",
      clientSecret: "secret-2",
      authMethod: "client_secret_post",
      fetch: async (url, init) => {
        expect(url).toBe("https://sap.example.com/custom/token");
        const headers = new Headers(init?.headers);
        authSeen = headers.get("authorization");
        bodySeen = String(init?.body);
        return json(200, { access_token: "token-post", expires_in: 900 });
      },
    });
    expect(await credential()).toBe("token-post");
    expect(authSeen).toBeNull();
    const params = new URLSearchParams(bodySeen);
    expect(params.get("client_id")).toBe("client-2");
    expect(params.get("client_secret")).toBe("secret-2");
  });

  test("sap client refreshes an OAuth token once on 401 and retries a GET", async () => {
    let tokenCalls = 0;
    const apiAuth: string[] = [];
    const credential = createOAuthClientSecretCredential({
      baseUrl: "https://sap.example.com",
      clientId: "client-3",
      clientSecret: "secret-3",
      fetch: async (url) => {
        if (url.endsWith("/oauth/token")) {
          tokenCalls++;
          return json(200, { access_token: `api-token-${tokenCalls}`, expires_in: 900 });
        }
        return json(400, { error: "unused" });
      },
    });
    const client = createSapClient({
      baseUrl: "https://sap.example.com",
      credential,
      fetch: async (input, init) => {
        const headers = new Headers(init?.headers);
        apiAuth.push(headers.get("authorization") ?? "");
        if (String(input).endsWith("/v1/recordings")) {
          if (apiAuth.length === 1) return json(401, { error: "unauthorized" });
          return json(200, { items: [], next_cursor: null });
        }
        return json(404, { error: "not found" });
      },
    });
    const page = await client.recordings.list();
    expect(page).toEqual({ items: [], next_cursor: null });
    expect(apiAuth).toEqual(["Bearer api-token-1", "Bearer api-token-2"]);
    expect(tokenCalls).toBe(2);
  });

  test("private_key_jwt signs RS256 assertions and caches the issued token", async () => {
    const keys = await crypto.subtle.generateKey(
      {
        name: "RSASSA-PKCS1-v1_5",
        modulusLength: 2048,
        publicExponent: new Uint8Array([1, 0, 1]),
        hash: "SHA-256",
      },
      true,
      ["sign", "verify"],
    );
    const pem = toPem(await crypto.subtle.exportKey("pkcs8", keys.privateKey), "PRIVATE KEY");
    let calls = 0;
    const credential = createOAuthPrivateKeyJwtCredential({
      baseUrl: "https://sap.example.com",
      clientId: "pk-client",
      keyId: "key-1",
      privateKeyPem: pem,
      algorithm: "RS256",
      scopes: ["jobs:read"],
      now: () => 1_700_000_000_000,
      fetch: async (url, init) => {
        calls++;
        expect(url).toBe("https://sap.example.com/oauth/token");
        const params = new URLSearchParams(String(init?.body));
        expect(params.get("client_id")).toBe("pk-client");
        expect(params.get("client_assertion_type")).toBe(
          "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
        );
        const assertion = params.get("client_assertion") ?? "";
        const [headerPart, payloadPart, signaturePart] = assertion.split(".");
        expect(headerPart).toBeTruthy();
        expect(payloadPart).toBeTruthy();
        expect(signaturePart).toBeTruthy();
        const header = decodeJwtPart(headerPart!);
        expect(header.alg).toBe("RS256");
        expect(header.kid).toBe("key-1");
        const claims = decodeJwtPart(payloadPart!);
        expect(claims.iss).toBe("pk-client");
        expect(claims.sub).toBe("pk-client");
        expect(claims.aud).toBe("https://sap.example.com/oauth/token");
        expect(claims.jti).toBeTruthy();
        expect(Number(claims.exp)).toBeGreaterThan(Number(claims.iat));
        const verified = await crypto.subtle.verify(
          { name: "RSASSA-PKCS1-v1_5" },
          keys.publicKey,
          base64UrlDecode(signaturePart!),
          new TextEncoder().encode(`${headerPart}.${payloadPart}`),
        );
        expect(verified).toBe(true);
        return json(200, { access_token: "pk-token", expires_in: 900 });
      },
    });
    expect(await credential()).toBe("pk-token");
    expect(await credential()).toBe("pk-token");
    expect(calls).toBe(1);
  });

  test("private_key_jwt signs ES256 assertions", async () => {
    const keys = await crypto.subtle.generateKey(
      { name: "ECDSA", namedCurve: "P-256" },
      true,
      ["sign", "verify"],
    );
    const pem = toPem(await crypto.subtle.exportKey("pkcs8", keys.privateKey), "PRIVATE KEY");
    const credential = createOAuthPrivateKeyJwtCredential({
      baseUrl: "https://sap.example.com",
      clientId: "ec-client",
      keyId: "ec-key",
      privateKeyPem: pem,
      algorithm: "ES256",
      fetch: async (_url, init) => {
        const params = new URLSearchParams(String(init?.body));
        const assertion = params.get("client_assertion") ?? "";
        const [headerPart, payloadPart, signaturePart] = assertion.split(".");
        expect(decodeJwtPart(headerPart!).alg).toBe("ES256");
        expect(decodeJwtPart(headerPart!).kid).toBe("ec-key");
        const verified = await crypto.subtle.verify(
          { name: "ECDSA", hash: "SHA-256" },
          keys.publicKey,
          base64UrlDecode(signaturePart!),
          new TextEncoder().encode(`${headerPart}.${payloadPart}`),
        );
        expect(verified).toBe(true);
        return json(200, { access_token: "ec-token", expires_in: 900 });
      },
    });
    expect(await credential()).toBe("ec-token");
  });

  test("workload credential uses the external OIDC token and refreshes when cached token expires", async () => {
    let now = 0;
    let workloadToken = "workload-token-1";
    let tokenCalls = 0;
    const assertions: string[] = [];
    const credential = createOAuthWorkloadCredential({
      baseUrl: "https://sap.example.com",
      clientId: "workload-client",
      workloadToken: async () => workloadToken,
      scopes: ["jobs:read"],
      now: () => now,
      fetch: async (url, init) => {
        tokenCalls++;
        expect(url).toBe("https://sap.example.com/oauth/token");
        const params = new URLSearchParams(String(init?.body));
        expect(params.get("grant_type")).toBe("client_credentials");
        expect(params.get("client_id")).toBe("workload-client");
        expect(params.get("client_assertion_type")).toBe(
          "urn:ietf:params:oauth:client-assertion-type:jwt-bearer",
        );
        assertions.push(params.get("client_assertion") ?? "");
        return json(200, { access_token: `sap-token-${tokenCalls}`, expires_in: 900 });
      },
    });
    expect(await credential()).toBe("sap-token-1");
    expect(await credential()).toBe("sap-token-1");
    expect(tokenCalls).toBe(1);
    expect(assertions).toEqual(["workload-token-1"]);

    now = 850_000;
    workloadToken = "workload-token-2";
    expect(await credential()).toBe("sap-token-2");
    expect(assertions).toEqual(["workload-token-1", "workload-token-2"]);
  });


  test("aws role credential signs STS GetCallerIdentity, caches, and refreshes credentials", async () => {
    let now = 1_700_000_000_000;
    let calls = 0;
    let credentialCalls = 0;
    let credentials = {
      accessKeyId: "TESTEXAMPLEACCESSKEY",
      secretAccessKey: "secret-access-key-1",
      sessionToken: "session-token-1",
    };
    const assertions: Array<{
      authorization: string;
      headers: Record<string, string>;
    }> = [];
    const credential = createOAuthAwsRoleCredential({
      baseUrl: "https://sap.example.com",
      clientId: "aws-role-client",
      region: "us-east-1",
      credentials: async () => {
        credentialCalls++;
        return credentials;
      },
      scopes: ["jobs:read", "live:use"],
      now: () => now,
      fetch: async (url, init) => {
        calls++;
        expect(url).toBe("https://sap.example.com/oauth/token");
        const params = new URLSearchParams(String(init?.body));
        expect(params.get("grant_type")).toBe("client_credentials");
        expect(params.get("client_id")).toBe("aws-role-client");
        expect(params.get("client_assertion_type")).toBe(OAUTH_AWS_STS_ASSERTION_TYPE);
        expect(params.get("scope")).toBe("jobs:read live:use");
        expect(params.has("client_secret")).toBe(false);
        const bodyText = String(init?.body);
        expect(bodyText).not.toContain("secret-access-key");
        // The temporary session token is part of the signed assertion, never an unsigned field.
        const assertion = JSON.parse(params.get("client_assertion") ?? "{}") as {
          authorization: string;
          headers: Record<string, string>;
        };
        const timestamp = calls === 1 ? "20231114T221320Z" : "20231114T222730Z";
        expect(assertion.headers["x-amz-date"]).toBe(timestamp);
        expect(assertion.headers["x-amz-security-token"]).toBe(credentials.sessionToken);
        expect(assertion.headers.host).toBeUndefined();
        expect(assertion.authorization).toBe(
          expectedAwsStsAuthorization(
            credentials.accessKeyId,
            credentials.secretAccessKey,
            credentials.sessionToken,
            "us-east-1",
            "sts.us-east-1.amazonaws.com",
            timestamp,
          ),
        );
        assertions.push(assertion);
        return json(200, {
          access_token: `aws-token-${calls}`,
          token_type: "Bearer",
          expires_in: 900,
        });
      },
    });
    expect(await credential()).toBe("aws-token-1");
    expect(await credential()).toBe("aws-token-1");
    expect(calls).toBe(1);
    expect(credentialCalls).toBe(1);

    now += 850_000;
    credentials = {
      accessKeyId: "ASIANEWACCESSKEY",
      secretAccessKey: "secret-access-key-2",
      sessionToken: "session-token-2",
    };
    expect(await credential()).toBe("aws-token-2");
    expect(calls).toBe(2);
    expect(credentialCalls).toBe(2);
    expect(assertions[1]!.headers["x-amz-security-token"]).toBe("session-token-2");
    expect(await credential(true)).toBe("aws-token-3");
    expect(calls).toBe(3);
  });

  test("aws role credential derives partition STS hosts and supports an explicit host", async () => {
    let seenToken = "";
    const credential = createOAuthAwsRoleCredential({
      baseUrl: "https://sap.example.com",
      clientId: "aws-cn-client",
      region: "cn-north-1",
      partition: "aws-cn",
      credentials: {
        accessKeyId: "ASIACNACCESSKEY",
        secretAccessKey: "cn-secret",
        sessionToken: "cn-token",
      },
      now: () => 1_700_000_000_000,
      fetch: async (_url, init) => {
        const params = new URLSearchParams(String(init?.body));
        const assertion = JSON.parse(params.get("client_assertion") ?? "{}") as {
          authorization: string;
          headers: Record<string, string>;
        };
        seenToken = assertion.headers["x-amz-security-token"] ?? "";
        expect(assertion.authorization).toBe(
          expectedAwsStsAuthorization(
            "ASIACNACCESSKEY",
            "cn-secret",
            "cn-token",
            "cn-north-1",
            "sts.cn-north-1.amazonaws.com.cn",
            "20231114T221320Z",
          ),
        );
        return json(200, { access_token: "cn-token-response", expires_in: 900 });
      },
    });
    expect(await credential()).toBe("cn-token-response");
    expect(seenToken).toBe("cn-token");

    let overrideAuthorization = "";
    const override = createOAuthAwsRoleCredential({
      tokenEndpoint: "https://sap.example.com/oauth/token",
      clientId: "aws-override-client",
      region: "us-east-1",
      stsHost: "sts.internal.example:8443",
      credentials: {
        accessKeyId: "ASIAOVERRIDEKEY",
        secretAccessKey: "override-secret",
        sessionToken: "override-token",
      },
      now: () => 1_700_000_000_000,
      fetch: async (_url, init) => {
        const params = new URLSearchParams(String(init?.body));
        const assertion = JSON.parse(params.get("client_assertion") ?? "{}") as {
          authorization: string;
        };
        overrideAuthorization = assertion.authorization;
        return json(200, { access_token: "override-token-response", expires_in: 900 });
      },
    });
    expect(await override()).toBe("override-token-response");
    expect(overrideAuthorization).toBe(
      expectedAwsStsAuthorization(
        "ASIAOVERRIDEKEY",
        "override-secret",
        "override-token",
        "us-east-1",
        "sts.internal.example:8443",
        "20231114T221320Z",
      ),
    );
  });

  test("token endpoint errors surface as SapApiError", async () => {
    const credential = createOAuthClientSecretCredential({
      baseUrl: "https://sap.example.com",
      clientId: "client-4",
      clientSecret: "wrong",
      fetch: async () =>
        json(401, {
          error: "invalid_client",
          error_description: "invalid client secret",
        }),
    });
    await expect(credential()).rejects.toMatchObject({
      status: 401,
      code: "invalid_client",
      message: "invalid client secret",
    });
  });
});
