import { describe, expect, test } from "bun:test";
import {
  decryptCredential,
  encryptCredential,
} from "../../src/lib/server/crypto";
import {
  canManageApps,
  canManageBilling,
  canManageTeam,
  hashToken,
  isTeamRole,
  normalizeEmail,
  TEAM_ROLES,
} from "../../src/lib/server/teams";

const key = "test-encryption-key-placeholder-at-least-32-chars";

describe("tenant credential encryption", () => {
  test("round-trips server-side and never stores plaintext", () => {
    const credential = "tenant-credential-placeholder-value";
    const encrypted = encryptCredential(credential, key);
    expect(encrypted).not.toContain(credential);
    expect(encrypted.startsWith("v1.")).toBe(true);
    expect(decryptCredential(encrypted, key)).toBe(credential);
  });

  test("uses a fresh IV for each encryption and fails with the wrong key", () => {
    const first = encryptCredential("credential-a", key);
    const second = encryptCredential("credential-a", key);
    expect(first).not.toBe(second);
    expect(() =>
      decryptCredential(
        first,
        "different-encryption-key-placeholder-at-least-32-chars",
      ),
    ).toThrow();
    expect(() => decryptCredential("not-a-payload", key)).toThrow();
  });
});

describe("team roles", () => {
  test("supports owner, developer and billing roles", () => {
    expect([...TEAM_ROLES]).toEqual(["owner", "developer", "billing"]);
    expect(isTeamRole("owner")).toBe(true);
    expect(isTeamRole("developer")).toBe(true);
    expect(isTeamRole("billing")).toBe(true);
    expect(isTeamRole("viewer")).toBe(false);
  });

  test("restricts management permissions by role", () => {
    expect(canManageTeam("owner")).toBe(true);
    expect(canManageTeam("developer")).toBe(false);
    expect(canManageTeam("billing")).toBe(false);
    expect(canManageApps("owner")).toBe(true);
    expect(canManageApps("developer")).toBe(true);
    expect(canManageApps("billing")).toBe(false);
    expect(canManageBilling("owner")).toBe(true);
    expect(canManageBilling("billing")).toBe(true);
    expect(canManageBilling("developer")).toBe(false);
  });

  test("normalizes emails and hashes invite tokens", () => {
    expect(normalizeEmail("  Person@Example.Test ")).toBe("person@example.test");
    const hash = hashToken("ti_placeholder");
    expect(hash).toHaveLength(64);
    expect(hash).not.toContain("ti_placeholder");
  });
});
