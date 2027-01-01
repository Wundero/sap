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
import { SignInButtons } from "@/components/sign-in-buttons";
import { configuredProviderLabels, readAdminEnv } from "@/lib/server/env";
import { getPanelSession } from "@/lib/server/session";

export const dynamic = "force-dynamic";

const ERROR_MESSAGES: Record<string, string> = {
  access_revoked: "Your access to this panel has been removed.",
  not_authorized: "This account is not invited or in an allowed company group.",
  mfa_required: "This deployment requires a second-factor sign-in.",
  invalid_provider: "The identity provider response could not be verified.",
  invalid_state: "The sign-in attempt expired. Try again.",
  invalid_saml_response: "The SAML response could not be verified.",
  account_not_linked: "This identity could not be linked to an account.",
};

function errorMessage(code: string | undefined): string | null {
  if (!code) return null;
  return (
    ERROR_MESSAGES[code] ??
    `Sign-in failed (${code.replaceAll("_", " ")}).`
  );
}

export default async function SignInPage({
  searchParams,
}: {
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const state = await getPanelSession().catch(() => null);
  if (state?.status === "authorized") redirect("/");

  const params = await searchParams;
  const errorCode =
    typeof params.error === "string" ? params.error : undefined;
  const reauth = params.reauth === "1";

  let providers: Array<{ providerId: "oidc" | "saml"; label: string }> = [];
  let configError: string | null = null;
  try {
    providers = configuredProviderLabels(readAdminEnv());
  } catch {
    configError = "The admin panel authentication environment is incomplete.";
  }

  return (
    <div className="mx-auto max-w-md space-y-4 py-10">
      <Card>
        <CardHeader>
          <CardTitle>Sign in to SAP Admin</CardTitle>
          <CardDescription>
            Use your organization account. There is no public sign-up; access
            requires an invite, the first-owner identity, or an allowed company
            group.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {reauth ? (
            <Alert>
              <AlertTitle>Confirm your identity again</AlertTitle>
              <AlertDescription>
                This is a sensitive action. Sign in again to continue.
              </AlertDescription>
            </Alert>
          ) : null}
          {errorCode ? (
            <Alert variant="destructive">
              <AlertTitle>Sign-in not completed</AlertTitle>
              <AlertDescription>
                {errorMessage(errorCode)}
              </AlertDescription>
            </Alert>
          ) : null}
          {configError ? (
            <Alert variant="destructive">
              <AlertTitle>Configuration required</AlertTitle>
              <AlertDescription>
                Configure an OIDC or SAML identity provider for this
                deployment. See the admin panel documentation.
              </AlertDescription>
            </Alert>
          ) : null}
          {providers.length > 0 ? (
            <SignInButtons providers={providers} reauth={reauth} />
          ) : !configError ? (
            <p className="text-sm text-muted-foreground">
              No identity provider is configured. Set ADMIN_OIDC_* or
              ADMIN_SAML_* for this deployment.
            </p>
          ) : null}
        </CardContent>
      </Card>
    </div>
  );
}
