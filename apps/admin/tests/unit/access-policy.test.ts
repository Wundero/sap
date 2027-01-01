import { describe, expect, test } from "bun:test";
import {
  effectiveRole,
  extractGroups,
  hasSecondFactor,
  inviteMatches,
  parseAllowedGroups,
} from "../../src/lib/access-policy";
import { highestRole, ROLE_SCOPES } from "../../src/lib/roles";
import {
  RecentAuthRequiredError,
  SecondFactorRequiredError,
  isRecentAuth,
  requireRecentAuth,
  requireSecondFactor,
} from "../../src/lib/recent-auth";

describe("panel roles and admin scopes", () => {
  test("maps each role to the admin scopes from #117", () => {
    expect(ROLE_SCOPES.viewer).toEqual(["read_only"]);
    expect(ROLE_SCOPES.billing).toEqual(["read_only", "billing"]);
    expect(ROLE_SCOPES.operator).toEqual(["read_only", "tenants", "settings"]);
    expect(ROLE_SCOPES.owner).toEqual(["full"]);
  });

  test("selects the highest role", () => {
    expect(highestRole(["viewer", "operator", null])).toBe("operator");
    expect(highestRole([null, undefined])).toBeNull();
  });

  test("parses group to role mappings and rejects invalid entries", () => {
    expect(parseAllowedGroups("sap-admins:owner, sap-viewers:viewer")).toEqual({
      "sap-admins": "owner",
      "sap-viewers": "viewer",
    });
    expect(parseAllowedGroups("")).toEqual({});
    expect(() => parseAllowedGroups("admins:root")).toThrow("unknown role");
    expect(() => parseAllowedGroups("admins")).toThrow("expected group:role");
  });
});

describe("panel authorization policy", () => {
  const groupRoles = {
    "sap-admins": "owner" as const,
    "sap-ops": "operator" as const,
    "sap-viewers": "viewer" as const,
  };

  test("extracts groups from array and comma-separated claims", () => {
    expect(extractGroups({ groups: ["sap-ops", "sap-viewers"] }, "groups")).toEqual([
      "sap-ops",
      "sap-viewers",
    ]);
    expect(extractGroups({ groups: "sap-ops, sap-viewers" }, "groups")).toEqual([
      "sap-ops",
      "sap-viewers",
    ]);
  });

  test("group members derive their role from current group config", () => {
    const member = {
      role: "operator",
      source: "group",
      status: "active",
      groups: ["sap-ops"],
    };
    expect(effectiveRole(member, groupRoles)).toBe("operator");
    expect(effectiveRole(member, { "sap-admins": "owner" })).toBeNull();
  });

  test("explicit owner and invite roles survive group changes", () => {
    expect(
      effectiveRole(
        { role: "owner", source: "first_owner", status: "active", groups: [] },
        groupRoles,
      ),
    ).toBe("owner");
    expect(
      effectiveRole(
        {
          role: "billing",
          source: "invite",
          status: "active",
          groups: ["sap-viewers"],
        },
        groupRoles,
      ),
    ).toBe("billing");
    expect(
      effectiveRole(
        { role: "owner", source: "first_owner", status: "revoked", groups: [] },
        groupRoles,
      ),
    ).toBeNull();
  });

  test("invites match exact identity or email and only once", () => {
    const identity = {
      issuer: "https://idp.example",
      subject: "user-1",
      email: "User@Example.test",
    };
    const base = { role: "viewer", acceptedAt: null, revokedAt: null };
    expect(
      inviteMatches(
        { ...base, email: null, issuer: identity.issuer, subject: "user-1" },
        identity,
      ),
    ).toBe(true);
    expect(
      inviteMatches(
        { ...base, email: "user@example.test", issuer: null, subject: null },
        identity,
      ),
    ).toBe(true);
    expect(
      inviteMatches(
        { ...base, email: "user@example.test", issuer: null, subject: null },
        { ...identity, email: "other@example.test" },
      ),
    ).toBe(false);
    expect(
      inviteMatches(
        {
          ...base,
          email: null,
          issuer: identity.issuer,
          subject: "user-1",
          acceptedAt: new Date(),
        },
        identity,
      ),
    ).toBe(false);
  });

  test("second factor detection uses amr, acr and boolean claims", () => {
    const policy = { amrValues: ["mfa", "otp"], acrValues: [] };
    expect(hasSecondFactor({ amr: ["pwd", "mfa"] }, policy)).toBe(true);
    expect(hasSecondFactor({ amr: "otp" }, policy)).toBe(true);
    expect(hasSecondFactor({ acr: "urn:example:mfa" }, policy)).toBe(true);
    expect(hasSecondFactor({ mfa: true }, policy)).toBe(true);
    expect(hasSecondFactor({ amr: ["pwd"] }, policy)).toBe(false);
  });
});

describe("recent auth and second factor enforcement", () => {
  test("requires a recent sign-in for sensitive actions", () => {
    const now = 1_700_000_000_000;
    expect(isRecentAuth(now - 30_000, 300, now)).toBe(true);
    expect(isRecentAuth(now - 301_000, 300, now)).toBe(false);
    expect(() => requireRecentAuth(now - 301_000, 300, now)).toThrow(
      RecentAuthRequiredError,
    );
  });

  test("requires an MFA-verified session after the verification time", () => {
    const createdAt = new Date("2026-01-01T10:00:00Z");
    const verifiedAt = new Date("2026-01-01T10:00:01Z");
    expect(() =>
      requireSecondFactor(
        { mfaVerified: true, mfaVerifiedAt: verifiedAt, sessionCreatedAt: createdAt },
        true,
      ),
    ).not.toThrow();
    expect(() =>
      requireSecondFactor(
        {
          mfaVerified: true,
          mfaVerifiedAt: verifiedAt,
          sessionCreatedAt: new Date("2026-01-01T09:00:00Z"),
        },
        true,
      ),
    ).toThrow(SecondFactorRequiredError);
    expect(() =>
      requireSecondFactor(
        { mfaVerified: false, mfaVerifiedAt: null, sessionCreatedAt: createdAt },
        true,
      ),
    ).toThrow(SecondFactorRequiredError);
  });
});
