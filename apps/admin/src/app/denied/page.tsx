import { redirect } from "next/navigation";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@sam-audio/ui";
import { SignOutButton } from "@/components/sign-out-button";
import { getPanelSession } from "@/lib/server/session";

export const dynamic = "force-dynamic";

const REASONS: Record<string, string> = {
  not_authorized: "You are signed in, but this account is not authorized for the admin panel.",
  access_revoked: "Your access to the admin panel has been removed.",
  mfa_required: "This deployment requires a second-factor sign-in.",
};

export default async function DeniedPage({
  searchParams,
}: {
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const state = await getPanelSession().catch(() => null);
  if (!state || state.status === "unauthenticated") redirect("/sign-in");
  if (state.status === "authorized") redirect("/");
  const params = await searchParams;
  const reason =
    typeof params.reason === "string" ? params.reason : state.reason;

  return (
    <div className="mx-auto max-w-md space-y-4 py-10">
      <Card>
        <CardHeader>
          <CardTitle>No access</CardTitle>
          <CardDescription>{state.user.email}</CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <Alert variant="destructive">
            <AlertTitle>Access denied</AlertTitle>
            <AlertDescription>
              {REASONS[reason] ?? REASONS.not_authorized}
            </AlertDescription>
          </Alert>
          <p className="text-sm text-muted-foreground">
            Ask a deployment owner to invite this identity or add your company
            group to the allowed groups.
          </p>
          <SignOutButton />
        </CardContent>
      </Card>
    </div>
  );
}
