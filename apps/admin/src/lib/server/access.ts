import {
  and,
  desc,
  eq,
  inArray,
  isNull,
  or,
  sql,
  type SQL,
} from "drizzle-orm";
import {
  effectiveRole,
  groupRoleFor,
  inviteMatches,
  type InvitePolicyRecord,
} from "../access-policy";
import {
  highestRole,
  isPanelRole,
  type PanelRole,
} from "../roles";
import type { AdminDatabase } from "./db";
import {
  panelInvite,
  panelMember,
  session as sessionTable,
  user as userTable,
} from "./schema";

export type PanelMember = typeof panelMember.$inferSelect;
export type PanelInvite = typeof panelInvite.$inferSelect;

export interface AuthorizationContext {
  issuer: string;
  subject: string;
  email: string;
  emailVerified?: boolean;
  groups: string[];
  mfa: boolean;
  requireMfa: boolean;
  groupRoles: Record<string, PanelRole>;
}

export type SignInDecision =
  | { allowed: true; member: PanelMember; role: PanelRole }
  | {
      allowed: false;
      code: "not_authorized" | "access_revoked" | "mfa_required";
    };

export class FirstOwnerAlreadyExistsError extends Error {
  constructor() {
    super("A first owner has already been created");
    this.name = "FirstOwnerAlreadyExistsError";
  }
}

function normalizeEmail(email: string): string {
  return email.trim().toLowerCase();
}

function toInvitePolicy(invite: PanelInvite): InvitePolicyRecord {
  return {
    email: invite.email,
    issuer: invite.issuer,
    subject: invite.subject,
    role: invite.role,
    acceptedAt: invite.acceptedAt,
    revokedAt: invite.revokedAt,
  };
}

async function pendingInvites(
  db: AdminDatabase,
  identity: AuthorizationContext,
): Promise<PanelInvite[]> {
  const all = await db
    .select()
    .from(panelInvite)
    .where(
      and(isNull(panelInvite.acceptedAt), isNull(panelInvite.revokedAt)),
    );
  return all.filter((invite) => {
    if (invite.email && identity.emailVerified === false) return false;
    return inviteMatches(toInvitePolicy(invite), {
      issuer: identity.issuer,
      subject: identity.subject,
      email: identity.email,
    });
  });
}

function bestInvite(invites: PanelInvite[]): PanelInvite | null {
  let best: PanelInvite | null = null;
  let bestRole: PanelRole | null = null;
  for (const invite of invites) {
    if (!isPanelRole(invite.role)) continue;
    if (
      best === null ||
      bestRole === null ||
      highestRole([bestRole, invite.role]) === invite.role
    ) {
      best = invite;
      bestRole = invite.role;
    }
  }
  return best;
}

async function consumeInvite(db: AdminDatabase, invite: PanelInvite) {
  await db
    .update(panelInvite)
    .set({ acceptedAt: new Date() })
    .where(eq(panelInvite.id, invite.id));
}

export async function authorizeSignIn(
  db: AdminDatabase,
  identity: AuthorizationContext,
): Promise<SignInDecision> {
  const email = normalizeEmail(identity.email);
  const existingRows = await db
    .select()
    .from(panelMember)
    .where(
      and(
        eq(panelMember.issuer, identity.issuer),
        eq(panelMember.subject, identity.subject),
      ),
    )
    .limit(1);
  const existing = existingRows[0];

  if (existing) {
    const existingInvite =
      existing.status === "revoked"
        ? bestInvite(await pendingInvites(db, identity))
        : null;
    if (existing.status !== "active" && !existingInvite) {
      return { allowed: false, code: "access_revoked" };
    }
    if (identity.requireMfa && !identity.mfa) {
      return { allowed: false, code: "mfa_required" };
    }

    let source = existing.source;
    let storedRole = existing.role;
    let consumed: PanelInvite | null = existingInvite;
    if (existingInvite && isPanelRole(existingInvite.role)) {
      source = "invite";
      storedRole = existingInvite.role;
    } else if (existing.source === "group") {
      const invite = bestInvite(await pendingInvites(db, identity));
      if (invite && isPanelRole(invite.role)) {
        source = "invite";
        storedRole = invite.role;
        consumed = invite;
      } else {
        const groupRole = groupRoleFor(identity.groups, identity.groupRoles);
        if (!groupRole) return { allowed: false, code: "not_authorized" };
        storedRole = groupRole;
      }
    }

    const now = new Date();
    const [updated] = await db
      .update(panelMember)
      .set({
        email,
        groups: identity.groups,
        role: storedRole,
        source,
        status: existing.status === "revoked" && consumed ? "active" : existing.status,
        mfaVerified: identity.mfa,
        mfaVerifiedAt: identity.mfa ? now : null,
        updatedAt: now,
      })
      .where(eq(panelMember.id, existing.id))
      .returning();
    if (consumed) await consumeInvite(db, consumed);
    const member = updated ?? existing;
    const role = effectiveRole(
      {
        role: member.role,
        source: member.source,
        status: member.status,
        groups: member.groups,
      },
      identity.groupRoles,
    );
    if (!role) return { allowed: false, code: "not_authorized" };
    return { allowed: true, member, role };
  }

  const invites = await pendingInvites(db, identity);
  const invite = bestInvite(invites);
  if (!invite) {
    const revokedByEmail = await db
      .select({ id: panelMember.id })
      .from(panelMember)
      .where(
        and(
          sql`lower(${panelMember.email}) = ${email}`,
          eq(panelMember.status, "revoked"),
        ),
      )
      .limit(1);
    if (revokedByEmail.length > 0) {
      return { allowed: false, code: "access_revoked" };
    }
  }
  let source: "invite" | "group";
  let role: PanelRole;
  if (invite && isPanelRole(invite.role)) {
    source = "invite";
    role = invite.role;
  } else {
    const groupRole = groupRoleFor(identity.groups, identity.groupRoles);
    if (!groupRole) return { allowed: false, code: "not_authorized" };
    source = "group";
    role = groupRole;
  }

  if (identity.requireMfa && !identity.mfa) {
    return { allowed: false, code: "mfa_required" };
  }

  const now = new Date();
  const [inserted] = await db
    .insert(panelMember)
    .values({
      issuer: identity.issuer,
      subject: identity.subject,
      email,
      role,
      source,
      status: "active",
      groups: identity.groups,
      mfaVerified: identity.mfa,
      mfaVerifiedAt: identity.mfa ? now : null,
      updatedAt: now,
    })
    .returning();
  if (invite) await consumeInvite(db, invite);
  return { allowed: true, member: inserted, role };
}

