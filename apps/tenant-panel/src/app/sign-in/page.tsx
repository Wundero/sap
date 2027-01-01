import Link from "next/link";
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
import { SignInForm } from "@/components/sign-in-form";
import { panelConfig } from "@/config/panel";
import { configuredOidcProvider, readTenantEnv } from "@/lib/server/env";
import { getSessionUser } from "@/lib/server/session";

export const dynamic = "force-dynamic";

const ERROR_MESSAGES: Record<string, string> = {
  invalid_token: "That sign-in link is invalid or has expired.",
  invalid_callback_request: "The sign-in attempt could not be verified.",
  signup_closed: "Public sign-up is closed on this deployment.",
};

export default async function SignInPage({
  searchParams,
}: {
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const user = await getSessionUser().catch(() => null);
  if (user) redirect("/");
  const params = await searchParams;
  const inviteToken =
    typeof params.invite === "string" ? params.invite : undefined;
  const initialEmail =
    typeof params.email === "string" ? params.email : undefined;
  const verified = params.verified === "1";
  const errorCode = typeof params.error === "string" ? params.error : undefined;

  let oidc: { providerId: "oidc"; label: string } | null = null;
  let configError: string | null = null;
  try {
    oidc = configuredOidcProvider(readTenantEnv());
  } catch {
    configError = "The tenant panel environment is incomplete.";
  }

  return (
    <div className="mx-auto max-w-md space-y-4 py-10">
      <Card>
        <CardHeader>
          <CardTitle>Sign in to {panelConfig.name}</CardTitle>
          <CardDescription>
            {inviteToken
              ? "Sign in with the invited email address to accept your team invitation."
              : "Enter your email address and we will send a single-use sign-in link."}
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {verified ? (
            <Alert>
              <AlertTitle>Email verified</AlertTitle>
              <AlertDescription>
                Request a sign-in link for the same address to continue.
              </AlertDescription>
            </Alert>
          ) : null}
          {errorCode ? (
            <Alert variant="destructive">
              <AlertTitle>Sign-in not completed</AlertTitle>
              <AlertDescription>
                {ERROR_MESSAGES[errorCode] ??
                  `Sign-in failed (${errorCode.replaceAll("_", " ")}).`}
              </AlertDescription>
            </Alert>
          ) : null}
          {configError ? (
            <Alert variant="destructive">
              <AlertTitle>Configuration required</AlertTitle>
              <AlertDescription>
                Set TENANT_BASE_URL, TENANT_BETTER_AUTH_SECRET and
                TENANT_ENCRYPTION_KEY for this deployment.
              </AlertDescription>
            </Alert>
          ) : (
            <SignInForm
              initialEmail={initialEmail}
              inviteToken={inviteToken}
              oidc={oidc}
            />
          )}
          <p className="text-sm text-muted-foreground">
            New to this deployment?{" "}
            <Link href="/sign-up" className="underline">
              Sign up
            </Link>
          </p>
        </CardContent>
      </Card>
    </div>
  );
}
