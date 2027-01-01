import { redirect } from "next/navigation";
import {
  Badge,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Separator,
} from "@sam-audio/ui";
import { SignOutButton } from "@/components/sign-out-button";
import { getPanelSession } from "@/lib/server/session";

export const dynamic = "force-dynamic";

export default async function HomePage() {
  const state = await getPanelSession();
  if (state.status === "unauthenticated") redirect("/sign-in");
  if (state.status === "denied") {
    redirect(`/denied?reason=${state.reason}`);
  }

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">SAP Admin</h1>
        <p className="text-sm text-muted-foreground">
          Deployment control panel. Reporting and operations pages are added
          in later slices; this shell covers sign-in and access.
        </p>
      </div>
      <Card>
        <CardHeader>
          <CardTitle>Signed in</CardTitle>
          <CardDescription>
            {state.user.name} · {state.user.email}
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          <div className="flex flex-wrap items-center gap-2 text-sm">
            <span className="text-muted-foreground">Panel role</span>
            <Badge>{state.role}</Badge>
          </div>
          <div className="space-y-1 text-sm">
            <p>
              <span className="text-muted-foreground">Subject: </span>
              <code>{state.subject}</code>
            </p>
            <p>
              <span className="text-muted-foreground">Issuer: </span>
              <code>{state.issuer}</code>
            </p>
            <p>
              <span className="text-muted-foreground">Sign-in: </span>
              {state.session.createdAt.toISOString()}
            </p>
          </div>
          <Separator />
          <div className="space-y-1 text-sm">
            <p className="text-muted-foreground">Admin scopes for this role</p>
            <div className="flex flex-wrap gap-2">
              {state.scopes.map((scope) => (
                <Badge key={scope} variant="secondary">
                  {scope}
                </Badge>
              ))}
            </div>
          </div>
          <Separator />
          <SignOutButton />
        </CardContent>
      </Card>
    </div>
  );
}
