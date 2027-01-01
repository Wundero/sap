import Link from "next/link";
import { notFound, redirect } from "next/navigation";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
} from "@sam-audio/ui";
import { FormPanel } from "@/components/form-panel";
import { TeamNav } from "@/components/team-nav";
import { getDb } from "@/lib/server/db";
import { panelErrorMessage, requireTeamSap } from "@/lib/server/panel-api";
import { getSessionUser } from "@/lib/server/session";
import { canManageApps, getTeamMembership } from "@/lib/server/teams";
import { createAppAction } from "./actions";

export const dynamic = "force-dynamic";

export default async function AppsPage({
  params,
  searchParams,
}: {
  params: Promise<{ teamId: string }>;
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const user = await getSessionUser();
  if (!user) redirect("/sign-in");
  const { teamId } = await params;
  const membership = await getTeamMembership(getDb(), user.id, teamId);
  if (!membership) notFound();
  const query = await searchParams;
  const cursor = typeof query.cursor === "string" ? query.cursor : undefined;
  const deleted = query.deleted === "1";
  const manage = canManageApps(membership.role);

  let apps: Array<{
    id: string;
    name: string;
    version: number;
    created_at: string;
    updated_at: string;
  }> = [];
  let nextCursor: string | null = null;
  let listError: string | null = null;
  try {
    const { client } = await requireTeamSap(user.id, teamId, "view");
    const page = await client.apps.list({ limit: 50, cursor });
    apps = page.items;
    nextCursor = page.next_cursor;
  } catch (error) {
    listError = panelErrorMessage(error);
  }

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">
          Apps · {membership.teamName}
        </h1>
        <TeamNav teamId={teamId} membership={membership} />
      </div>

      {deleted ? (
        <Alert>
          <AlertTitle>App deleted</AlertTitle>
          <AlertDescription>
            The app and its content were removed through the public API.
          </AlertDescription>
        </Alert>
      ) : null}
      {listError ? (
        <Alert variant="destructive">
          <AlertTitle>Could not load apps</AlertTitle>
          <AlertDescription>{listError}</AlertDescription>
        </Alert>
      ) : null}

      <Card>
        <CardHeader>
          <CardTitle>Apps</CardTitle>
          <CardDescription>
            Apps own recordings, transcripts, API keys and OAuth clients. All
            changes use the public tenant API with this team&apos;s credential.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {apps.length === 0 && !listError ? (
            <p className="text-sm text-muted-foreground">No apps yet.</p>
          ) : (
            <div className="space-y-3">
              {apps.map((app) => (
                <div
                  key={app.id}
                  className="flex flex-wrap items-center justify-between gap-3 rounded-lg border border-border p-3"
                >
                  <div>
                    <Link
                      href={`/teams/${encodeURIComponent(teamId)}/apps/${encodeURIComponent(app.id)}`}
                      className="font-medium hover:underline"
                    >
                      {app.name}
                    </Link>
                    <p className="text-xs text-muted-foreground">
                      <code>{app.id}</code> · version {app.version}
                    </p>
                  </div>
                  <Link
                    href={`/teams/${encodeURIComponent(teamId)}/apps/${encodeURIComponent(app.id)}`}
                    className="text-sm text-primary hover:underline"
                  >
                    Manage
                  </Link>
                </div>
              ))}
            </div>
          )}
          {nextCursor ? (
            <Link
              href={`/teams/${encodeURIComponent(teamId)}/apps?cursor=${encodeURIComponent(nextCursor)}`}
              className="text-sm text-primary hover:underline"
            >
              Next page
            </Link>
          ) : null}
        </CardContent>
      </Card>

      {manage ? (
        <Card>
          <CardHeader>
            <CardTitle>Create an app</CardTitle>
            <CardDescription>
              Apps are unique by name within this tenant.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <FormPanel
              action={createAppAction}
              submitLabel="Create app"
              pendingLabel="Creating…"
              resetOnSuccess
            >
              <input type="hidden" name="teamId" value={teamId} />
              <div className="space-y-1">
                <Label htmlFor="new-app-name">App name</Label>
                <Input id="new-app-name" name="name" required maxLength={200} />
              </div>
            </FormPanel>
          </CardContent>
        </Card>
      ) : (
        <Alert>
          <AlertTitle>Read-only app access</AlertTitle>
          <AlertDescription>
            Your role is <Badge variant="secondary">{membership.role}</Badge>.
            Owners and developers can create, edit and delete apps and
            credentials.
          </AlertDescription>
        </Alert>
      )}
    </div>
  );
}