export async function createFirstOwner(
  db: AdminDatabase,
  input: { issuer: string; subject: string; email: string },
): Promise<PanelMember> {
  const issuer = input.issuer.trim();
  const subject = input.subject.trim();
  const email = normalizeEmail(input.email);
  if (!issuer || !subject || !email) {
    throw new Error("First owner requires issuer, subject and email");
  }
  return db.transaction(async (tx) => {
    const existingFirstOwners = await tx
      .select({ id: panelMember.id })
      .from(panelMember)
      .where(
        and(
          eq(panelMember.source, "first_owner"),
          eq(panelMember.status, "active"),
        ),
      )
      .limit(1);
    if (existingFirstOwners.length > 0) {
      throw new FirstOwnerAlreadyExistsError();
    }
    const existingIdentity = await tx
      .select()
      .from(panelMember)
      .where(
        and(
          eq(panelMember.issuer, issuer),
          eq(panelMember.subject, subject),
        ),
      )
      .limit(1);
    const now = new Date();
    if (existingIdentity[0]) {
      const [updated] = await tx
        .update(panelMember)
        .set({
          email,
          role: "owner",
          source: "first_owner",
          status: "active",
          updatedAt: now,
        })
        .where(eq(panelMember.id, existingIdentity[0].id))
        .returning();
      return updated;
    }
    const [inserted] = await tx
      .insert(panelMember)
      .values({
        issuer,
        subject,
        email,
        role: "owner",
        source: "first_owner",
        status: "active",
        groups: [],
        updatedAt: now,
      })
      .returning();
    return inserted;
  });
}

export async function invitePanelMember(
  db: AdminDatabase,
  input: {
    email?: string;
    issuer?: string;
    subject?: string;
    role: string;
    createdBy?: string;
  },
): Promise<PanelInvite> {
  const role = input.role.trim();
  if (!isPanelRole(role)) throw new Error(`Unknown panel role "${role}"`);
  const email = input.email?.trim() ? normalizeEmail(input.email) : null;
  const issuer = input.issuer?.trim() || null;
  const subject = input.subject?.trim() || null;
  if (subject && !issuer) {
    throw new Error("An identity invite with a subject requires an issuer");
  }
  if (!email && !subject) {
    throw new Error("An invite requires an email or issuer/subject identity");
  }
  const [inserted] = await db
    .insert(panelInvite)
    .values({
      email,
      issuer,
      subject,
      role,
      createdBy: input.createdBy ?? null,
    })
    .returning();
  return inserted;
}

