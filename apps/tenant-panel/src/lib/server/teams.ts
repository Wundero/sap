import "server-only";

import { createHash, randomBytes } from "node:crypto";
import { and, asc, desc, eq, gt, isNull, sql } from "drizzle-orm";
import { decryptCredential, encryptCredential } from "./crypto";
import { getDb, type TenantDatabase } from "./db";
import { readTenantEnv } from "./env";
import {
  pendingTeam,
  team,
  teamInvite,
  teamMember,
  user,
} from "./schema";
import { createTenantSapClient, type SapFetch } from "./sap";

export const TEAM_ROLES = ["owner", "developer", "billing"] as const;
export type TeamRole = (typeof TEAM_ROLES)[number];

export function isTeamRole(value: string): value is TeamRole {
  return (TEAM_ROLES as readonly string[]).includes(value);
}

export function canManageTeam(role: TeamRole): boolean {
  return role === "owner";
}

export function canManageApps(role: TeamRole): boolean {
  return role === "owner" || role === "developer";
}

export function canManageBilling(role: TeamRole): boolean {
  return role === "owner" || role === "billing";
}

export function normalizeEmail(email: string): string {
  return email.trim().toLowerCase();
}

export function hashToken(token: string): string {
  return createHash("sha256").update(token, "utf8").digest("hex");
}

function generatePanelToken(prefix: string): string {
  return `${prefix}${randomBytes(32).toString("hex")}`;
}

export class TeamAccessError extends Error {
  constructor(message = "Team access denied") {
    super(message);
    this.name = "TeamAccessError";
  }
}

export class TeamRoleError extends Error {
  constructor(message = "Team role does not allow this action") {
    super(message);
    this.name = "TeamRoleError";
  }
}

export class LastOwnerError extends Error {
  constructor() {
    super("A team must keep at least one owner");
    this.name = "LastOwnerError";
  }
}

export interface TeamMembership {
  teamId: string;
  teamName: string;
  tenantId: string;
  role: TeamRole;
}

export async function listTeamsForUser(
  db: TenantDatabase,
  userId: string,
): Promise<TeamMembership[]> {
  const rows = await db
    .select({
      teamId: team.id,
      teamName: team.name,
      tenantId: team.tenantId,
      role: teamMember.role,
    })
    .from(teamMember)
    .innerJoin(team, eq(team.id, teamMember.teamId))
    .where(eq(teamMember.userId, userId))
    .orderBy(asc(team.name));

  return rows.filter((row): row is TeamMembership => isTeamRole(row.role));
}

export async function getTeamMembership(
  db: TenantDatabase,
  userId: string,
  teamId: string,
): Promise<TeamMembership | null> {
  const rows = await db
    .select({
      teamId: team.id,
      teamName: team.name,
      tenantId: team.tenantId,
      role: teamMember.role,
    })
    .from(teamMember)
    .innerJoin(team, eq(team.id, teamMember.teamId))
    .where(and(eq(teamMember.teamId, teamId), eq(teamMember.userId, userId)))
    .limit(1);
  const row = rows[0];
  if (!row || !isTeamRole(row.role)) return null;
  return { ...row, role: row.role };
}

export async function requireTeamMembership(
  db: TenantDatabase,
  userId: string,
  teamId: string,
): Promise<TeamMembership> {
  const membership = await getTeamMembership(db, userId, teamId);
  if (!membership) throw new TeamAccessError();
  return membership;
}

export async function requireTeamRole(
  db: TenantDatabase,
  userId: string,
  teamId: string,
  action: "manage_team" | "manage_apps" | "manage_billing",
): Promise<TeamMembership> {
  const membership = await requireTeamMembership(db, userId, teamId);
  const allowed =
    action === "manage_team"
      ? canManageTeam(membership.role)
      : action === "manage_apps"
        ? canManageApps(membership.role)
        : canManageBilling(membership.role);
  if (!allowed) throw new TeamRoleError();
  return membership;
}

export interface TeamMemberView {
  id: string;
  userId: string;
  email: string;
  name: string;
  role: TeamRole;
  createdAt: Date;
}

export async function listTeamMembers(
  db: TenantDatabase,
  teamId: string,
): Promise<TeamMemberView[]> {
  const rows = await db
    .select({
      id: teamMember.id,
      userId: teamMember.userId,
      email: user.email,
      name: user.name,
      role: teamMember.role,
      createdAt: teamMember.createdAt,
    })
    .from(teamMember)
    .innerJoin(user, eq(user.id, teamMember.userId))
    .where(eq(teamMember.teamId, teamId))
    .orderBy(asc(teamMember.createdAt));
  return rows.filter((row): row is TeamMemberView => isTeamRole(row.role));
}

