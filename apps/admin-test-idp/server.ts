import { createHash, createSign, randomBytes, createPublicKey } from "node:crypto";
import { inflateRawSync } from "node:zlib";
import * as saml from "samlify";
import { loadDevCredentials } from "./dev-fixtures";

const PORT = Number(process.env.IDP_PORT ?? 8090);
const PUBLIC_URL = (process.env.IDP_PUBLIC_URL ?? `http://localhost:${PORT}`).replace(/\/+$/, "");
const INTERNAL_URL = (process.env.IDP_INTERNAL_URL ?? PUBLIC_URL).replace(/\/+$/, "");
const ADMIN_BASE_URL = (process.env.ADMIN_BASE_URL ?? "http://localhost:3001").replace(/\/+$/, "");
const OIDC_CLIENT_ID = process.env.IDP_OIDC_CLIENT_ID ?? "sap-admin";
const OIDC_CLIENT_SECRET = process.env.IDP_OIDC_CLIENT_SECRET ?? "test-secret";
const SAML_ENTITY_ID = `${PUBLIC_URL}/saml`;

const { privateKey, certificate } = loadDevCredentials();

interface Persona {
  id: string;
  email: string;
  name: string;
  groups: string[];
  mfa: boolean;
}

const personas: Persona[] = [
  { id: "owner-1", email: "owner@example.test", name: "Owner Example", groups: ["sap-admins"], mfa: false },
  { id: "owner-mfa-1", email: "owner-mfa@example.test", name: "Owner MFA Example", groups: ["sap-admins"], mfa: true },
  { id: "viewer-1", email: "viewer@example.test", name: "Viewer Example", groups: ["sap-viewers"], mfa: false },
  { id: "billing-1", email: "billing@example.test", name: "Billing Example", groups: ["sap-billing"], mfa: false },
  { id: "operator-1", email: "operator@example.test", name: "Operator Example", groups: ["sap-ops"], mfa: false },
  { id: "outsider-1", email: "outsider@example.test", name: "Outsider Example", groups: ["contractors"], mfa: false },
];

function base64url(value: Buffer | string): string {
  return Buffer.from(value).toString("base64url");
}

