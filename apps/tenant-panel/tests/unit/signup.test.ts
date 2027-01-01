import { describe, expect, test } from "bun:test";
import {
  loadSignupOptions,
  recoverSignup,
  SignupError,
  signPendingTeamClaim,
  startSignup,
  verifyPendingTeamClaim,
  verifySignupEmailToken,
} from "../../src/lib/server/signup";

function testEnv(): NodeJS.ProcessEnv {
  return {
    TENANT_BETTER_AUTH_SECRET: "0123456789abcdef0123456789abcdef",
    TENANT_ENCRYPTION_KEY: "test-encryption-key-placeholder-at-least-32-chars",
    TENANT_BASE_URL: "https://panel.example.test",
    SAP_BASE_URL: "http://sap.example.test",
  };
}

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json" },
  });
}

describe("sign-up modes through the public API", () => {
  for (const mode of ["invite", "approval", "open", "closed"] as const) {
    test(`loads deployment mode ${mode}`, async () => {
      let requestedUrl = "";
      const options = await loadSignupOptions({
        env: testEnv(),
        fetchImpl: async (url) => {
          requestedUrl = url;
          return jsonResponse({
            mode,
            invite_required: mode === "invite",
          });
        },
      });
      expect(requestedUrl).toBe("http://sap.example.test/v1/signup");
      expect(options).toEqual({
        mode,
        inviteRequired: mode === "invite",
      });
    });
  }

  test("starts invite, open and approval sign-up with the public request body", async () => {
    for (const [mode, body] of [
      ["invite", { tenant_name: "Invited", email: "a@example.test", invite_token: "invite-token" }],
      ["open", { tenant_name: "Open", email: "b@example.test", invite_token: null }],
      ["approval", { tenant_name: "Approval", email: "c@example.test", invite_token: null }],
    ] as const) {
      let capturedBody: unknown;
      let capturedUrl = "";
      const result = await startSignup(
        {
          tenantName: body.tenant_name,
          email: body.email,
          inviteToken: body.invite_token ?? undefined,
        },
        {
          env: testEnv(),
          // The request must be accepted before panel storage is touched.
          db: {
            insert: () => ({
              values: () => ({
                returning: async () => [{ id: `intent-${mode}` }],
              }),
            }),
          } as never,
          fetchImpl: async (url, init) => {
            capturedUrl = url;
            capturedBody = JSON.parse(String(init?.body));
            return jsonResponse({ accepted: true }, 202);
          },
        },
      );
      expect(capturedUrl).toBe("http://sap.example.test/v1/signup");
      expect(capturedBody).toEqual(body);
      expect(result.intentId).toBe(`intent-${mode}`);
    }
  });

  test("reports closed sign-up from the public API without creating an intent", async () => {
    let wrote = false;
    await expect(
      startSignup(
        { tenantName: "Closed", email: "closed@example.test" },
        {
          env: testEnv(),
          db: {
            insert: () => {
              wrote = true;
              throw new Error("should not write");
            },
          } as never,
          fetchImpl: async () =>
            jsonResponse(
              { code: "signup_closed", message: "signup is closed" },
              403,
            ),
        },
      ),
    ).rejects.toThrow(SignupError);
    expect(wrote).toBe(false);
  });

  test("recovers a lost sign-up response via the public API", async () => {
    let captured: { url?: string; body?: unknown } = {};
    const result = await recoverSignup(
      { email: "Person@Example.Test" },
      {
        env: testEnv(),
        fetchImpl: async (url, init) => {
          captured = { url, body: JSON.parse(String(init?.body)) };
          return jsonResponse({ accepted: true }, 202);
        },
      },
    );
    expect(result).toEqual({ accepted: true });
    expect(captured.url).toBe("http://sap.example.test/v1/signup/recover");
    expect(captured.body).toEqual({ email: "person@example.test" });
  });

  test("confirmation reports pending approval without returning a credential", async () => {
    let wrote = false;
    const result = await verifySignupEmailToken("signup-token", {
      env: testEnv(),
      db: {
        insert: () => {
          wrote = true;
          throw new Error("should not stage pending team");
        },
      } as never,
      fetchImpl: async (url) => {
        expect(url).toBe(
          "http://sap.example.test/v1/email/verifications/confirm",
        );
        return jsonResponse({
          verified: true,
          purpose: "signup",
          tenant_id: "tenant-pending",
          contact_id: null,
          signup_status: "pending",
        });
      },
    });
    expect(result).toEqual({ kind: "pending", tenantId: "tenant-pending" });
    expect(wrote).toBe(false);
  });

  test("invalid confirmation tokens are rejected", async () => {
    const result = await verifySignupEmailToken("bad-token", {
      env: testEnv(),
      db: {} as never,
      fetchImpl: async () =>
        jsonResponse({ code: "request_failed", message: "invalid" }, 400),
    });
    expect(result).toEqual({ kind: "invalid" });
  });
});

describe("pending team claim tokens", () => {
  test("sign and verify with the configured key only", () => {
    const key = "test-encryption-key-placeholder-at-least-32-chars";
    const token = signPendingTeamClaim("pending-team-1", key);
    expect(verifyPendingTeamClaim(token, key)).toBe("pending-team-1");
    expect(verifyPendingTeamClaim(token, `${key}-other`)).toBeNull();
    expect(verifyPendingTeamClaim("pending-team-1.invalid", key)).toBeNull();
    expect(verifyPendingTeamClaim("missing-signature", key)).toBeNull();
  });
});