export interface TeamInviteView {
  id: string;
  email: string;
  role: TeamRole;
  expiresAt: Date;
  acceptedAt: Date | null;
  revokedAt: Date | null;
}

export async function listTeamInvites(
  db: TenantDatabase,
  teamId: string,
): Promise<TeamInviteView[]> {
  const rows = await db
    .select({
      id: teamInvite.id,
      email: teamInvite.email,
      role: teamInvite.role,
      expiresAt: teamInvite.expiresAt,
      acceptedAt: teamInvite.acceptedAt,
      revokedAt: teamInvite.revokedAt,
    })
    .from(teamInvite)
    .where(eq(teamInvite.teamId, teamId))
    .orderBy(desc(teamInvite.createdAt));
  return rows.filter((row): row is TeamInviteView => isTeamRole(row.role));
}

export async function teamCredential(
  db: TenantDatabase,
  teamId: string,
  keyMaterial = readTenantEnv().encryptionKey,
): Promise<string> {
  const rows = await db
    .select({
      tenantId: team.tenantId,
      credentialEncrypted: team.credentialEncrypted,
    })
    .from(team)
    .where(eq(team.id, teamId))
    .limit(1);
  const row = rows[0];
  if (!row) throw new TeamAccessError("Team not found");
  return decryptCredential(row.credentialEncrypted, keyMaterial);
}

export async function sendTeamPanelMessage(
  db: TenantDatabase,
  teamId: string,
  input: {
    message_type: "verify_email" | "team_invite";
    recipient: string;
    token?: string;
  },
  options: { fetchImpl?: SapFetch; env?: NodeJS.ProcessEnv } = {},
): Promise<void> {
  const env = readTenantEnv(options.env);
  const credential = await teamCredential(db, teamId, env.encryptionKey);
  const client = createTenantSapClient(credential, {
    fetchImpl: options.fetchImpl,
    env: options.env,
  });
  await client.email.sendMessage(input);
}

export async function sendSignInLinkForEmail(
  email: string,
  token: string,
  options: { db?: TenantDatabase; fetchImpl?: SapFetch; env?: NodeJS.ProcessEnv } = {},
): Promise<boolean> {
  const db = options.db ?? getDb();
  const normalized = normalizeEmail(email);

  const memberTeam = await db
    .select({ teamId: team.id })
    .from(teamMember)
    .innerJoin(user, eq(user.id, teamMember.userId))
    .innerJoin(team, eq(team.id, teamMember.teamId))
    .where(sql`lower(${user.email}) = ${normalized}`)
    .orderBy(asc(team.createdAt))
    .limit(1);
  let teamId = memberTeam[0]?.teamId;

  if (!teamId) {
    const pending = await db
      .select()
      .from(pendingTeam)
      .where(
        and(
          sql`lower(${pendingTeam.email}) = ${normalized}`,
          gt(pendingTeam.expiresAt, new Date()),
        ),
      )
      .orderBy(desc(pendingTeam.createdAt))
      .limit(1);
    if (pending[0]) {
      const env = readTenantEnv(options.env);
      const credential = decryptCredential(
        pending[0].credentialEncrypted,
        env.encryptionKey,
      );
      const client = createTenantSapClient(credential, {
        fetchImpl: options.fetchImpl,
        env: options.env,
      });
      await client.email.sendMessage({
        message_type: "verify_email",
        recipient: normalized,
        token,
      });
      return true;
    }
    const invites = await db
      .select({ teamId: teamInvite.teamId })
      .from(teamInvite)
      .where(
        and(
          sql`lower(${teamInvite.email}) = ${normalized}`,
          isNull(teamInvite.acceptedAt),
          isNull(teamInvite.revokedAt),
          gt(teamInvite.expiresAt, new Date()),
        ),
      )
      .orderBy(desc(teamInvite.createdAt))
      .limit(1);
    teamId = invites[0]?.teamId;
  }

  if (!teamId) return false;
  await sendTeamPanelMessage(
    db,
    teamId,
    {
      message_type: "verify_email",
      recipient: normalized,
      token,
    },
    options,
  );
  return true;
}

