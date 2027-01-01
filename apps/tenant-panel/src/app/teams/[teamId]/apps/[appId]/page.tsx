import Link from "next/link";
import { notFound, redirect } from "next/navigation";
import { SapApiError } from "@sam-audio/server-sdk";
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
import { OAuthClientForm } from "@/components/oauth-client-form";
import { TeamNav } from "@/components/team-nav";
import {
  APP_SCOPES,
  OAUTH_CLIENT_TYPES,
} from "@/lib/constants";
import { getDb } from "@/lib/server/db";
import { panelErrorMessage, requireTeamSap } from "@/lib/server/panel-api";
import { getSessionUser } from "@/lib/server/session";
import { canManageApps, getTeamMembership } from "@/lib/server/teams";
import {
  approveMetadataDocumentAction,
  createKeyAction,
  createOAuthClientAction,
  createRegistrationTokenAction,
  deleteAppAction,
  revokeKeyAction,
  revokeOAuthClientAction,
  revokeRegistrationTokenAction,
  rotateKeyAction,
  rotateOAuthClientAction,
  updateAppAction,
} from "../actions";

export const dynamic = "force-dynamic";

function ScopeCheckboxes({ prefix }: { prefix: string }) {
  return (
    <div className="flex flex-wrap gap-3 text-sm">
      {APP_SCOPES.map((scope) => (
        <label key={scope} className="flex items-center gap-1.5">
          <input type="checkbox" name="scopes" value={scope} />
          <span id={`${prefix}-${scope}`}>{scope}</span>
        </label>
      ))}
    </div>
  );
}

