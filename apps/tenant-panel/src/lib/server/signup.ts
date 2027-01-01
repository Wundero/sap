import "server-only";

import { createHmac, timingSafeEqual } from "node:crypto";

import { and, eq, gt, isNull, sql } from "drizzle-orm";
import { SapApiError } from "@sam-audio/server-sdk";
import { getDb, type TenantDatabase } from "./db";
import { readTenantEnv } from "./env";
import { pendingTeam, signupIntent } from "./schema";
import { createUnassignedSapClient, type SapFetch } from "./sap";
import { normalizeEmail, stagePendingTeam } from "./teams";
import type { SignupModeView } from "../types";

export type SignupErrorCode = "signup_closed" | "signup_failed" | "invalid_request";

export class SignupError extends Error {
  constructor(
    readonly code: SignupErrorCode,
    message: string,
  ) {
    super(message);
    this.name = "SignupError";
  }
}

export async function loadSignupOptions(
  options: { fetchImpl?: SapFetch; env?: NodeJS.ProcessEnv } = {},
): Promise<SignupModeView> {
  const client = createUnassignedSapClient(options);
  const result = await client.signup.options();
  return { mode: result.mode, inviteRequired: result.invite_required };
}

export async function startSignup(
  input: { tenantName: string; email: string; inviteToken?: string | null },
  options: {
    db?: TenantDatabase;
    fetchImpl?: SapFetch;
    env?: NodeJS.ProcessEnv;
  } = {},
): Promise<{ intentId: string; email: string }> {
  const tenantName = input.tenantName.trim();
  const email = normalizeEmail(input.email);
  if (!tenantName || tenantName.length > 200) {
    throw new SignupError("invalid_request", "Enter a tenant name");
  }
  if (!email || !email.includes("@")) {
    throw new SignupError("invalid_request", "Enter a valid email address");
  }
  const inviteToken = input.inviteToken?.trim() || undefined;
  const client = createUnassignedSapClient(options);
  try {
    await client.signup.start({
      tenant_name: tenantName,
      email,
      invite_token: inviteToken ?? null,
    });
  } catch (error) {
    if (error instanceof SapApiError) {
      if (error.code === "signup_closed" || error.status === 403) {
        throw new SignupError(
          "signup_closed",
          "Public sign-up is closed on this deployment.",
        );
      }
      throw new SignupError("signup_failed", error.message);
    }
    throw error;
  }
  const db = options.db ?? getDb();
  const expiresAt = new Date(Date.now() + 60 * 60 * 1000);
  const [intent] = await db
    .insert(signupIntent)
    .values({ email, tenantName, expiresAt })
    .returning({ id: signupIntent.id });
  return { intentId: intent!.id, email };
}

export async function recoverSignup(
  input: { email: string },
  options: { fetchImpl?: SapFetch; env?: NodeJS.ProcessEnv } = {},
): Promise<{ accepted: true }> {
  const email = normalizeEmail(input.email);
  if (!email || !email.includes("@")) {
    throw new SignupError("invalid_request", "Enter a valid email address");
  }
  const client = createUnassignedSapClient(options);
  try {
    await client.signup.recover({ email });
  } catch (error) {
    if (error instanceof SapApiError) {
      throw new SignupError("signup_failed", error.message);
    }
    throw error;
  }
  return { accepted: true };
}

export type SignupVerificationResult =
  | {
      kind: "active";
      tenantId: string;
      pendingTeamId: string;
      email: string | null;
      tenantName: string;
    }
  | { kind: "contact"; contactId: string | null }
  | { kind: "pending"; tenantId: string }
  | { kind: "unavailable" }
  | { kind: "invalid" };

