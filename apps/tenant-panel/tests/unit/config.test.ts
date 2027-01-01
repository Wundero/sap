import { describe, expect, test } from "bun:test";
import { panelConfig, panelThemeStyle } from "../../src/config/panel";
import {
  configuredOidcProvider,
  readTenantEnv,
} from "../../src/lib/server/env";
import {
  CrossSiteRequestError,
  assertSameOrigin,
  isSameOriginRequest,
} from "../../src/lib/server/origin";

function env(overrides: Record<string, string> = {}): NodeJS.ProcessEnv {
  return {
    TENANT_BETTER_AUTH_SECRET: "0123456789abcdef0123456789abcdef",
    TENANT_ENCRYPTION_KEY: "test-encryption-key-placeholder-at-least-32-chars",
    TENANT_BASE_URL: "https://panel.example.test",
    ...overrides,
  };
}

describe("panel branding config", () => {
  test("keeps name, logo, colours, links and navigation in one config", () => {
    expect(panelConfig.name.length).toBeGreaterThan(0);
    expect(panelConfig.shortName.length).toBeGreaterThan(0);
    expect(panelConfig.logoUrl === null || panelConfig.logoUrl.startsWith("http")).toBe(true);
    expect(panelConfig.colors.primary).toMatch(/^#[0-9a-fA-F]{6}$/);
    expect(panelConfig.colors.background).toMatch(/^#[0-9a-fA-F]{6}$/);
    expect(panelConfig.colors.foreground).toMatch(/^#[0-9a-fA-F]{6}$/);
    expect(panelConfig.colors.muted).toMatch(/^#[0-9a-fA-F]{6}$/);
    expect(panelConfig.links.docs).toBeTruthy();
    expect(panelConfig.nav.length).toBeGreaterThan(0);
    for (const item of panelConfig.nav) {
      expect(item.href.startsWith("/")).toBe(true);
      expect(item.label.length).toBeGreaterThan(0);
    }
    for (const item of panelConfig.teamNav) {
      expect(item.slug.length).toBeGreaterThan(0);
      expect(item.label.length).toBeGreaterThan(0);
    }
  });

  test("maps config colours to theme variables without touching globals", () => {
    const style = panelThemeStyle({
      ...panelConfig,
      colors: {
        primary: "#123456",
        background: "#ffffff",
        foreground: "#000000",
        muted: "#777777",
      },
    }) as Record<string, string>;
    expect(style["--primary"]).toBe("#123456");
    expect(style["--background"]).toBe("#ffffff");
    expect(style["--foreground"]).toBe("#000000");
    expect(style["--muted-foreground"]).toBe("#777777");
  });
});

describe("tenant panel environment and security", () => {
  test("parses optional OIDC alongside secure defaults", () => {
    const parsed = readTenantEnv(
      env({
        NODE_ENV: "production",
        TENANT_OIDC_ISSUER: "https://idp.example.test",
        TENANT_OIDC_CLIENT_ID: "tenant-panel",
      }),
    );
    expect(parsed.cookieSecure).toBe(true);
    expect(parsed.oidc?.discoveryUrl).toBe(
      "https://idp.example.test/.well-known/openid-configuration",
    );
    expect(configuredOidcProvider(parsed)?.providerId).toBe("oidc");
  });

  test("rejects missing or short secrets and malformed base URLs", () => {
    expect(() => readTenantEnv(env({ TENANT_BETTER_AUTH_SECRET: "short" }))).toThrow(
      "at least 32 characters",
    );
    expect(() => readTenantEnv(env({ TENANT_ENCRYPTION_KEY: "short" }))).toThrow(
      "at least 32 characters",
    );
    expect(() => readTenantEnv(env({ TENANT_BASE_URL: "ftp://panel.test" }))).toThrow(
      "http or https",
    );
    expect(() =>
      readTenantEnv(env({ TENANT_OIDC_ISSUER: "https://idp.example.test" })),
    ).toThrow("set together");
  });

  test("rejects cross-site mutations", () => {
    const base = "https://panel.example.test";
    expect(
      isSameOriginRequest(
        { method: "POST", headers: new Headers({ Origin: base }) },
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
    expect(() =>
      assertSameOrigin(
        { method: "DELETE", headers: new Headers({ Origin: "https://evil.test" }) },
        base,
      ),
    ).toThrow(CrossSiteRequestError);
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
    expect(securityHeaders.map((header) => header.key)).toContain(
      "X-Content-Type-Options",
    );
  });
});
