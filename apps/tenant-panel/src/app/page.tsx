import Link from "next/link";
import { redirect } from "next/navigation";
import {
  Badge,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@sam-audio/ui";
import { SignOutButton } from "@/components/sign-out-button";
import { getDb } from "@/lib/server/db";
import { getSessionUser } from "@/lib/server/session";
import { listTeamsForUser } from "@/lib/server/teams";

export const dynamic = "force-dynamic";

export default async function HomePage() {
  const user = await getSessionUser();
  if (!user) redirect("/sign-in");
  const teams = await listTeamsForUser(getDb(), user.id);

  return (
    <div className="space-y-6">
      <div className="flex flex-wrap items-start justify-between gap-4">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">Your teams</h1>
          <p className="text-sm text-muted-foreground">
            Signed in as {user.name ? `${user.name} · ` : ""}
            {user.email}
          </p>
        </div>
        <SignOutButton />
      </div>

      {teams.length === 0 ? (
        <Card>
          <CardHeader>
            <CardTitle>No team yet</CardTitle>
            <CardDescription>
              Create or verify a tenant at{" "}
              <Link href="/sign-up" className="underline">
                sign up
              </Link>
              , or accept a team invitation.
            </CardDescription>
          </CardHeader>
        </Card>
      ) : (
        <div className="grid gap-4 sm:grid-cols-2">
          {teams.map((team) => (
            <Card key={team.teamId}>
              <CardHeader>
                <CardTitle>
                  <Link href={`/teams/${team.teamId}`} className="hover:underline">
                    {team.teamName}
                  </Link>
                </CardTitle>
                <CardDescription>
                  Tenant <code>{team.tenantId}</code>
                </CardDescription>
              </CardHeader>
              <CardContent className="flex items-center justify-between gap-2">
                <Badge variant="secondary">{team.role}</Badge>
                <Link
                  href={`/teams/${team.teamId}`}
                  className="text-sm text-primary hover:underline"
                >
                  Manage team
                </Link>
              </CardContent>
            </Card>
          ))}
        </div>
      )}
    </div>
  );
}