export async function createTeamInvite(
  db: TenantDatabase,
  input: {
    teamId: string;
    actorUserId: string;
    email: string;
    role: string;
    fetchImpl?: SapFetch;
    env?: NodeJS.ProcessEnv;
  },
): Promise<TeamInviteView> {
  await requireTeamRole(db, input.actorUserId, input.teamId, "manage_team");
  const role = input.role.trim();
  if (!isTeamRole(role)) throw new TeamRoleError(`Unknown team role "${role}"`);
  const email = normalizeEmail(input.email);
  if (!email.includes("@")) throw new Error("A valid email address is required");
  const token = generatePanelToken("ti_");
  const now = new Date();
  const expiresAt = new Date(now.getTime() + 7 * 24 * 60 * 60 * 1000);

  await db
    .update(teamInvite)
    .set({ revokedAt: now })
    .where(
      and(
        eq(teamInvite.teamId, input.teamId),
        sql`lower(${teamInvite.email}) = ${email}`,
        isNull(teamInvite.acceptedAt),
        isNull(teamInvite.revokedAt),
      ),
    );

  const [inserted] = await db
    .insert(teamInvite)
    .values({
      teamId: input.teamId,
      email,
      role,
      tokenHash: hashToken(token),
      expiresAt,
      createdBy: input.actorUserId,
    })
    .returning();

  try {
    await sendTeamPanelMessage(
      db,
      input.teamId,
      { message_type: "team_invite", recipient: email, token },
      { fetchImpl: input.fetchImpl, env: input.env },
    );
  } catch (error) {
    await db.delete(teamInvite).where(eq(teamInvite.id, inserted!.id));
    throw error;
  }

  return {
    id: inserted!.id,
    email: inserted!.email,
    role,
    expiresAt: inserted!.expiresAt,
    acceptedAt: inserted!.acceptedAt,
    revokedAt: inserted!.revokedAt,
  };
}

export interface PendingInvite {
  id: string;
  teamId: string;
  teamName: string;
  email: string;
  role: TeamRole;
  expiresAt: Date;
}

export async function findPendingInvite(
  db: TenantDatabase,
  token: string,
): Promise<PendingInvite | null> {
  const rows = await db
    .select({
      id: teamInvite.id,
      teamId: teamInvite.teamId,
      teamName: team.name,
      email: teamInvite.email,
      role: teamInvite.role,
      expiresAt: teamInvite.expiresAt,
    })
    .from(teamInvite)
    .innerJoin(team, eq(team.id, teamInvite.teamId))
    .where(
      and(
        eq(teamInvite.tokenHash, hashToken(token)),
        isNull(teamInvite.acceptedAt),
        isNull(teamInvite.revokedAt),
        gt(teamInvite.expiresAt, new Date()),
      ),
    )
    .limit(1);
  const row = rows[0];
  if (!row || !isTeamRole(row.role)) return null;
  return { ...row, role: row.role };
}

export async function acceptTeamInvite(
  db: TenantDatabase,
  input: { token: string; userId: string; email: string; emailVerified?: boolean },
): Promise<{ teamId: string; role: TeamRole }> {
  if (input.emailVerified === false) {
    throw new TeamAccessError("Email address is not verified");
  }
  const invite = await findPendingInvite(db, input.token);
  if (!invite) throw new TeamAccessError("Invite is invalid or expired");
  if (normalizeEmail(invite.email) !== normalizeEmail(input.email)) {
    throw new TeamAccessError("Invite belongs to a different email address");
  }
  return db.transaction(async (tx) => {
    const existing = await tx
      .select({ id: teamMember.id })
      .from(teamMember)
      .where(
        and(
          eq(teamMember.teamId, invite.teamId),
          eq(teamMember.userId, input.userId),
        ),
      )
      .limit(1);
    const consumed = await tx
      .update(teamInvite)
      .set({ acceptedAt: new Date() })
      .where(
        and(
          eq(teamInvite.id, invite.id),
          isNull(teamInvite.acceptedAt),
          isNull(teamInvite.revokedAt),
        ),
      )
      .returning({ id: teamInvite.id });
    if (consumed.length === 0) {
      throw new TeamAccessError("Invite is invalid or expired");
    }
    if (existing[0]) {
      return { teamId: invite.teamId, role: invite.role };
    }
    await tx.insert(teamMember).values({
      teamId: invite.teamId,
      userId: input.userId,
      role: invite.role,
    });
    return { teamId: invite.teamId, role: invite.role };
  });
}