function escapeHtml(value: string): string {
  return value
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

function escapeXml(value: string): string {
  return escapeHtml(value);
}

function randomId(prefix: string): string {
  return `${prefix}${randomBytes(16).toString("hex")}`;
}

const jwk = {
  ...createPublicKey(privateKey).export({ format: "jwk" }),
  kid: "sap-admin-test-idp",
  alg: "RS256",
  use: "sig",
};

function signJwt(payload: Record<string, unknown>): string {
  const header = { alg: "RS256", typ: "JWT", kid: jwk.kid };
  const signingInput = `${base64url(JSON.stringify(header))}.${base64url(JSON.stringify(payload))}`;
  const signer = createSign("RSA-SHA256");
  signer.update(signingInput);
  return `${signingInput}.${signer.sign(privateKey).toString("base64url")}`;
}

interface PendingRequest {
  kind: "oidc" | "saml";
  redirectUri?: string;
  state?: string;
  nonce?: string;
  codeChallenge?: string;
  codeChallengeMethod?: string;
  acsUrl?: string;
  samlRequestId?: string;
  spEntityId?: string;
  relayState?: string;
  expiresAt: number;
}

const requests = new Map<string, PendingRequest>();
const codes = new Map<string, { persona: Persona; request: PendingRequest; expiresAt: number }>();
const accessTokens = new Map<string, { persona: Persona; expiresAt: number }>();

function pruneExpired(): void {
  const now = Date.now();
  for (const [key, value] of requests) if (value.expiresAt < now) requests.delete(key);
  for (const [key, value] of codes) if (value.expiresAt < now) codes.delete(key);
  for (const [key, value] of accessTokens) if (value.expiresAt < now) accessTokens.delete(key);
}

function allowedRedirect(uri: string): boolean {
  try {
    const parsed = new URL(uri);
    return parsed.origin === new URL(ADMIN_BASE_URL).origin;
  } catch {
    return false;
  }
}

function pickerHtml(title: string, action: string, requestId: string): string {
  const buttons = personas
    .map(
      (persona) =>
        `<button type="submit" name="personaId" value="${escapeHtml(persona.id)}">${escapeHtml(persona.name)} (${escapeHtml(persona.groups.join(", "))}${persona.mfa ? ", MFA" : ""})</button>`,
    )
    .join("\n");
  return `<!doctype html><html lang="en"><head><meta charset="utf-8"><title>${escapeHtml(title)}</title></head>
<body><h1>SAP Admin test identity provider</h1><p>Choose a test identity for ${escapeHtml(title)}.</p>
<form method="post" action="${escapeHtml(action)}"><input type="hidden" name="requestId" value="${escapeHtml(requestId)}">${buttons}</form>
<p>This local test IdP is not for production.</p></body></html>`;
}

function personaById(id: string): Persona | undefined {
  return personas.find((persona) => persona.id === id);
}

function oidcClaims(persona: Persona): Record<string, unknown> {
  return {
    sub: persona.id,
    email: persona.email,
    email_verified: true,
    name: persona.name,
    groups: persona.groups,
    amr: persona.mfa ? ["mfa", "pwd"] : ["pwd"],
    acr: persona.mfa ? "urn:mfa" : "urn:password",
  };
}

function samlResponseXml(input: {
  responseId: string;
  assertionId: string;
  inResponseTo: string;
  destination: string;
  audience: string;
  issuer: string;
  persona: Persona;
  now: Date;
}): string {
  const { responseId, assertionId, inResponseTo, destination, audience, issuer, persona, now } = input;
  const issueInstant = now.toISOString();
  const notBefore = new Date(now.getTime() - 60_000).toISOString();
  const notOnOrAfter = new Date(now.getTime() + 300_000).toISOString();
  const attribute = (name: string, values: string[]) =>
    `<saml:Attribute Name="${escapeXml(name)}">${values
      .map(
        (value) =>
          `<saml:AttributeValue xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" xsi:type="xs:string">${escapeXml(value)}</saml:AttributeValue>`,
      )
      .join("")}</saml:Attribute>`;
  const attributes = [
    attribute("email", [persona.email]),
    attribute("displayName", [persona.name]),
    attribute("groups", persona.groups),
    attribute("amr", persona.mfa ? ["mfa", "pwd"] : ["pwd"]),
    attribute("acr", [persona.mfa ? "urn:mfa" : "urn:password"]),
    attribute("mfa", [persona.mfa ? "true" : "false"]),
  ].join("");
  const authnContext = persona.mfa
    ? "urn:oasis:names:tc:SAML:2.0:ac:classes:TimeSyncToken"
    : "urn:oasis:names:tc:SAML:2.0:ac:classes:PasswordProtectedTransport";
  return `<samlp:Response xmlns:samlp="urn:oasis:names:tc:SAML:2.0:protocol" xmlns:saml="urn:oasis:names:tc:SAML:2.0:assertion" ID="${responseId}" Version="2.0" IssueInstant="${issueInstant}" Destination="${escapeXml(destination)}" InResponseTo="${escapeXml(inResponseTo)}"><saml:Issuer>${escapeXml(issuer)}</saml:Issuer><samlp:Status><samlp:StatusCode Value="urn:oasis:names:tc:SAML:2.0:status:Success"/></samlp:Status><saml:Assertion xmlns:xs="http://www.w3.org/2001/XMLSchema" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance" ID="${assertionId}" Version="2.0" IssueInstant="${issueInstant}"><saml:Issuer>${escapeXml(issuer)}</saml:Issuer><saml:Subject><saml:NameID Format="urn:oasis:names:tc:SAML:1.1:nameid-format:persistent">${escapeXml(persona.id)}</saml:NameID><saml:SubjectConfirmation Method="urn:oasis:names:tc:SAML:2.0:cm:bearer"><saml:SubjectConfirmationData NotOnOrAfter="${notOnOrAfter}" Recipient="${escapeXml(destination)}" InResponseTo="${escapeXml(inResponseTo)}"/></saml:SubjectConfirmation></saml:Subject><saml:Conditions NotBefore="${notBefore}" NotOnOrAfter="${notOnOrAfter}"><saml:AudienceRestriction><saml:Audience>${escapeXml(audience)}</saml:Audience></saml:AudienceRestriction></saml:Conditions><saml:AuthnStatement AuthnInstant="${issueInstant}" SessionIndex="${assertionId}"><saml:AuthnContext><saml:AuthnContextClassRef>${authnContext}</saml:AuthnContextClassRef></saml:AuthnContext></saml:AuthnStatement><saml:AttributeStatement>${attributes}</saml:AttributeStatement></saml:Assertion></samlp:Response>`;
}

