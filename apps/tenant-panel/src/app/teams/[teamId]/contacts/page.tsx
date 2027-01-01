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
  Separator,
} from "@sam-audio/ui";
import { FormPanel } from "@/components/form-panel";
import { TeamNav } from "@/components/team-nav";
import { CONTACT_PURPOSES } from "@/lib/constants";
import { formatDateTime } from "@/lib/format";
import { getDb } from "@/lib/server/db";
import { panelErrorMessage, requireTeamSap } from "@/lib/server/panel-api";
import { getSessionUser } from "@/lib/server/session";
import { canManageBilling, getTeamMembership } from "@/lib/server/teams";
import {
  createContactAction,
  deleteContactAction,
  resendContactVerificationAction,
  updateContactPreferencesAction,
} from "./actions";

export const dynamic = "force-dynamic";

export default async function ContactsPage({
  params,
}: {
  params: Promise<{ teamId: string }>;
}) {
  const user = await getSessionUser();
  if (!user) redirect("/sign-in");
  const { teamId } = await params;
  const membership = await getTeamMembership(getDb(), user.id, teamId);
  if (!membership) notFound();
  const manage = canManageBilling(membership.role);

  let contacts: Array<{
    id: string;
    purpose: string;
    address: string;
    verified: boolean;
    verified_at: string | null;
    created_at: string;
  }> = [];
  const preferences = new Map<
    string,
    {
      budget_alert: boolean;
      credential_created: boolean;
      credential_expiring: boolean;
    }
  >();
  let loadError: string | null = null;
  try {
    const { client } = await requireTeamSap(user.id, teamId, "view");
    const list = await client.contacts.list();
    contacts = list.items;
    const prefResults = await Promise.allSettled(
      contacts.map((contact) => client.contacts.getPreferences(contact.id)),
    );
    prefResults.forEach((result, index) => {
      const contact = contacts[index];
      if (contact && result.status === "fulfilled") {
        preferences.set(contact.id, result.value);
      }
    });
  } catch (error) {
    loadError = panelErrorMessage(error);
  }

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">
          Contacts · {membership.teamName}
        </h1>
        <TeamNav teamId={teamId} membership={membership} />
      </div>

      {loadError ? (
        <Alert variant="destructive">
          <AlertTitle>Could not load contacts</AlertTitle>
          <AlertDescription>{loadError}</AlertDescription>
        </Alert>
      ) : null}

      <Card>
        <CardHeader>
          <CardTitle>Billing, security and general contacts</CardTitle>
          <CardDescription>
            Verified contacts receive the tenant&apos;s billing, security and
            general messages. Addresses start unverified until their link is
            confirmed.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {contacts.length === 0 && !loadError ? (
            <p className="text-sm text-muted-foreground">No contacts yet.</p>
          ) : (
            contacts.map((contact) => {
              const prefs = preferences.get(contact.id);
              return (
                <div
                  key={contact.id}
                  className="space-y-3 rounded-lg border border-border p-3"
                >
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-medium">{contact.address}</span>
                    <Badge variant="secondary">{contact.purpose}</Badge>
                    {contact.verified ? (
                      <Badge>verified</Badge>
                    ) : (
                      <Badge variant="outline">unverified</Badge>
                    )}
                    <span className="text-xs text-muted-foreground">
                      added {formatDateTime(contact.created_at)}
                      {contact.verified_at
                        ? ` · verified ${formatDateTime(contact.verified_at)}`
                        : ""}
                    </span>
                  </div>

                  {manage ? (
                    <div className="flex flex-wrap gap-2">
                      {!contact.verified ? (
                        <FormPanel
                          action={resendContactVerificationAction}
                          submitLabel="Resend verification"
                          pendingLabel="Resending…"
                          className="flex items-center gap-2"
                        >
                          <input type="hidden" name="teamId" value={teamId} />
                          <input
                            type="hidden"
                            name="contactId"
                            value={contact.id}
                          />
                        </FormPanel>
                      ) : null}
                      <FormPanel
                        action={deleteContactAction}
                        submitLabel="Delete contact"
                        pendingLabel="Deleting…"
                        className="flex items-center gap-2"
                      >
                        <input type="hidden" name="teamId" value={teamId} />
                        <input
                          type="hidden"
                          name="contactId"
                          value={contact.id}
                        />
                      </FormPanel>
                    </div>
                  ) : null}

                  {manage && prefs ? (
                    <FormPanel
                      action={updateContactPreferencesAction}
                      submitLabel="Save preferences"
                      pendingLabel="Saving…"
                    >
                      <input type="hidden" name="teamId" value={teamId} />
                      <input
                        type="hidden"
                        name="contactId"
                        value={contact.id}
                      />
                      <div className="flex flex-wrap gap-4 text-sm">
                        <label className="flex items-center gap-2">
                          <input
                            type="checkbox"
                            name="budgetAlert"
                            defaultChecked={prefs.budget_alert}
                          />
                          Budget alerts
                        </label>
                        <label className="flex items-center gap-2">
                          <input
                            type="checkbox"
                            name="credentialCreated"
                            defaultChecked={prefs.credential_created}
                          />
                          Credential created
                        </label>
                        <label className="flex items-center gap-2">
                          <input
                            type="checkbox"
                            name="credentialExpiring"
                            defaultChecked={prefs.credential_expiring}
                          />
                          Credential expiring
                        </label>
                      </div>
                    </FormPanel>
                  ) : null}
                </div>
              );
            })
          )}

          {manage ? (
            <>
              <Separator />
              <div className="space-y-2">
                <h3 className="text-sm font-medium">Add a contact</h3>
                <FormPanel
                  action={createContactAction}
                  submitLabel="Add contact"
                  pendingLabel="Adding…"
                  resetOnSuccess
                >
                  <input type="hidden" name="teamId" value={teamId} />
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label htmlFor="contact-purpose">Purpose</Label>
                      <select
                        id="contact-purpose"
                        name="purpose"
                        className="h-8 w-full rounded-lg border border-input bg-background px-2 text-sm"
                      >
                        {CONTACT_PURPOSES.map((purpose) => (
                          <option key={purpose} value={purpose}>
                            {purpose}
                          </option>
                        ))}
                      </select>
                    </div>
                    <div className="space-y-1">
                      <Label htmlFor="contact-address">Email address</Label>
                      <Input
                        id="contact-address"
                        name="address"
                        type="email"
                        required
                      />
                    </div>
                  </div>
                </FormPanel>
              </div>
            </>
          ) : (
            <Alert>
              <AlertTitle>Read-only contacts access</AlertTitle>
              <AlertDescription>
                Owners and billing members can manage contacts. Your role is{" "}
                <Badge variant="secondary">{membership.role}</Badge>.
              </AlertDescription>
            </Alert>
          )}

          <p className="text-xs text-muted-foreground">
            Optional alert emails include an unsubscribe link handled at{" "}
            <Link href="/unsubscribe" className="underline">
              /unsubscribe
            </Link>
            .
          </p>
        </CardContent>
      </Card>
    </div>
  );
}