export async function removeTeamMember(
  db: TenantDatabase,
  input: { teamId: string; actorUserId: string; memberId: string },
): Promise<void> {
  await requireTeamRole(db, input.actorUserId, input.teamId, "manage_team");
  await db.transaction(async (tx) => {
    await tx
      .select({ id: team.id })
      .from(team)
      .where(eq(team.id, input.teamId))
      .for("update");
    const rows = await tx
      .select({
        id: teamMember.id,
        userId: teamMember.userId,
        role: teamMember.role,
      })
      .from(teamMember)
      .where(
        and(
          eq(teamMember.id, input.memberId),
          eq(teamMember.teamId, input.teamId),
        ),
      )
      .limit(1);
    const target = rows[0];
    if (!target) throw new TeamAccessError("Team member not found");
    if (target.role === "owner") {
      const owners = await tx
        .select({ id: teamMember.id })
        .from(teamMember)
        .where(
          and(
            eq(teamMember.teamId, input.teamId),
            eq(teamMember.role, "owner"),
          ),
        );
      if (owners.length <= 1) throw new LastOwnerError();
    }
    await tx
      .delete(teamMember)
      .where(
        and(
          eq(teamMember.id, input.memberId),
          eq(teamMember.teamId, input.teamId),
        ),
      );
  });
}

export async function updateTeamMemberRole(
  db: TenantDatabase,
  input: { teamId: string; actorUserId: string; memberId: string; role: string },
): Promise<void> {
  await requireTeamRole(db, input.actorUserId, input.teamId, "manage_team");
  if (!isTeamRole(input.role)) {
    throw new TeamRoleError(`Unknown team role "${input.role}"`);
  }
  await db.transaction(async (tx) => {
    await tx
      .select({ id: team.id })
      .from(team)
      .where(eq(team.id, input.teamId))
      .for("update");
    const rows = await tx
      .select({ id: teamMember.id, role: teamMember.role })
      .from(teamMember)
      .where(
        and(
          eq(teamMember.id, input.memberId),
          eq(teamMember.teamId, input.teamId),
        ),
      )
      .limit(1);
    const target = rows[0];
    if (!target) throw new TeamAccessError("Team member not found");
    if (target.role === "owner" && input.role !== "owner") {
      const owners = await tx
        .select({ id: teamMember.id })
        .from(teamMember)
        .where(
          and(
            eq(teamMember.teamId, input.teamId),
            eq(teamMember.role, "owner"),
          ),
        );
      if (owners.length <= 1) throw new LastOwnerError();
    }
    await tx
      .update(teamMember)
      .set({ role: input.role })
      .where(
        and(
          eq(teamMember.id, input.memberId),
          eq(teamMember.teamId, input.teamId),
        ),
      );
  });
}

export async function claimPendingTeamsForUser(
  db: TenantDatabase,
  userId: string,
  email: string,
): Promise<number> {
  const normalized = normalizeEmail(email);
  const pending = await db
    .select()
    .from(pendingTeam)
    .where(
      and(
        sql`lower(${pendingTeam.email}) = ${normalized}`,
        gt(pendingTeam.expiresAt, new Date()),
      ),
    );
  let claimed = 0;
  for (const row of pending) {
    await db.transaction(async (tx) => {
      const existing = await tx
        .select({ id: team.id })
        .from(team)
        .where(eq(team.tenantId, row.tenantId))
        .limit(1);
      if (!existing[0]) {
        const [created] = await tx
          .insert(team)
          .values({
            name: row.name,
            tenantId: row.tenantId,
            credentialEncrypted: row.credentialEncrypted,
          })
          .returning({ id: team.id });
        await tx.insert(teamMember).values({
          teamId: created!.id,
          userId,
          role: "owner",
        });
        claimed += 1;
      }
      await tx.delete(pendingTeam).where(eq(pendingTeam.id, row.id));
    });
  }
  return claimed;
}

export async function stagePendingTeam(
  db: TenantDatabase,
  input: {
    email: string | null;
    name: string;
    tenantId: string;
    credential: string;
    keyMaterial?: string;
  },
): Promise<{ id: string; email: string | null }> {
  const key = input.keyMaterial ?? readTenantEnv().encryptionKey;
  const encrypted = encryptCredential(input.credential, key);
  const expiresAt = new Date(Date.now() + 30 * 24 * 60 * 60 * 1000);
  const email = input.email ? normalizeEmail(input.email) : null;
  const existing = await db
    .select({ id: pendingTeam.id })
    .from(pendingTeam)
    .where(eq(pendingTeam.tenantId, input.tenantId))
    .limit(1);
  if (existing[0]) {
    const [updated] = await db
      .update(pendingTeam)
      .set({
        email,
        name: input.name,
        credentialEncrypted: encrypted,
        expiresAt,
      })
      .where(eq(pendingTeam.id, existing[0].id))
      .returning({ id: pendingTeam.id, email: pendingTeam.email });
    return updated!;
  }
  const [inserted] = await db
    .insert(pendingTeam)
    .values({
      email,
      name: input.name,
      tenantId: input.tenantId,
      credentialEncrypted: encrypted,
      expiresAt,
    })
    .returning({ id: pendingTeam.id, email: pendingTeam.email });
  return inserted!;
}