function parseAuthnRequest(request: string): {
  id: string;
  acsUrl: string;
  spEntityId: string;
} | null {
  let xml: string;
  try {
    xml = inflateRawSync(Buffer.from(request, "base64")).toString("utf8");
  } catch {
    return null;
  }
  const id = /\bID="([^"]+)"/.exec(xml)?.[1];
  const acsUrl = /\bAssertionConsumerServiceURL="([^"]+)"/.exec(xml)?.[1];
  const spEntityId = /<(?:\w+:)?Issuer[^>]*>([^<]+)</.exec(xml)?.[1];
  if (!id || !acsUrl || !spEntityId) return null;
  return { id, acsUrl, spEntityId };
}

const samlIdp = saml.IdentityProvider({
  entityID: SAML_ENTITY_ID,
  signingCert: certificate,
  privateKey,
  nameIDFormat: ["urn:oasis:names:tc:SAML:1.1:nameid-format:persistent"],
  singleSignOnService: [
    {
      Binding: "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-Redirect",
      Location: `${PUBLIC_URL}/saml/sso`,
    },
  ],
  wantAuthnRequestsSigned: false,
});

const samlMetadata = samlIdp.getMetadata();

async function jsonResponse(data: unknown, status = 200): Promise<Response> {
  return new Response(JSON.stringify(data), {
    status,
    headers: { "Content-Type": "application/json", "Cache-Control": "no-store" },
  });
}

async function handleOidcAuthorize(url: URL): Promise<Response> {
  const clientId = url.searchParams.get("client_id");
  const redirectUri = url.searchParams.get("redirect_uri");
  const state = url.searchParams.get("state") ?? undefined;
  const nonce = url.searchParams.get("nonce") ?? undefined;
  const codeChallenge = url.searchParams.get("code_challenge") ?? undefined;
  const codeChallengeMethod = url.searchParams.get("code_challenge_method") ?? undefined;
  if (url.searchParams.get("response_type") !== "code") {
    return new Response("unsupported response_type", { status: 400 });
  }
  if (clientId !== OIDC_CLIENT_ID) {
    return new Response("unknown client_id", { status: 400 });
  }
  if (!redirectUri || !allowedRedirect(redirectUri)) {
    return new Response("invalid redirect_uri", { status: 400 });
  }
  pruneExpired();
  const requestId = randomId("req_");
  requests.set(requestId, {
    kind: "oidc",
    redirectUri,
    state,
    nonce,
    codeChallenge,
    codeChallengeMethod,
    expiresAt: Date.now() + 300_000,
  });
  return new Response(pickerHtml("OIDC sign-in", "/authorize/decision", requestId), {
    headers: { "Content-Type": "text/html; charset=utf-8" },
  });
}

async function handleOidcDecision(request: Request): Promise<Response> {
  const body = new URLSearchParams(await request.text());
  const requestId = body.get("requestId") ?? "";
  const personaId = body.get("personaId") ?? "";
  const pending = requests.get(requestId);
  const persona = personaById(personaId);
  if (!pending || pending.kind !== "oidc" || !persona || !pending.redirectUri) {
    return new Response("unknown or expired sign-in request", { status: 400 });
  }
  requests.delete(requestId);
  const code = randomId("code_");
  codes.set(code, { persona, request: pending, expiresAt: Date.now() + 120_000 });
  const redirect = new URL(pending.redirectUri);
  redirect.searchParams.set("code", code);
  if (pending.state) redirect.searchParams.set("state", pending.state);
  return Response.redirect(redirect.toString(), 302);
}