export async function removePanelMember(
  db: AdminDatabase,
  input: { issuer?: string; subject?: string; email?: string; userId?: string },
): Promise<{ membersRevoked: number; sessionsDeleted: number; invitesRevoked: number }> {
  const issuer = input.issuer?.trim() || null;
  const subject = input.subject?.trim() || null;
  const email = input.email?.trim() ? normalizeEmail(input.email) : null;
  const userId = input.userId?.trim() || null;
  if (issuer && !subject) {
    throw new Error("Removing by identity requires a subject");
  }
  if (!issuer && !subject && !email && !userId) {
    throw new Error("Removing a member requires identity, email or user id");
  }

  const memberConditions: SQL[] = [];
  if (issuer && subject) {
    memberConditions.push(
      and(
        eq(panelMember.issuer, issuer),
        eq(panelMember.subject, subject),
      )!,
    );
  }
  if (email) {
    memberConditions.push(sql`lower(${panelMember.email}) = ${email}`);
  }
  if (userId) {
    memberConditions.push(eq(panelMember.userId, userId));
  }

  return db.transaction(async (tx) => {
    const matchedMembers =
      memberConditions.length > 0
        ? await tx
            .select()
            .from(panelMember)
            .where(memberConditions.length === 1 ? memberConditions[0] : or(...memberConditions))
        : [];

    const linkedConditions: SQL[] = [];
    const matchedUserIds = [
      ...new Set(
        matchedMembers
          .map((member) => member.userId)
          .filter((value): value is string => Boolean(value)),
      ),
    ];
    const matchedEmails = [
      ...new Set(matchedMembers.map((member) => normalizeEmail(member.email))),
    ];
    if (matchedUserIds.length > 0) {
      linkedConditions.push(inArray(panelMember.userId, matchedUserIds));
    }
    if (matchedEmails.length > 0) {
      linkedConditions.push(
        inArray(sql`lower(${panelMember.email})`, matchedEmails),
      );
    }
    let membersToRevoke = matchedMembers;
    if (linkedConditions.length > 0) {
      const linkedMembers = await tx
        .select()
        .from(panelMember)
        .where(linkedConditions.length === 1 ? linkedConditions[0] : or(...linkedConditions));
      const byId = new Map(membersToRevoke.map((member) => [member.id, member]));
      for (const member of linkedMembers) byId.set(member.id, member);
      membersToRevoke = [...byId.values()];
    }

    const memberIds = membersToRevoke.map((member) => member.id);
    if (memberIds.length > 0) {
      await tx
        .update(panelMember)
        .set({ status: "revoked", updatedAt: new Date() })
        .where(inArray(panelMember.id, memberIds));
    }

    const userIds = new Set(
      membersToRevoke
        .map((member) => member.userId)
        .filter((value): value is string => Boolean(value)),
    );
    if (email) {
      const usersByEmail = await tx
        .select({ id: userTable.id })
        .from(userTable)
        .where(sql`lower(${userTable.email}) = ${email}`);
      for (const found of usersByEmail) userIds.add(found.id);
    }
    const userIdList = [...userIds];
    let sessionsDeleted = 0;
    if (userIdList.length > 0) {
      const deleted = await tx
        .delete(sessionTable)
        .where(inArray(sessionTable.userId, userIdList))
        .returning({ id: sessionTable.id });
      sessionsDeleted = deleted.length;
    }

    const inviteConditions: SQL[] = [];
    if (email) inviteConditions.push(sql`lower(${panelInvite.email}) = ${email}`);
    if (issuer && subject) {
      inviteConditions.push(
        and(
          eq(panelInvite.issuer, issuer),
          eq(panelInvite.subject, subject),
        )!,
      );
    }
    let invitesRevoked = 0;
    if (inviteConditions.length > 0) {
      const revoked = await tx
        .update(panelInvite)
        .set({ revokedAt: new Date() })
        .where(
          and(
            isNull(panelInvite.revokedAt),
            inviteConditions.length === 1 ? inviteConditions[0] : or(...inviteConditions),
          ),
        )
        .returning({ id: panelInvite.id });
      invitesRevoked = revoked.length;
    }

    return {
      membersRevoked: memberIds.length,
      sessionsDeleted,
      invitesRevoked,
    };
  });
}

export async function findPanelMemberForUser(
  db: AdminDatabase,
  userId: string,
  email: string,
): Promise<PanelMember | null> {
  const byUser = await db
    .select()
    .from(panelMember)
    .where(eq(panelMember.userId, userId))
    .orderBy(desc(panelMember.updatedAt))
    .limit(1);
  if (byUser[0]) return byUser[0];
  const normalized = normalizeEmail(email);
  const byEmail = await db
    .select()
    .from(panelMember)
    .where(sql`lower(${panelMember.email}) = ${normalized}`)
    .orderBy(desc(panelMember.updatedAt))
    .limit(1);
  return byEmail[0] ?? null;
}

export async function linkPanelMemberUser(
  db: AdminDatabase,
  providerIssuer: string,
  subject: string,
  userId: string,
): Promise<void> {
  if (!providerIssuer || !subject || !userId) return;
  await db
    .update(panelMember)
    .set({ userId, updatedAt: new Date() })
    .where(
      and(
        eq(panelMember.issuer, providerIssuer),
        eq(panelMember.subject, subject),
      ),
    );
}

export async function findLinkableUserId(
  db: AdminDatabase,
  email: string,
): Promise<string | null> {
  const normalized = normalizeEmail(email);
  const rows = await db
    .select({ id: userTable.id })
    .from(userTable)
    .innerJoin(panelMember, eq(panelMember.userId, userTable.id))
    .where(
      and(
        sql`lower(${userTable.email}) = ${normalized}`,
        eq(panelMember.status, "active"),
      ),
    )
    .limit(1);
  return rows[0]?.id ?? null;
}

export async function listPanelMembers(db: AdminDatabase): Promise<PanelMember[]> {
  return db.select().from(panelMember).orderBy(panelMember.email);
}

export async function listPanelInvites(db: AdminDatabase): Promise<PanelInvite[]> {
  return db.select().from(panelInvite).orderBy(desc(panelInvite.createdAt));
}
