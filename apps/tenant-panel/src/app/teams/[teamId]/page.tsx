import { notFound, redirect } from "next/navigation";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
  Separator,
} from "@sam-audio/ui";
import { getDb } from "@/lib/server/db";
import { getSessionUser } from "@/lib/server/session";
import {
  canManageTeam,
  getTeamMembership,
  listTeamInvites,
  listTeamMembers,
  TEAM_ROLES,
} from "@/lib/server/teams";
import {
  inviteTeamMemberAction,
  removeTeamMemberAction,
  updateTeamMemberRoleAction,
} from "./actions";

export const dynamic = "force-dynamic";

export default async function TeamPage({
  params,
  searchParams,
}: {
  params: Promise<{ teamId: string }>;
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const user = await getSessionUser();
  if (!user) redirect("/sign-in");
  const { teamId } = await params;
  const db = getDb();
  const membership = await getTeamMembership(db, user.id, teamId);
  if (!membership) notFound();
  const members = await listTeamMembers(db, teamId);
  const invites = await listTeamInvites(db, teamId);
  const query = await searchParams;
  const error = typeof query.error === "string" ? query.error : null;
  const invited = query.invited === "1";
  const owner = canManageTeam(membership.role);

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">
          {membership.teamName}
        </h1>
        <p className="text-sm text-muted-foreground">
          Tenant <code>{membership.tenantId}</code>
        </p>
      </div>

      {error ? (
        <Alert variant="destructive">
          <AlertTitle>Team action failed</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}
      {invited ? (
        <Alert>
          <AlertTitle>Invitation sent</AlertTitle>
          <AlertDescription>
            The invited person will receive a single-use team invitation email.
          </AlertDescription>
        </Alert>
      ) : null}

      <Card>
        <CardHeader>
          <CardTitle>Members</CardTitle>
          <CardDescription>
            Your role: <Badge variant="secondary">{membership.role}</Badge>
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {members.map((member) => (
            <div
              key={member.id}
              className="flex flex-wrap items-center justify-between gap-3 border-b border-border pb-3 last:border-b-0 last:pb-0"
            >
              <div>
                <p className="text-sm font-medium">{member.name || member.email}</p>
                <p className="text-xs text-muted-foreground">{member.email}</p>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                {owner ? (
                  <form action={updateTeamMemberRoleAction} className="flex items-center gap-2">
                    <input type="hidden" name="teamId" value={teamId} />
                    <input type="hidden" name="memberId" value={member.id} />
                    <select
                      name="role"
                      defaultValue={member.role}
                      aria-label={`Role for ${member.email}`}
                      className="h-8 rounded-lg border border-input bg-background px-2 text-sm"
                    >
                      {TEAM_ROLES.map((role) => (
                        <option key={role} value={role}>
                          {role}
                        </option>
                      ))}
                    </select>
                    <Button type="submit" variant="outline" size="sm">
                      Update
                    </Button>
                  </form>
                ) : (
                  <Badge variant="secondary">{member.role}</Badge>
                )}
                {owner ? (
                  <form action={removeTeamMemberAction}>
                    <input type="hidden" name="teamId" value={teamId} />
                    <input type="hidden" name="memberId" value={member.id} />
                    <Button type="submit" variant="destructive" size="sm">
                      Remove
                    </Button>
                  </form>
                ) : null}
              </div>
            </div>
          ))}
        </CardContent>
      </Card>

      {owner ? (
        <Card>
          <CardHeader>
            <CardTitle>Invite a team member</CardTitle>
            <CardDescription>
              Owners can invite an email address as owner, developer or billing.
              The invitation is sent through the SAP message endpoint using this
              team&apos;s encrypted tenant credential.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <form action={inviteTeamMemberAction} className="space-y-3">
              <input type="hidden" name="teamId" value={teamId} />
              <div className="grid gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <Label htmlFor="invite-email">Email address</Label>
                  <Input id="invite-email" name="email" type="email" required />
                </div>
                <div className="space-y-1">
                  <Label htmlFor="invite-role">Role</Label>
                  <select
                    id="invite-role"
                    name="role"
                    defaultValue="developer"
                    className="h-8 w-full rounded-lg border border-input bg-background px-2 text-sm"
                  >
                    {TEAM_ROLES.map((role) => (
                      <option key={role} value={role}>
                        {role}
                      </option>
                    ))}
                  </select>
                </div>
              </div>
              <Button type="submit">Send invitation</Button>
            </form>
          </CardContent>
        </Card>
      ) : null}

      {owner ? (
        <>
          <Separator />
          <Card>
            <CardHeader>
              <CardTitle>Invitations</CardTitle>
              <CardDescription>
                Pending and recent invitations. Invitation tokens are never
                stored in plaintext.
              </CardDescription>
            </CardHeader>
            <CardContent className="space-y-2 text-sm">
              {invites.length === 0 ? (
                <p className="text-muted-foreground">No invitations yet.</p>
              ) : (
                invites.map((invite) => (
                  <div key={invite.id} className="flex flex-wrap items-center gap-2">
                    <span>{invite.email}</span>
                    <Badge variant="secondary">{invite.role}</Badge>
                    <span className="text-xs text-muted-foreground">
                      {invite.acceptedAt
                        ? "accepted"
                        : invite.revokedAt
                          ? "revoked"
                          : invite.expiresAt.getTime() < Date.now()
                            ? "expired"
                            : "pending"}
                    </span>
                  </div>
                ))
              )}
            </CardContent>
          </Card>
        </>
      ) : null}
    </div>
  );
}
