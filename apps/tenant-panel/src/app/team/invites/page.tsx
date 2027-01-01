import { redirect } from "next/navigation";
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
} from "@sam-audio/ui";
import { SignOutButton } from "@/components/sign-out-button";
import { getDb } from "@/lib/server/db";
import { getSessionUser } from "@/lib/server/session";
import { findPendingInvite, normalizeEmail } from "@/lib/server/teams";
import { acceptInviteAction } from "./actions";

export const dynamic = "force-dynamic";

export default async function TeamInvitePage({
  searchParams,
}: {
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const params = await searchParams;
  const token = typeof params.token === "string" ? params.token : "";
  const error = typeof params.error === "string" ? params.error : null;
  if (!token) redirect("/sign-in");
  const user = await getSessionUser();
  if (!user) redirect(`/sign-in?invite=${encodeURIComponent(token)}`);
  const invite = await findPendingInvite(getDb(), token);

  if (!invite) {
    return (
      <div className="mx-auto max-w-md py-10">
        <Card>
          <CardHeader>
            <CardTitle>Team invitation</CardTitle>
            <CardDescription>This invitation is invalid or expired.</CardDescription>
          </CardHeader>
          <CardContent>
            <SignOutButton />
          </CardContent>
        </Card>
      </div>
    );
  }

  const matches = normalizeEmail(invite.email) === normalizeEmail(user.email);
  return (
    <div className="mx-auto max-w-md space-y-4 py-10">
      <Card>
        <CardHeader>
          <CardTitle>Join {invite.teamName}</CardTitle>
          <CardDescription>
            Invitation for {invite.email} as <Badge variant="secondary">{invite.role}</Badge>
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {error ? (
            <Alert variant="destructive">
              <AlertTitle>Could not accept invitation</AlertTitle>
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          ) : null}
          {!matches ? (
            <Alert variant="destructive">
              <AlertTitle>Wrong account</AlertTitle>
              <AlertDescription>
                You are signed in as {user.email}, but this invitation is for{" "}
                {invite.email}. Sign out and use the invited email address.
              </AlertDescription>
            </Alert>
          ) : (
            <form action={acceptInviteAction}>
              <input type="hidden" name="token" value={token} />
              <Button type="submit" className="w-full">
                Accept invitation
              </Button>
            </form>
          )}
          <SignOutButton />
        </CardContent>
      </Card>
    </div>
  );
}
