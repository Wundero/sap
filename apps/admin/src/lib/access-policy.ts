import {
  highestRole,
  isPanelRole,
  type PanelRole,
} from "./roles";

export interface MemberPolicyRecord {
  role: string;
  source: string;
  status: string;
  groups: string[];
}

export interface InvitePolicyRecord {
  email: string | null;
  issuer: string | null;
  subject: string | null;
  role: string;
  acceptedAt: Date | string | null;
  revokedAt: Date | string | null;
}

export interface IdentityClaims {
  issuer: string;
  subject: string;
  email: string;
}

export function parseAllowedGroups(value: string | undefined): Record<string, PanelRole> {
  const mapping: Record<string, PanelRole> = {};
  if (!value?.trim()) return mapping;
  for (const entry of value.split(",")) {
    const trimmed = entry.trim();
    if (!trimmed) continue;
    const separator = trimmed.lastIndexOf(":");
    if (separator <= 0 || separator === trimmed.length - 1) {
      throw new Error(
        `Invalid ADMIN_ALLOWED_GROUPS entry "${trimmed}": expected group:role`,
      );
    }
    const group = trimmed.slice(0, separator).trim();
    const role = trimmed.slice(separator + 1).trim();
    if (!group) {
      throw new Error(`Invalid ADMIN_ALLOWED_GROUPS entry "${trimmed}": empty group`);
    }
    if (!isPanelRole(role)) {
      throw new Error(
        `Invalid ADMIN_ALLOWED_GROUPS entry "${trimmed}": unknown role "${role}"`,
      );
    }
    mapping[group] = role;
  }
  return mapping;
}

export function normalizeGroupValues(value: unknown): string[] {
  const raw = Array.isArray(value) ? value : [value];
  const groups: string[] = [];
  for (const entry of raw) {
    if (typeof entry !== "string") continue;
    const parts = entry.includes(",") ? entry.split(",") : [entry];
    for (const part of parts) {
      const trimmed = part.trim();
      if (trimmed && !groups.includes(trimmed)) groups.push(trimmed);
    }
  }
  return groups;
}

export function extractGroups(
  claims: Record<string, unknown>,
  claimName: string,
): string[] {
  return normalizeGroupValues(claims[claimName]);
}

export function groupRoleFor(
  groups: readonly string[],
  groupRoles: Record<string, PanelRole>,
): PanelRole | null {
  return highestRole(groups.map((group) => groupRoles[group] ?? null));
}

export function effectiveRole(
  member: MemberPolicyRecord,
  groupRoles: Record<string, PanelRole>,
): PanelRole | null {
  if (member.status !== "active") return null;
  const groupRole = groupRoleFor(member.groups, groupRoles);
  if (member.source === "group") return groupRole;
  const explicit = isPanelRole(member.role) ? member.role : null;
  if (member.source !== "first_owner" && member.source !== "invite") return groupRole;
  if (member.source === "first_owner") return highestRole([explicit ?? "owner", groupRole]);
  return highestRole([explicit, groupRole]);
}

export function inviteMatches(
  invite: InvitePolicyRecord,
  identity: IdentityClaims,
): boolean {
  if (invite.acceptedAt || invite.revokedAt) return false;
  const issuer = invite.issuer?.trim();
  const subject = invite.subject?.trim();
  const email = invite.email?.trim().toLowerCase();
  if (!issuer && !subject && !email) return false;
  if (!issuer && subject) return false;
  if (issuer && issuer !== identity.issuer.trim()) return false;
  if (subject && subject !== identity.subject.trim()) return false;
  if (email && email !== identity.email.trim().toLowerCase()) return false;
  if (!issuer && !email) return false;
  return true;
}

export function emailMatches(memberEmail: string, email: string): boolean {
  return memberEmail.trim().toLowerCase() === email.trim().toLowerCase();
}

export interface MfaPolicy {
  amrValues: string[];
  acrValues: string[];
  claim?: string;
}

function claimStrings(value: unknown): string[] {
  if (typeof value === "string") {
    return value
      .split(/[,\s]+/)
      .map((part) => part.trim())
      .filter(Boolean);
  }
  if (Array.isArray(value)) {
    return value.flatMap((entry) => claimStrings(entry));
  }
  return [];
}

export function hasSecondFactor(
  claims: Record<string, unknown>,
  policy: MfaPolicy,
): boolean {
  const amr = new Set(
    claimStrings(claims.amr).map((value) => value.toLowerCase()),
  );
  const acceptedAmr = new Set(
    policy.amrValues.map((value) => value.trim().toLowerCase()).filter(Boolean),
  );
  for (const method of amr) {
    if (acceptedAmr.has(method)) return true;
  }
  const acrValues = claimStrings(claims.acr);
  const acceptedAcr = new Set(
    policy.acrValues.map((value) => value.trim()).filter(Boolean),
  );
  for (const acr of acrValues) {
    if (acceptedAcr.has(acr) || /mfa|multi[-_ ]?factor/i.test(acr)) return true;
  }
  const booleanClaim = claims.mfa;
  if (booleanClaim === true || booleanClaim === "true" || booleanClaim === "1") {
    return true;
  }
  if (policy.claim) {
    const custom = claims[policy.claim];
    if (custom === true || custom === "true" || custom === "1") return true;
  }
  return false;
}
