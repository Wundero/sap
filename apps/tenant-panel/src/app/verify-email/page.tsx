import Link from "next/link";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Button,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
} from "@sam-audio/ui";

export const dynamic = "force-dynamic";

export default async function VerifyEmailPage({
  searchParams,
}: {
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const params = await searchParams;
  const token = typeof params.token === "string" ? params.token : undefined;
  const claim = typeof params.claim === "string" ? params.claim : undefined;
  const status = typeof params.status === "string" ? params.status : undefined;
  const error = typeof params.error === "string" ? params.error : undefined;

  return (
    <div className="mx-auto max-w-md space-y-4 py-10">
      <Card>
        <CardHeader>
          <CardTitle>Verify your email</CardTitle>
          <CardDescription>
            Confirm this verification link to finish sign-up or sign in.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {token ? (
            <form
              method="post"
              action="/api/verify-email"
              className="space-y-3"
            >
              <input type="hidden" name="token" value={token} />
              <Button type="submit" className="w-full">
                Verify email
              </Button>
            </form>
          ) : null}
          {claim ? (
            <form
              method="post"
              action="/api/verify-email/claim"
              className="space-y-3"
            >
              <input type="hidden" name="claim_token" value={claim} />
              <p className="text-sm text-muted-foreground">
                This browser did not start the sign-up. Enter the verified email
                address to finish linking the tenant to your account.
              </p>
              <div className="space-y-1">
                <Label htmlFor="claim-email">Email address</Label>
                <Input id="claim-email" name="email" type="email" required />
              </div>
              <div className="space-y-1">
                <Label htmlFor="claim-name">Team name (optional)</Label>
                <Input id="claim-name" name="tenantName" maxLength={200} />
              </div>
              <Button type="submit" className="w-full">
                Continue
              </Button>
            </form>
          ) : null}
          {status === "contact_verified" ? (
            <Alert>
              <AlertTitle>Contact email verified</AlertTitle>
              <AlertDescription>
                This address will now receive the SAP messages selected for its
                contact purpose.
              </AlertDescription>
            </Alert>
          ) : null}
          {status === "pending" ? (
            <Alert>
              <AlertTitle>Waiting for approval</AlertTitle>
              <AlertDescription>
                Your email is verified and your tenant request is waiting for a
                deployment admin. Once approved, recover your sign-up link on{" "}
                <Link href="/sign-up" className="underline">
                  the sign-up page
                </Link>{" "}
                to receive a new verification link and your tenant credential.
              </AlertDescription>
            </Alert>
          ) : null}
          {status === "unavailable" ? (
            <Alert variant="destructive">
              <AlertTitle>Verification unavailable</AlertTitle>
              <AlertDescription>
                This sign-up can no longer be activated. Contact the deployment
                admin.
              </AlertDescription>
            </Alert>
          ) : null}
          {error ? (
            <Alert variant="destructive">
              <AlertTitle>Verification failed</AlertTitle>
              <AlertDescription>
                The link is invalid, expired or already used.
              </AlertDescription>
            </Alert>
          ) : null}
          {!token && !claim && !status && !error ? (
            <p className="text-sm text-muted-foreground">
              Open the link from your verification email, or{" "}
              <Link href="/sign-up" className="underline">
                start sign-up
              </Link>
              .
            </p>
          ) : null}
        </CardContent>
      </Card>
    </div>
  );
}