export default async function AppDetailPage({
  params,
}: {
  params: Promise<{ teamId: string; appId: string }>;
}) {
  const user = await getSessionUser();
  if (!user) redirect("/sign-in");
  const { teamId, appId } = await params;
  const membership = await getTeamMembership(getDb(), user.id, teamId);
  if (!membership) notFound();
  const manage = canManageApps(membership.role);

  const { client } = await requireTeamSap(user.id, teamId, "view");
  let app;
  try {
    app = await client.apps.get(appId);
  } catch (error) {
    if (error instanceof SapApiError && error.status === 404) notFound();
    return (
      <div className="space-y-4">
        <Alert variant="destructive">
          <AlertTitle>Could not load app</AlertTitle>
          <AlertDescription>{panelErrorMessage(error)}</AlertDescription>
        </Alert>
        <Link
          href={`/teams/${encodeURIComponent(teamId)}/apps`}
          className="text-sm text-primary hover:underline"
        >
          Back to apps
        </Link>
      </div>
    );
  }

  const results = await Promise.allSettled([
    client.apps.deletionImpact(appId),
    client.apps.listKeys(appId, { limit: 100 }),
    client.apps.listOAuthClients(appId, { limit: 100 }),
    client.apps.listRegistrationTokens(appId, { limit: 100 }),
    client.apps.destinations(appId, { limit: 100 }),
    client.apps.speakerSources(appId, { limit: 100 }),
  ]);
  const impact =
    results[0].status === "fulfilled" ? results[0].value : null;
  const keys = results[1].status === "fulfilled" ? results[1].value.items : [];
  const clients =
    results[2].status === "fulfilled" ? results[2].value.items : [];
  const regTokens =
    results[3].status === "fulfilled" ? results[3].value.items : [];
  const destinations =
    results[4].status === "fulfilled" ? results[4].value.items : [];
  const speakerSources =
    results[5].status === "fulfilled" ? results[5].value.items : [];

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">{app.name}</h1>
        <TeamNav teamId={teamId} membership={membership} />
        <p className="mt-1 text-sm text-muted-foreground">
          App <code>{app.id}</code> · version {app.version}
        </p>
        <Link
          href={`/teams/${encodeURIComponent(teamId)}/apps`}
          className="text-sm text-primary hover:underline"
        >
          Back to apps
        </Link>
      </div>

      {!manage ? (
        <Alert>
          <AlertTitle>Read-only app access</AlertTitle>
          <AlertDescription>
            Owners and developers can edit apps and credentials. Your role is{" "}
            <Badge variant="secondary">{membership.role}</Badge>.
          </AlertDescription>
        </Alert>
      ) : null}

      {manage ? (
        <Card>
          <CardHeader>
            <CardTitle>Rename app</CardTitle>
            <CardDescription>
              Renames use conditional version matching.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <FormPanel action={updateAppAction} submitLabel="Save name">
              <input type="hidden" name="teamId" value={teamId} />
              <input type="hidden" name="appId" value={app.id} />
              <input
                type="hidden"
                name="expectedVersion"
                value={app.version}
              />
              <div className="space-y-1">
                <Label htmlFor="app-name">App name</Label>
                <Input
                  id="app-name"
                  name="name"
                  defaultValue={app.name}
                  required
                  maxLength={200}
                />
              </div>
            </FormPanel>
          </CardContent>
        </Card>
      ) : null}

      <Card>
        <CardHeader>
          <CardTitle>API keys</CardTitle>
          <CardDescription>
            Keys and rotations show the raw <code>sapk_</code> secret once. Lists
            return metadata only.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {keys.length === 0 ? (
            <p className="text-sm text-muted-foreground">No API keys yet.</p>
          ) : (
            keys.map((key) => (
              <div
                key={key.id}
                className="space-y-2 rounded-lg border border-border p-3"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <code className="text-xs">{key.id}</code>
                  <Badge variant="secondary">{key.role}</Badge>
                  {key.revoked_at ? (
                    <Badge variant="destructive">revoked</Badge>
                  ) : (
                    <Badge>active</Badge>
                  )}
                  <span className="text-xs text-muted-foreground">
                    scopes: {key.scopes.length ? key.scopes.join(", ") : "none"}
                    {key.expires_at ? ` · expires ${key.expires_at}` : ""}
                  </span>
                </div>
                {manage && !key.revoked_at ? (
                  <div className="grid gap-2 sm:grid-cols-2">
                    <FormPanel
                      action={rotateKeyAction}
                      submitLabel="Rotate"
                      pendingLabel="Rotating…"
                      className="flex flex-wrap items-end gap-2"
                    >
                      <input type="hidden" name="teamId" value={teamId} />
                      <input type="hidden" name="appId" value={app.id} />
                      <input type="hidden" name="keyId" value={key.id} />
                      <div className="space-y-1">
                        <Label htmlFor={`overlap-${key.id}`}>
                          Overlap seconds
                        </Label>
                        <Input
                          id={`overlap-${key.id}`}
                          name="overlapSeconds"
                          type="number"
                          min={0}
                          defaultValue={3600}
                          className="w-32"
                        />
                      </div>
                    </FormPanel>
                    <FormPanel
                      action={revokeKeyAction}
                      submitLabel="Revoke key"
                      pendingLabel="Revoking…"
                      className="flex items-end"
                    >
                      <input type="hidden" name="teamId" value={teamId} />
                      <input type="hidden" name="appId" value={app.id} />
                      <input type="hidden" name="keyId" value={key.id} />
                    </FormPanel>
                  </div>
                ) : null}
              </div>
            ))
          )}

          {manage ? (
            <>
              <Separator />
              <div className="space-y-2">
                <h3 className="text-sm font-medium">Create API key</h3>
                <FormPanel
                  action={createKeyAction}
                  submitLabel="Create API key"
                  pendingLabel="Creating…"
                  resetOnSuccess
                >
                  <input type="hidden" name="teamId" value={teamId} />
                  <input type="hidden" name="appId" value={app.id} />
                  <div className="space-y-1">
                    <Label htmlFor="key-role">Role</Label>
                    <select
                      id="key-role"
                      name="role"
                      defaultValue="member"
                      className="h-8 rounded-lg border border-input bg-background px-2 text-sm"
                    >
                      <option value="member">member</option>
                      <option value="viewer">viewer (no scopes)</option>
                    </select>
                  </div>
                  <fieldset className="space-y-1">
                    <legend className="text-sm font-medium">
                      Member scopes
                    </legend>
                    <ScopeCheckboxes prefix="key" />
                  </fieldset>
                  <div className="space-y-1">
                    <Label htmlFor="key-expires">Expires at (UTC, optional)</Label>
                    <Input id="key-expires" name="expiresAt" type="datetime-local" />
                  </div>
                </FormPanel>
              </div>
            </>
          ) : null}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>OAuth clients</CardTitle>
          <CardDescription>
            Manage client-credentials clients, rotation, dynamic registration
            tokens and metadata-document approvals.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {clients.length === 0 ? (
            <p className="text-sm text-muted-foreground">No OAuth clients yet.</p>
          ) : (
            clients.map((oauthClient) => (
              <div
                key={oauthClient.id}
                className="space-y-2 rounded-lg border border-border p-3"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <span className="font-medium">{oauthClient.name}</span>
                  <Badge variant="secondary">{oauthClient.client_type}</Badge>
                  <Badge variant="outline">
                    {oauthClient.registration_source}
                  </Badge>
                  {oauthClient.revoked_at ? (
                    <Badge variant="destructive">revoked</Badge>
                  ) : (
                    <Badge>active</Badge>
                  )}
                </div>
                <p className="break-all text-xs text-muted-foreground">
                  Client id <code>{oauthClient.id}</code> · scopes:{" "}
                  {oauthClient.allowed_scopes.length
                    ? oauthClient.allowed_scopes.join(", ")
                    : "none"}
                  {oauthClient.metadata_document_url
                    ? ` · metadata ${oauthClient.metadata_document_url}`
                    : ""}
                  {oauthClient.last_used_at
                    ? ` · last used ${oauthClient.last_used_at}`
                    : ""}
                </p>
                {manage &&
                !oauthClient.revoked_at &&
                (oauthClient.client_type === "secret" ||
                  oauthClient.client_type === "private_key_jwt") ? (
                  <FormPanel
                    action={rotateOAuthClientAction}
                    submitLabel="Rotate credential"
                    pendingLabel="Rotating…"
                    resetOnSuccess
                  >
                    <input type="hidden" name="teamId" value={teamId} />
                    <input type="hidden" name="appId" value={app.id} />
                    <input type="hidden" name="clientId" value={oauthClient.id} />
                    <div className="grid gap-2 sm:grid-cols-2">
                      <div className="space-y-1">
                        <Label htmlFor={`client-overlap-${oauthClient.id}`}>
                          Overlap seconds
                        </Label>
                        <Input
                          id={`client-overlap-${oauthClient.id}`}
                          name="overlapSeconds"
                          type="number"
                          min={0}
                          defaultValue={3600}
                        />
                      </div>
                      {oauthClient.client_type === "private_key_jwt" ? (
                        <div className="space-y-1">
                          <Label htmlFor={`client-jwk-${oauthClient.id}`}>
                            Replacement public JWK JSON
                          </Label>
                          <textarea
                            id={`client-jwk-${oauthClient.id}`}
                            name="jwkJson"
                            rows={2}
                            required
                            className="w-full rounded-lg border border-input bg-background p-2 font-mono text-xs"
                          />
                        </div>
                      ) : null}
                    </div>
                  </FormPanel>
                ) : null}
                {manage && !oauthClient.revoked_at ? (
                  <FormPanel
                    action={revokeOAuthClientAction}
                    submitLabel="Revoke client"
                    pendingLabel="Revoking…"
                  >
                    <input type="hidden" name="teamId" value={teamId} />
                    <input type="hidden" name="appId" value={app.id} />
                    <input type="hidden" name="clientId" value={oauthClient.id} />
                  </FormPanel>
                ) : null}
              </div>
            ))
          )}

          {manage ? (
            <>
              <Separator />
              <div className="space-y-2">
                <h3 className="text-sm font-medium">Create OAuth client</h3>
                <OAuthClientForm
                  action={createOAuthClientAction}
                  teamId={teamId}
                  appId={app.id}
                />
              </div>
            </>
          ) : null}
        </CardContent>
      </Card>

      <Card>
        <CardHeader>
          <CardTitle>Dynamic registration tokens</CardTitle>
          <CardDescription>
            RFC 7591 initial access tokens. The raw token is shown once.
          </CardDescription>
        </CardHeader>
        <CardContent className="space-y-4">
          {regTokens.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              No registration tokens yet.
            </p>
          ) : (
            regTokens.map((token) => (
              <div
                key={token.id}
                className="space-y-2 rounded-lg border border-border p-3"
              >
                <div className="flex flex-wrap items-center gap-2">
                  <span className="font-medium">{token.name}</span>
                  {token.revoked_at ? (
                    <Badge variant="destructive">revoked</Badge>
                  ) : token.expired ? (
                    <Badge variant="destructive">expired</Badge>
                  ) : (
                    <Badge>active</Badge>
                  )}
                  <span className="text-xs text-muted-foreground">
                    uses {token.uses_count}/{token.max_uses} · expires{" "}
                    {token.expires_at} · scopes:{" "}
                    {token.allowed_scopes.length
                      ? token.allowed_scopes.join(", ")
                      : "none"}{" "}
                    · types: {token.allowed_client_types.join(", ")}
                  </span>
                </div>
                {manage && !token.revoked_at ? (
                  <FormPanel
                    action={revokeRegistrationTokenAction}
                    submitLabel="Revoke token"
                    pendingLabel="Revoking…"
                  >
                    <input type="hidden" name="teamId" value={teamId} />
                    <input type="hidden" name="appId" value={app.id} />
                    <input type="hidden" name="tokenId" value={token.id} />
                    <label className="flex items-center gap-2 text-sm">
                      <input type="checkbox" name="revokeClients" />
                      Also revoke clients created with this token
                    </label>
                  </FormPanel>
                ) : null}
              </div>
            ))
          )}

          {manage ? (
            <>
              <Separator />
              <div className="space-y-2">
                <h3 className="text-sm font-medium">
                  Create registration token
                </h3>
                <FormPanel
                  action={createRegistrationTokenAction}
                  submitLabel="Create registration token"
                  pendingLabel="Creating…"
                  resetOnSuccess
                >
                  <input type="hidden" name="teamId" value={teamId} />
                  <input type="hidden" name="appId" value={app.id} />
                  <div className="grid gap-3 sm:grid-cols-2">
                    <div className="space-y-1">
                      <Label htmlFor="token-name">Token name</Label>
                      <Input id="token-name" name="name" maxLength={200} />
                    </div>
                    <div className="space-y-1">
                      <Label htmlFor="token-max-uses">Max uses</Label>
                      <Input
                        id="token-max-uses"
                        name="maxUses"
                        type="number"
                        min={1}
                        defaultValue={1}
                      />
                    </div>
                    <div className="space-y-1">
                      <Label htmlFor="token-expires">
                        Expires at (UTC, optional)
                      </Label>
                      <Input
                        id="token-expires"
                        name="expiresAt"
                        type="datetime-local"
                      />
                    </div>
                  </div>
                  <fieldset className="space-y-1">
                    <legend className="text-sm font-medium">
                      Allowed client types
                    </legend>
                    <div className="flex flex-wrap gap-3 text-sm">
                      {OAUTH_CLIENT_TYPES.map((type) => (
                        <label key={type} className="flex items-center gap-1.5">
                          <input
                            type="checkbox"
                            name="allowedClientTypes"
                            value={type}
                            defaultChecked={type === "secret"}
                          />
                          <span>{type}</span>
                        </label>
                      ))}
                    </div>
                  </fieldset>
                  <fieldset className="space-y-1">
                    <legend className="text-sm font-medium">
                      Allowed scopes
                    </legend>
                    <ScopeCheckboxes prefix="reg" />
                  </fieldset>
                </FormPanel>
              </div>
            </>
          ) : null}
        </CardContent>
      </Card>

      {manage ? (
        <Card>
          <CardHeader>
            <CardTitle>Approve metadata document client</CardTitle>
            <CardDescription>
              Fetch and approve a client ID metadata document URL. Off by default
              on the SAP deployment.
            </CardDescription>
          </CardHeader>
          <CardContent>
            <FormPanel
              action={approveMetadataDocumentAction}
              submitLabel="Approve metadata client"
              pendingLabel="Approving…"
              resetOnSuccess
            >
              <input type="hidden" name="teamId" value={teamId} />
              <input type="hidden" name="appId" value={app.id} />
              <div className="grid gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <Label htmlFor="metadata-url">Metadata document URL</Label>
                  <Input
                    id="metadata-url"
                    name="url"
                    type="url"
                    required
                    placeholder="https://client.example/.well-known/oauth-client"
                  />
                </div>
                <div className="space-y-1">
                  <Label htmlFor="metadata-name">Client name override</Label>
                  <Input id="metadata-name" name="name" maxLength={200} />
                </div>
              </div>
              <fieldset className="space-y-1">
                <legend className="text-sm font-medium">
                  Allowed client types (optional)
                </legend>
                <div className="flex flex-wrap gap-3 text-sm">
                  {OAUTH_CLIENT_TYPES.map((type) => (
                    <label key={type} className="flex items-center gap-1.5">
                      <input
                        type="checkbox"
                        name="allowedClientTypes"
                        value={type}
                      />
                      <span>{type}</span>
                    </label>
                  ))}
                </div>
              </fieldset>
              <fieldset className="space-y-1">
                <legend className="text-sm font-medium">
                  Allowed scopes (optional cap)
                </legend>
                <ScopeCheckboxes prefix="md" />
              </fieldset>
            </FormPanel>
          </CardContent>
        </Card>
      ) : null}

      <div className="grid gap-4 sm:grid-cols-2">
        <Card>
          <CardHeader>
            <CardTitle>Granted storage destinations</CardTitle>
            <CardDescription>Read-only; sysadmins grant these.</CardDescription>
          </CardHeader>
          <CardContent className="space-y-1 text-sm">
            {destinations.length === 0 ? (
              <p className="text-muted-foreground">None allowed.</p>
            ) : (
              destinations.map((name) => (
                <p key={name}>
                  <code>{name}</code>
                </p>
              ))
            )}
          </CardContent>
        </Card>
        <Card>
          <CardHeader>
            <CardTitle>Granted speaker sources</CardTitle>
            <CardDescription>Read-only; sysadmins grant these.</CardDescription>
          </CardHeader>
          <CardContent className="space-y-1 text-sm">
            {speakerSources.length === 0 ? (
              <p className="text-muted-foreground">None allowed.</p>
            ) : (
              speakerSources.map((name) => (
                <p key={name}>
                  <code>{name}</code>
                </p>
              ))
            )}
          </CardContent>
        </Card>
      </div>

      {manage ? (
        <Card>
          <CardHeader>
            <CardTitle>Delete app</CardTitle>
            <CardDescription>
              Deletion removes the app and its content through the public API.
              Confirm by typing the exact app id.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            {impact ? (
              <dl className="grid grid-cols-2 gap-2 text-sm sm:grid-cols-4">
                {[
                  ["Audio objects", impact.audio_objects],
                  ["Recordings", impact.recordings],
                  ["Transcripts", impact.transcripts],
                  ["Sessions", impact.sessions],
                  ["Jobs", impact.jobs],
                  ["Speakers", impact.speakers],
                  ["Conversations", impact.conversations],
                  ["TTS requests", impact.tts_requests],
                  ["API keys", impact.api_keys],
                  ["OAuth clients", impact.oauth_clients],
                  ["Destinations", impact.destinations],
                  ["Speaker sources", impact.speaker_sources],
                  ["Resource grants", impact.resource_grants],
                  ["Webhook endpoints", impact.webhook_endpoints],
                  ["Quota policies", impact.quota_policies],
                ].map(([label, value]) => (
                  <div key={String(label)}>
                    <dt className="text-muted-foreground">{label}</dt>
                    <dd className="font-medium">{value}</dd>
                  </div>
                ))}
              </dl>
            ) : (
              <p className="text-sm text-muted-foreground">
                Deletion impact could not be loaded.
              </p>
            )}
            <FormPanel
              action={deleteAppAction}
              submitLabel="Delete app permanently"
              pendingLabel="Deleting…"
            >
              <input type="hidden" name="teamId" value={teamId} />
              <input type="hidden" name="appId" value={app.id} />
              <div className="space-y-1">
                <Label htmlFor="delete-confirm">
                  Type <code>{app.id}</code> to confirm
                </Label>
                <Input id="delete-confirm" name="confirm" required />
              </div>
            </FormPanel>
          </CardContent>
        </Card>
      ) : null}
    </div>
  );
}
