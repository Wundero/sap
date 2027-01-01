import { describe, expect, test } from "bun:test";
import {
  AdminCredentialMissingError,
  readCredentialMap,
  selectAdminCredential,
} from "../../src/lib/server/credentials-policy";
import { createAdminClientForRole } from "../../src/lib/server/admin-client-core";
import {
  CrossSiteRequestError,
  assertSameOrigin,
  isSameOriginRequest,
} from "../../src/lib/server/origin";
import { configuredProviderLabels, readAdminEnv } from "../../src/lib/server/env";

function env(overrides: Record<string, string> = {}): NodeJS.ProcessEnv {
  return {
    ADMIN_BETTER_AUTH_SECRET: "0123456789abcdef0123456789abcdef",
    ADMIN_BASE_URL: "https://admin.example.test",
    ...overrides,
  };
}

describe("role-scoped SAP admin credentials", () => {
  test("selects only the credential for the signed-in role", () => {
    const source = {
      SAP_ADMIN_CREDENTIAL_VIEWER: "viewer-key",
      SAP_ADMIN_CREDENTIAL_BILLING: "billing-key",
      SAP_ADMIN_CREDENTIAL_OPERATOR: "operator-key",
      SAP_ADMIN_CREDENTIAL_OWNER: "owner-key",
    };
    const credentials = readCredentialMap(source);
    expect(selectAdminCredential("viewer", credentials)).toBe("viewer-key");
    expect(selectAdminCredential("billing", credentials)).toBe("billing-key");
    expect(selectAdminCredential("operator", credentials)).toBe("operator-key");
    expect(selectAdminCredential("owner", credentials)).toBe("owner-key");
  });

  test("fails closed instead of falling back to another role", () => {
    const credentials = readCredentialMap({
      SAP_ADMIN_CREDENTIAL_OWNER: "owner-key",
    });
    expect(() => selectAdminCredential("viewer", credentials)).toThrow(
      AdminCredentialMissingError,
    );
    expect(() =>
      createAdminClientForRole({
        baseUrl: "http://sap.internal:8080",
        credentials,
        role: "viewer",
        actor: "viewer-1",
      }),
    ).toThrow(AdminCredentialMissingError);
  });
});

describe("server admin client seam", () => {
  test("uses the generated admin SDK with role credential and reported actor server-side", async () => {
    let captured: { url?: string; headers?: Headers; method?: string } = {};
    const client = createAdminClientForRole({
      baseUrl: "http://sap.internal:8080/",
      credentials: {
        viewer: "viewer-secret",
        owner: "owner-secret",
      },
      role: "owner",
      actor: "owner-subject-1",
      fetchImpl: async (input, init) => {
        captured = {
          url: input,
          headers: new Headers(init?.headers),
          method: init?.method,
        };
        return new Response(
          JSON.stringify({ tenants: [], next_cursor: null }),
          { status: 200, headers: { "content-type": "application/json" } },
        );
      },
    });
    const result = await client.listTenants({ query: { limit: 5 } });
    expect(result).toEqual({ tenants: [], next_cursor: null });
    expect(captured.url).toBe(
      "http://sap.internal:8080/v1/admin/tenants?limit=5",
    );
    expect(captured.method).toBe("GET");
    expect(captured.headers?.get("authorization")).toBe("Bearer owner-secret");
    expect(captured.headers?.get("x-sap-actor")).toBe("owner-subject-1");
    expect(captured.headers?.get("authorization")).not.toContain(
      "viewer-secret",
    );
    expect(captured.url).not.toContain("owner-secret");
  });
});

describe("cross-site request checks", () => {
  const base = "https://admin.example.test";
  test("accepts same-origin unsafe requests and rejects cross-site or missing origin", () => {
    expect(
      isSameOriginRequest(
        { method: "POST", headers: new Headers({ Origin: base }) },
        base,
      ),
    ).toBe(true);
    expect(
      isSameOriginRequest(
        {
          method: "POST",
          headers: new Headers({ Referer: `${base}/settings` }),
        },
        base,
      ),
    ).toBe(true);
    expect(
      isSameOriginRequest(
        { method: "POST", headers: new Headers({ Origin: "https://evil.test" }) },
        base,
      ),
    ).toBe(false);
    expect(
      isSameOriginRequest({ method: "POST", headers: new Headers() }, base),
    ).toBe(false);
    expect(isSameOriginRequest({ method: "GET", headers: new Headers() }, base)).toBe(
      true,
    );
    expect(() =>
      assertSameOrigin(
        {
          method: "DELETE",
          headers: new Headers({ Origin: "https://evil.test" }),
        },
        base,
      ),
    ).toThrow(CrossSiteRequestError);
  });
});

describe("admin environment and security headers", () => {
  test("configures OIDC and SAML together with secure cookies in production", () => {
    const parsed = readAdminEnv(
      env({
        NODE_ENV: "production",
        ADMIN_OIDC_ISSUER: "https://idp.example.test",
        ADMIN_OIDC_CLIENT_ID: "sap-admin",
        ADMIN_SAML_METADATA_URL: "https://idp.example.test/metadata",
        ADMIN_ALLOWED_GROUPS: "sap-admins:owner,sap-viewers:viewer",
      }),
    );
    expect(parsed.cookieSecure).toBe(true);
    expect(configuredProviderLabels(parsed).map((p) => p.providerId)).toEqual([
      "oidc",
      "saml",
    ]);
  });

  test("rejects a short auth secret", () => {
    expect(() =>
      readAdminEnv(
        env({
          ADMIN_BETTER_AUTH_SECRET: "short",
        }),
      ),
    ).toThrow("at least 32 characters");
  });

  test("sets a restrictive content security policy", async () => {
    const { securityHeaders } = await import("../../next.config");
    const csp = securityHeaders.find(
      (header) => header.key === "Content-Security-Policy",
    )?.value;
    expect(csp).toContain("default-src 'self'");
    expect(csp).toContain("frame-ancestors 'none'");
    expect(csp).toContain("object-src 'none'");
    expect(csp).toContain("base-uri 'self'");
    expect(csp).not.toContain("default-src *");
    const keys = securityHeaders.map((header) => header.key);
    expect(keys).toContain("X-Content-Type-Options");
    expect(keys).toContain("X-Frame-Options");
    expect(keys).toContain("Referrer-Policy");
  });
});