async function handleOidcToken(request: Request): Promise<Response> {
  const body = new URLSearchParams(await request.text());
  let clientId = body.get("client_id");
  let clientSecret = body.get("client_secret");
  const authorization = request.headers.get("authorization");
  if (authorization?.startsWith("Basic ")) {
    const decoded = Buffer.from(authorization.slice(6), "base64").toString("utf8");
    const separator = decoded.indexOf(":");
    clientId = decoded.slice(0, separator);
    clientSecret = decoded.slice(separator + 1);
  }
  if (
    clientId !== OIDC_CLIENT_ID ||
    clientSecret !== OIDC_CLIENT_SECRET
  ) {
    return jsonResponse({ error: "invalid_client" }, 401);
  }
  if (body.get("grant_type") !== "authorization_code") {
    return jsonResponse({ error: "unsupported_grant_type" }, 400);
  }
  const code = body.get("code") ?? "";
  const stored = codes.get(code);
  if (!stored || stored.expiresAt < Date.now()) {
    return jsonResponse({ error: "invalid_grant" }, 400);
  }
  const redirectUri = body.get("redirect_uri");
  if (redirectUri && redirectUri !== stored.request.redirectUri) {
    return jsonResponse({ error: "invalid_grant" }, 400);
  }
  if (stored.request.codeChallenge) {
    const verifier = body.get("code_verifier") ?? "";
    const digest = createHash("sha256").update(verifier).digest("base64url");
    if (digest !== stored.request.codeChallenge) {
      return jsonResponse({ error: "invalid_grant" }, 400);
    }
  }
  codes.delete(code);
  const now = Math.floor(Date.now() / 1000);
  const claims = oidcClaims(stored.persona);
  const idToken = signJwt({
    iss: PUBLIC_URL,
    aud: OIDC_CLIENT_ID,
    iat: now,
    exp: now + 600,
    ...(stored.request.nonce ? { nonce: stored.request.nonce } : {}),
    ...claims,
  });
  const accessToken = randomId("at_");
  accessTokens.set(accessToken, {
    persona: stored.persona,
    expiresAt: Date.now() + 600_000,
  });
  return jsonResponse({
    access_token: accessToken,
    token_type: "Bearer",
    expires_in: 600,
    scope: "openid profile email",
    id_token: idToken,
  });
}

async function handleOidcUserinfo(request: Request): Promise<Response> {
  const authorization = request.headers.get("authorization");
  const token = authorization?.startsWith("Bearer ") ? authorization.slice(7) : "";
  const stored = accessTokens.get(token);
  if (!stored || stored.expiresAt < Date.now()) {
    return jsonResponse({ error: "invalid_token" }, 401);
  }
  return jsonResponse(oidcClaims(stored.persona));
}

async function handleSamlSso(url: URL): Promise<Response> {
  const request = url.searchParams.get("SAMLRequest");
  const relayState = url.searchParams.get("RelayState") ?? undefined;
  if (!request) return new Response("missing SAMLRequest", { status: 400 });
  const parsed = parseAuthnRequest(request);
  if (!parsed || !allowedRedirect(parsed.acsUrl)) {
    return new Response("invalid SAMLRequest", { status: 400 });
  }
  pruneExpired();
  const requestId = randomId("req_");
  requests.set(requestId, {
    kind: "saml",
    acsUrl: parsed.acsUrl,
    samlRequestId: parsed.id,
    spEntityId: parsed.spEntityId,
    relayState,
    expiresAt: Date.now() + 300_000,
  });
  return new Response(pickerHtml("SAML sign-in", "/saml/sso/decision", requestId), {
    headers: { "Content-Type": "text/html; charset=utf-8" },
  });
}

