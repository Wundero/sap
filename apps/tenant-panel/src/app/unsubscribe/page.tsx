import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
} from "@sam-audio/ui";
import { FormPanel } from "@/components/form-panel";
import { unsubscribeAction } from "./actions";

export const dynamic = "force-dynamic";

export default async function UnsubscribePage({
  searchParams,
}: {
  searchParams: Promise<Record<string, string | string[] | undefined>>;
}) {
  const params = await searchParams;
  const token = typeof params.token === "string" ? params.token : "";

  return (
    <div className="mx-auto max-w-md space-y-4 py-10">
      <Card>
        <CardHeader>
          <CardTitle>Unsubscribe from optional messages</CardTitle>
          <CardDescription>
            This applies to optional budget and credential messages for the
            address that received the link.
          </CardDescription>
        </CardHeader>
        <CardContent>
          {token ? (
            <FormPanel action={unsubscribeAction} submitLabel="Unsubscribe">
              <input type="hidden" name="token" value={token} />
            </FormPanel>
          ) : (
            <FormPanel
              action={unsubscribeAction}
              submitLabel="Unsubscribe"
            >
              <div className="space-y-1">
                <Label htmlFor="unsubscribe-token">Unsubscribe token</Label>
                <Input id="unsubscribe-token" name="token" required />
              </div>
            </FormPanel>
          )}
        </CardContent>
      </Card>
    </div>
  );
}
