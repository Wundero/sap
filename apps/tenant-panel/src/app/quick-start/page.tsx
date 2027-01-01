import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@sam-audio/ui";

export const dynamic = "force-dynamic";

export default function QuickStartPage() {
  return (
    <div className="space-y-4">
      <h1 className="text-2xl font-semibold tracking-tight">Quick start</h1>
      <Card>
        <CardHeader>
          <CardTitle>Recording quick start</CardTitle>
          <CardDescription>
            This placeholder is completed in the apps and clients pages slice.
            It will create a demo app with credentials and record a first
            transcript using only the public SAP API.
          </CardDescription>
        </CardHeader>
        <CardContent className="text-sm text-muted-foreground">
          Tenant credentials are stored encrypted on the server and are never
          sent to the browser.
        </CardContent>
      </Card>
    </div>
  );
}
