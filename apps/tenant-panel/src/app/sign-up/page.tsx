import Link from "next/link";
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
import { SignupForm } from "@/components/sign-up-form";
import { panelConfig } from "@/config/panel";
import { loadSignupOptions } from "@/lib/server/signup";

export const dynamic = "force-dynamic";

export default async function SignUpPage() {
  let options;
  try {
    options = await loadSignupOptions();
  } catch {
    return (
      <div className="mx-auto max-w-md space-y-4 py-10">
        <Card>
          <CardHeader>
            <CardTitle>Create a {panelConfig.name} tenant</CardTitle>
            <CardDescription>Sign-up is not available right now.</CardDescription>
          </CardHeader>
          <CardContent>
            <Alert variant="destructive">
              <AlertTitle>Sign-up unavailable</AlertTitle>
              <AlertDescription>
                The public sign-up options could not be loaded from the SAP API.
                Check the panel configuration and try again.
              </AlertDescription>
            </Alert>
          </CardContent>
        </Card>
      </div>
    );
  }

  return (
    <div className="mx-auto max-w-md space-y-4 py-10">
      <Card>
        <CardHeader>
          <CardTitle>Create a {panelConfig.name} tenant</CardTitle>
          <CardDescription>
            Sign-up mode on this deployment: <strong>{options.mode}</strong>.
            Every mode verifies your email before releasing a tenant credential.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <SignupForm options={options} />
          <p className="text-sm text-muted-foreground">
            Already have an account?{" "}
            <Link href="/sign-in" className="underline">
              Sign in
            </Link>
          </p>
        </CardContent>
      </Card>
    </div>
  );
}