async function handleSamlDecision(request: Request): Promise<Response> {
  const body = new URLSearchParams(await request.text());
  const requestId = body.get("requestId") ?? "";
  const personaId = body.get("personaId") ?? "";
  const pending = requests.get(requestId);
  const persona = personaById(personaId);
  if (
    !pending ||
    pending.kind !== "saml" ||
    !persona ||
    !pending.acsUrl ||
    !pending.samlRequestId ||
    !pending.spEntityId
  ) {
    return new Response("unknown or expired sign-in request", { status: 400 });
  }
  requests.delete(requestId);
  const sp = saml.ServiceProvider({
    entityID: pending.spEntityId,
    wantAssertionsSigned: true,
    assertionConsumerService: [
      {
        Binding: "urn:oasis:names:tc:SAML:2.0:bindings:HTTP-POST",
        Location: pending.acsUrl,
      },
    ],
  });
  const now = new Date();
  const responseId = randomId("_resp");
  const assertionId = randomId("_assert");
  const response = await samlIdp.createLoginResponse(
    sp,
    { extract: { request: { id: pending.samlRequestId } } },
    "post",
    { email: persona.email },
    () => ({
      id: responseId,
      context: samlResponseXml({
        responseId,
        assertionId,
        inResponseTo: pending.samlRequestId ?? "",
        destination: pending.acsUrl ?? "",
        audience: pending.spEntityId ?? "",
        issuer: SAML_ENTITY_ID,
        persona,
        now,
      }),
    }),
  );
  const samlResponse = "context" in response ? response.context : "";
  const form = `<form method="post" action="${escapeHtml(pending.acsUrl)}"><input type="hidden" name="SAMLResponse" value="${escapeHtml(samlResponse)}">${pending.relayState ? `<input type="hidden" name="RelayState" value="${escapeHtml(pending.relayState)}">` : ""}<noscript><button type="submit">Continue</button></noscript></form><script>document.forms[0].submit()</script>`;
  return new Response(form, {
    headers: { "Content-Type": "text/html; charset=utf-8" },
  });
}

const server = Bun.serve({
  port: PORT,
  hostname: "0.0.0.0",
  async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    if (url.pathname === "/health") return jsonResponse({ status: "ok" });
    if (url.pathname === "/.well-known/openid-configuration") {
      return jsonResponse({
        issuer: PUBLIC_URL,
        authorization_endpoint: `${PUBLIC_URL}/authorize`,
        token_endpoint: `${INTERNAL_URL}/token`,
        userinfo_endpoint: `${INTERNAL_URL}/userinfo`,
        jwks_uri: `${INTERNAL_URL}/jwks`,
        response_types_supported: ["code"],
        subject_types_supported: ["public"],
        id_token_signing_alg_values_supported: ["RS256"],
        scopes_supported: ["openid", "profile", "email"],
        token_endpoint_auth_methods_supported: [
          "client_secret_basic",
          "client_secret_post",
        ],
        code_challenge_methods_supported: ["S256"],
      });
    }
    if (url.pathname === "/jwks") return jsonResponse({ keys: [jwk] });
    if (url.pathname === "/authorize") return handleOidcAuthorize(url);
    if (url.pathname === "/authorize/decision" && request.method === "POST") {
      return handleOidcDecision(request);
    }
    if (url.pathname === "/token" && request.method === "POST") {
      return handleOidcToken(request);
    }
    if (url.pathname === "/userinfo") return handleOidcUserinfo(request);
    if (url.pathname === "/metadata") {
      return new Response(samlMetadata, {
        headers: { "Content-Type": "application/samlmetadata+xml" },
      });
    }
    if (url.pathname === "/saml/sso") return handleSamlSso(url);
    if (url.pathname === "/saml/sso/decision" && request.method === "POST") {
      return handleSamlDecision(request);
    }
    return new Response("not found", { status: 404 });
  },
});

console.log(`admin test IdP listening on :${server.port}`);
