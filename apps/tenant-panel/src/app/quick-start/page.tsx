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
import { getDb } from "@/lib/server/db";
import { readTenantEnv } from "@/lib/server/env";
import { getSessionUser } from "@/lib/server/session";
import {
  canManageApps,
  getTeamMembership,
  listTeamsForUser,
} from "@/lib/server/teams";
import { runQuickStartAction } from "./actions";

export const dynamic = "force-dynamic";

export default async function QuickStartPage({
  searchParams,
}: {
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const user = await getSessionUser();
  if (!user) redirect("/sign-in");
  const query = await searchParams;
  const requestedTeamId =
    typeof query.team === "string" ? query.team : undefined;
  const teams = await listTeamsForUser(getDb(), user.id);

  let teamId: string | null = null;
  let membership = null;
  if (requestedTeamId) {
    membership = await getTeamMembership(getDb(), user.id, requestedTeamId);
    if (!membership) notFound();
    teamId = requestedTeamId;
  } else if (teams.length === 1) {
    teamId = teams[0]!.teamId;
    membership = teams[0]!;
  }

  if (!teamId || !membership) {
    return (
      <div className="space-y-6">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">Quick start</h1>
          <p className="text-sm text-muted-foreground">
            Choose a team to run a guided app-to-transcript example.
          </p>
        </div>
        {teams.length === 0 ? (
          <Card>
            <CardHeader>
              <CardTitle>No team yet</CardTitle>
              <CardDescription>
                Create or verify a tenant at{" "}
                <Link href="/sign-up" className="underline">
                  sign up
                </Link>{" "}
                first.
              </CardDescription>
            </CardHeader>
          </Card>
        ) : (
          <div className="grid gap-4 sm:grid-cols-2">
            {teams.map((team) => (
              <Card key={team.teamId}>
                <CardHeader>
                  <CardTitle>{team.teamName}</CardTitle>
                  <CardDescription>
                    Tenant <code>{team.tenantId}</code>
                  </CardDescription>
                </CardHeader>
                <CardContent>
                  <Link
                    href={`/quick-start?team=${encodeURIComponent(team.teamId)}`}
                    className="text-sm text-primary hover:underline"
                  >
                    Start quick start
                  </Link>
                </CardContent>
              </Card>
            ))}
          </div>
        )}
      </div>
    );
  }

  let sapBaseUrl = "the configured SAP API";
  try {
    sapBaseUrl = readTenantEnv().sapBaseUrl;
  } catch {
    // The panel config error is shown on sign-in; keep the page renderable.
  }
  const canRun = canManageApps(membership.role);

  const snippet = `import { createSapClient } from "@sam-audio/server-sdk";
import { readFile } from "node:fs/promises";

const baseUrl = "${sapBaseUrl}";
const client = createSapClient({
  baseUrl,
  credential: process.env.SAP_APP_KEY!,
});

const file = await readFile("sample.wav");
const audio = await client.audio.upload(file, { contentType: "audio/wav" });
const job = await client.jobs.create({
  audio_id: audio.id,
  policy: { language: "en" },
});

let current = await client.jobs.get(job.id);
while (current.status === "queued" || current.status === "running") {
  await new Promise((resolve) => setTimeout(resolve, 1500));
  current = await client.jobs.get(job.id);
}
console.log(current.status === "succeeded" ? current.result : current.error);`;

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">Quick start</h1>
        <p className="text-sm text-muted-foreground">
          {membership.teamName} · role{" "}
          <Badge variant="secondary">{membership.role}</Badge>
        </p>
        <Link
          href={`/teams/${encodeURIComponent(teamId)}`}
          className="text-sm text-primary hover:underline"
        >
          Back to team
        </Link>
      </div>

      <Card>
        <CardHeader>
          <CardTitle>From sign-up to a first transcript</CardTitle>
          <CardDescription>
            This flow creates a new app, mints an app API key, uploads your
            audio through the public API and polls a transcription job until the
            transcript is ready. The key is shown once and never stored by the
            panel.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {!canRun ? (
            <Alert>
              <AlertTitle>Read-only quick start</AlertTitle>
              <AlertDescription>
                Owners and developers can create the quick-start app and key.
                Your role is <Badge variant="secondary">{membership.role}</Badge>.
              </AlertDescription>
            </Alert>
          ) : (
            <FormPanel
              action={runQuickStartAction}
              submitLabel="Create app and transcribe"
              pendingLabel="Uploading and transcribing…"
            >
              <input type="hidden" name="teamId" value={teamId} />
              <div className="grid gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <Label htmlFor="quick-app-name">New app name</Label>
                  <Input
                    id="quick-app-name"
                    name="appName"
                    defaultValue="Quick start app"
                    maxLength={200}
                  />
                </div>
                <div className="space-y-1">
                  <Label htmlFor="quick-language">Language</Label>
                  <Input
                    id="quick-language"
                    name="language"
                    defaultValue="en"
                    maxLength={16}
                  />
                </div>
              </div>
              <div className="space-y-1">
                <Label htmlFor="quick-audio">Sample audio file</Label>
                <Input
                  id="quick-audio"
                  name="audio"
                  type="file"
                  accept="audio/*"
                  required
                />
                <p className="text-xs text-muted-foreground">
                  Use a short spoken clip (up to 25 MB) so the job finishes while
                  the panel waits.
                </p>
              </div>
            </FormPanel>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Executable API steps</CardTitle>
          <CardDescription>
            You can also run the same flow yourself with the app key shown once
            above and the published server SDK.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-2">
          <pre className="overflow-x-auto rounded-lg border border-border bg-muted/40 p-3 text-xs">
            <code>{snippet}</code>
          </pre>
          <p className="text-xs text-muted-foreground">
            Set <code>SAP_APP_KEY</code> to the one-time key, install{" "}
            <code>@sam-audio/server-sdk</code>, and run the script from a
            server-side environment. The SAP API base URL for this panel is{" "}
            <code>{sapBaseUrl}</code>.
          </p>
        </CardContent>
      </Card>
    </div>
  );
}
