import "server-only";

import { headers } from "next/headers";
import { effectiveRole } from "../access-policy";
import {
  RecentAuthRequiredError,
  SecondFactorRequiredError,
  requireRecentAuth,
  requireSecondFactor,
} from "../recent-auth";
import {
  scopesForRole,
  type AdminScope,
  type PanelRole,
} from "../roles";
import { findPanelMemberForUser, type PanelMember } from "./access";
import { getAuth } from "./auth";
import { getDb } from "./db";
import { readAdminEnv, type AdminEnv } from "./env";

export type PanelDenialReason =
  | "not_authorized"
  | "access_revoked"
  | "mfa_required";

export interface PanelSessionUser {
  id: string;
  email: string;
  name: string;
}

export interface AuthorizedPanelSession {
  status: "authorized";
  role: PanelRole;
  scopes: readonly AdminScope[];
  issuer: string;
  subject: string;
  user: PanelSessionUser;
  session: { id: string; createdAt: Date; expiresAt: Date };
  member: PanelMember;
}

export type PanelSessionState =
  | { status: "unauthenticated" }
  | {
      status: "denied";
      reason: PanelDenialReason;
      user: PanelSessionUser;
    }
  | AuthorizedPanelSession;

export class PanelUnauthenticatedError extends Error {
  constructor() {
    super("Sign in required");
    this.name = "PanelUnauthenticatedError";
  }
}

export class PanelForbiddenError extends Error {
  readonly reason: PanelDenialReason;

  constructor(reason: PanelDenialReason) {
    super("Admin panel access denied");
    this.name = "PanelForbiddenError";
    this.reason = reason;
  }
}

export class PanelSensitiveActionError extends Error {
  readonly code: "recent_auth_required" | "mfa_required";

  constructor(code: "recent_auth_required" | "mfa_required") {
    super(
      code === "recent_auth_required"
        ? "Recent sign-in required for this action"
        : "Second-factor sign-in required",
    );
    this.name = "PanelSensitiveActionError";
    this.code = code;
  }
}

export async function resolvePanelSession(
  requestHeaders: Headers,
  options: { env?: AdminEnv } = {},
): Promise<PanelSessionState> {
  const auth = await getAuth();
  const result = await auth.api.getSession({
    headers: requestHeaders,
    query: { disableCookieCache: true },
  });
  if (!result) return { status: "unauthenticated" };

  const env = options.env ?? readAdminEnv();
  const member = await findPanelMemberForUser(
    getDb(),
    result.user.id,
    result.user.email,
  );
  const user: PanelSessionUser = {
    id: result.user.id,
    email: result.user.email,
    name: result.user.name,
  };
  if (!member) {
    return { status: "denied", reason: "not_authorized", user };
  }
  if (member.status !== "active") {
    return { status: "denied", reason: "access_revoked", user };
  }
  const role = effectiveRole(
    {
      role: member.role,
      source: member.source,
      status: member.status,
      groups: member.groups,
    },
    env.groupRoles,
  );
  if (!role) {
    return { status: "denied", reason: "not_authorized", user };
  }
  try {
    requireSecondFactor(
      {
        mfaVerified: member.mfaVerified,
        mfaVerifiedAt: member.mfaVerifiedAt,
        sessionCreatedAt: result.session.createdAt,
      },
      env.requireMfa,
    );
  } catch (error) {
    if (error instanceof SecondFactorRequiredError) {
      return { status: "denied", reason: "mfa_required", user };
    }
    throw error;
  }
  return {
    status: "authorized",
    role,
    scopes: scopesForRole(role),
    issuer: member.issuer,
    subject: member.subject,
    user,
    session: {
      id: result.session.id,
      createdAt: new Date(result.session.createdAt),
      expiresAt: new Date(result.session.expiresAt),
    },
    member,
  };
}

export async function getPanelSession(
  options: { env?: AdminEnv } = {},
): Promise<PanelSessionState> {
  return resolvePanelSession(await headers(), options);
}

export async function requirePanelSession(
  options: { env?: AdminEnv } = {},
): Promise<AuthorizedPanelSession> {
  const state = await getPanelSession(options);
  if (state.status === "unauthenticated") throw new PanelUnauthenticatedError();
  if (state.status === "denied") throw new PanelForbiddenError(state.reason);
  return state;
}

export async function requireSensitiveAction(
  options: { env?: AdminEnv; now?: number } = {},
): Promise<AuthorizedPanelSession> {
  const env = options.env ?? readAdminEnv();
  const session = await requirePanelSession({ env });
  try {
    requireRecentAuth(
      session.session.createdAt,
      env.recentAuthSeconds,
      options.now,
    );
  } catch (error) {
    if (error instanceof RecentAuthRequiredError) {
      throw new PanelSensitiveActionError("recent_auth_required");
    }
    throw error;
  }
  if (env.requireMfa && !session.member.mfaVerified) {
    throw new PanelSensitiveActionError("mfa_required");
  }
  return session;
}