export async function verifySignupEmailToken(
  token: string,
  options: {
    intentId?: string | null;
    db?: TenantDatabase;
    fetchImpl?: SapFetch;
    env?: NodeJS.ProcessEnv;
  } = {},
): Promise<SignupVerificationResult> {
  const db = options.db ?? getDb();
  const client = createUnassignedSapClient(options);
  let confirmed;
  try {
    confirmed = await client.email.confirmVerification(token);
  } catch (error) {
    if (error instanceof SapApiError && error.status === 400) {
      return { kind: "invalid" };
    }
    throw error;
  }
  if (confirmed.purpose === "contact") {
    return { kind: "contact", contactId: confirmed.contact_id };
  }
  if (confirmed.purpose !== "signup" || !confirmed.tenant_id) {
    return { kind: "unavailable" };
  }
  if (confirmed.signup_status === "pending") {
    return { kind: "pending", tenantId: confirmed.tenant_id };
  }
  if (confirmed.signup_status === "unavailable") {
    return { kind: "unavailable" };
  }
  const credential = confirmed.credential;
  if (!credential) {
    return { kind: "unavailable" };
  }

  let email: string | null = null;
  let tenantName = `Team ${confirmed.tenant_id.slice(0, 8)}`;
  if (options.intentId) {
    const intents = await db
      .select()
      .from(signupIntent)
      .where(
        and(
          eq(signupIntent.id, options.intentId),
          gt(signupIntent.expiresAt, new Date()),
        ),
      )
      .limit(1);
    if (intents[0]) {
      email = intents[0].email;
      tenantName = intents[0].tenantName;
      await db.delete(signupIntent).where(eq(signupIntent.id, intents[0].id));
    }
  }
  const staged = await stagePendingTeam(db, {
    email,
    name: tenantName,
    tenantId: confirmed.tenant_id,
    credential: credential.key,
    keyMaterial: readTenantEnv(options.env).encryptionKey,
  });
  return {
    kind: "active",
    tenantId: confirmed.tenant_id,
    pendingTeamId: staged.id,
    email: staged.email,
    tenantName,
  };
}

export function signPendingTeamClaim(pendingTeamId: string, key: string): string {
  const signature = createHmac("sha256", key).update(pendingTeamId).digest("hex");
  return `${pendingTeamId}.${signature}`;
}

export function verifyPendingTeamClaim(value: string, key: string): string | null {
  const separator = value.lastIndexOf(".");
  if (separator <= 0) return null;
  const pendingTeamId = value.slice(0, separator);
  const signature = value.slice(separator + 1);
  const expected = createHmac("sha256", key).update(pendingTeamId).digest("hex");
  const provided = Buffer.from(signature, "utf8");
  const wanted = Buffer.from(expected, "utf8");
  if (provided.length !== wanted.length || !timingSafeEqual(provided, wanted)) {
    return null;
  }
  return pendingTeamId;
}

export async function claimPendingTeam(
  db: TenantDatabase,
  input: { pendingTeamId: string; email: string; tenantName?: string | null },
): Promise<{ email: string }> {
  const email = normalizeEmail(input.email);
  if (!email || !email.includes("@")) {
    throw new SignupError("invalid_request", "Enter a valid email address");
  }
  const rows = await db
    .select()
    .from(pendingTeam)
    .where(
      and(
        eq(pendingTeam.id, input.pendingTeamId),
        isNull(pendingTeam.email),
        gt(pendingTeam.expiresAt, new Date()),
      ),
    )
    .limit(1);
  if (!rows[0]) {
    throw new SignupError("invalid_request", "This verification has expired");
  }
  const name = input.tenantName?.trim();
  const [updated] = await db
    .update(pendingTeam)
    .set({
      email,
      ...(name ? { name: name.slice(0, 200) } : {}),
    })
    .where(eq(pendingTeam.id, rows[0].id))
    .returning({ email: pendingTeam.email });
  return { email: updated!.email ?? email };
}

export async function findPendingTeamForEmail(
  db: TenantDatabase,
  email: string,
) {
  const normalized = normalizeEmail(email);
  const rows = await db
    .select()
    .from(pendingTeam)
    .where(
      and(
        sql`lower(${pendingTeam.email}) = ${normalized}`,
        gt(pendingTeam.expiresAt, new Date()),
      ),
    )
    .limit(1);
  return rows[0] ?? null;
}
