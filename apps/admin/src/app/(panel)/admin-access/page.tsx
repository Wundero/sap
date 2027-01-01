import { Badge } from "@sam-audio/ui";
import { ADMIN_SCOPES, PANEL_ROLES, ROLE_SCOPES } from "@/lib/roles";
import {
  adminAccessHref,
  canManageCredentials,
} from "@/lib/operations";
import { readParam, type SearchParams } from "@/lib/reporting";
import {
  listPanelInvites,
  listPanelMembers,
} from "@/lib/server/access";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { getDb } from "@/lib/server/db";
import { requirePageSession } from "@/lib/server/page-session";
import { loadAllReport } from "@/lib/server/reporting";
import {
  createAdminCredentialAction,
  revokeAdminCredentialAction,
  rotateAdminCredentialAction,
  updateAdminCredentialAction,
} from "@/lib/server/actions/operations";
import { MutationForm } from "@/components/mutation-form";
import { PageNotice, ReadOnlyNote } from "@/components/operation-ui";
import {
  EmptyState,
  PageHeader,
  ReportError,
  Section,
  TableHead,
  TableWrap,
  Td,
  TextFilter,
  Th,
} from "@/components/report-ui";

export const dynamic = "force-dynamic";

async function loadPanelPeople() {
  try {
    const db = getDb();
    const [members, invites] = await Promise.all([
      listPanelMembers(db),
      listPanelInvites(db),
    ]);
    return { ok: true as const, members, invites };
  } catch {
    return {
      ok: false as const,
      error: "Could not load panel people from the panel database.",
    };
  }
}

export default async function AdminAccessPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const notice = readParam(params, "notice");
  const error = readParam(params, "error");
  const href = adminAccessHref();
  const allowed = canManageCredentials(session.role);

  if (!allowed) {
    return (
      <div className="space-y-6">
        <PageHeader
          title="Admin access"
          description="People, panel roles and scoped SAP admin credentials. Only the owner role can view or manage admin credentials."
        />
        <ReadOnlyNote>
          Your role cannot view panel people or manage admin credentials. The
          admin API also rejects admin credential routes without the full scope.
        </ReadOnlyNote>
      </div>
    );
  }

  const client = createPanelAdminClient(session);
  const [credentials, people] = await Promise.all([
    loadAllReport(
      (cursor) =>
        client.listAdminCredentials({
          query: { limit: 500, ...(cursor ? { cursor } : {}) },
        }),
      (page) => page.credentials,
    ),
    loadPanelPeople(),
  ]);

  return (
    <div className="space-y-6">
      <PageHeader
        title="Admin access"
        description="Panel people and roles (read-only here; managed by the panel CLI and company groups) and scoped SAP admin credentials (managed through the admin API). Credentials are full-access only and secrets are shown once."
      />
      <PageNotice notice={notice} error={error} />

      <Section
        title="Panel roles and scopes"
        description="Each panel role selects only its own SAP admin credential on the server. The API enforces the credential scopes."
      >
        <TableWrap label="Panel role scope mapping">
          <TableHead>
            <Th>Panel role</Th>
            <Th>SAP admin scopes</Th>
          </TableHead>
          <tbody>
            {PANEL_ROLES.map((role) => (
              <tr key={role} className="border-t">
                <Td>
                  <Badge variant="outline">{role}</Badge>
                </Td>
                <Td>
                  <div className="flex flex-wrap gap-1">
                    {ROLE_SCOPES[role].map((scope) => (
                      <Badge key={scope} variant="secondary">
                        {scope}
                      </Badge>
                    ))}
                  </div>
                </Td>
              </tr>
            ))}
          </tbody>
        </TableWrap>
      </Section>

      <Section
        title="Panel people"
        description="Signed-in panel identities and pending invites. Use `bun run --cwd apps/admin admin invite|remove` or company group mapping to change them; this panel does not mutate the panel member database."
      >
        {!people.ok ? (
          <ReportError
            title="Could not load panel people"
            message={people.error}
            retryHref={href}
          />
        ) : (
          <div className="space-y-4">
            {people.members.length === 0 ? (
              <EmptyState>No panel members.</EmptyState>
            ) : (
              <TableWrap label="Panel members">
                <TableHead>
                  <Th>Email</Th>
                  <Th>Subject</Th>
                  <Th>Role</Th>
                  <Th>Source</Th>
                  <Th>Status</Th>
                  <Th>MFA</Th>
                  <Th>Updated</Th>
                </TableHead>
                <tbody>
                  {people.members.map((member) => (
                    <tr key={member.id} className="border-t align-top">
                      <Td>{member.email}</Td>
                      <Td>
                        <code className="text-[11px]">{member.subject}</code>
                      </Td>
                      <Td>{member.role}</Td>
                      <Td>{member.source}</Td>
                      <Td>{member.status}</Td>
                      <Td>{member.mfaVerified ? "verified" : "not required"}</Td>
                      <Td>{member.updatedAt.toISOString()}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
            {people.invites.length === 0 ? (
              <EmptyState>No panel invites.</EmptyState>
            ) : (
              <TableWrap label="Panel invites">
                <TableHead>
                  <Th>Email</Th>
                  <Th>Identity</Th>
                  <Th>Role</Th>
                  <Th>Status</Th>
                  <Th>Created</Th>
                  <Th>Accepted</Th>
                  <Th>Revoked</Th>
                </TableHead>
                <tbody>
                  {people.invites.map((invite) => (
                    <tr key={invite.id} className="border-t align-top">
                      <Td>{invite.email ?? "—"}</Td>
                      <Td>
                        {invite.issuer && invite.subject
                          ? `${invite.issuer} | ${invite.subject}`
                          : "—"}
                      </Td>
                      <Td>{invite.role}</Td>
                      <Td>
                        {invite.acceptedAt
                          ? "accepted"
                          : invite.revokedAt
                            ? "revoked"
                            : "pending"}
                      </Td>
                      <Td>{invite.createdAt.toISOString()}</Td>
                      <Td>{invite.acceptedAt?.toISOString() ?? "—"}</Td>
                      <Td>{invite.revokedAt?.toISOString() ?? "—"}</Td>
                    </tr>
                  ))}
                </tbody>
              </TableWrap>
            )}
          </div>
        )}
      </Section>

      <Section
        title="Create admin credential"
        description="Creates a scoped SAP admin credential. The secret is returned once and cannot be retrieved later. `full` cannot be combined with narrower scopes."
      >
        <MutationForm
          action={createAdminCredentialAction}
          submitLabel="Create credential"
          danger
          confirmEffect="Creates a new scoped SAP admin credential with the selected scopes. The secret is shown once; store it securely before leaving this page."
        >
          <fieldset className="space-y-3">
            <legend className="text-xs font-medium">Scopes</legend>
            <div className="flex flex-wrap gap-x-4 gap-y-2">
              {ADMIN_SCOPES.map((scope) => (
                <label key={scope} className="flex items-center gap-2 text-xs">
                  <input
                    type="checkbox"
                    name="scopes"
                    value={scope}
                    className="size-4 rounded border-input accent-primary"
                  />
                  {scope}
                </label>
              ))}
            </div>
            <div className="max-w-xs">
              <TextFilter
                id="credential-create-expires"
                name="expires_at"
                label="Expires at (RFC 3339, optional)"
                placeholder="2027-01-01T00:00:00Z"
              />
            </div>
          </fieldset>
        </MutationForm>
      </Section>

      <Section
        title="Admin credentials"
        description="Only metadata is listed. Secrets are never returned by list/read APIs. Rotate with an overlap or revoke immediately with confirmation."
      >
        {!credentials.ok ? (
          <ReportError
            title="Could not load admin credentials"
            message={credentials.error}
            retryHref={href}
          />
        ) : credentials.data.length === 0 ? (
          <EmptyState>No scoped admin credentials.</EmptyState>
        ) : (
          <TableWrap label="Admin credentials">
            <TableHead>
              <Th>ID</Th>
              <Th>Principal</Th>
              <Th>Scopes</Th>
              <Th>Expires</Th>
              <Th>Created</Th>
              <Th>Last used</Th>
              <Th>State</Th>
              <Th>Actions</Th>
            </TableHead>
            <tbody>
              {credentials.data.map((credential) => (
                <tr key={credential.id} className="border-t align-top">
                  <Td>
                    <code className="text-[11px]">{credential.id}</code>
                  </Td>
                  <Td>
                    <code className="text-[11px]">{credential.principal_id}</code>
                  </Td>
                  <Td>
                    <div className="flex flex-wrap gap-1">
                      {credential.scopes.map((scope) => (
                        <Badge key={scope} variant="secondary">
                          {scope}
                        </Badge>
                      ))}
                    </div>
                  </Td>
                  <Td>{credential.expires_at ?? "—"}</Td>
                  <Td>{credential.created_at}</Td>
                  <Td>{credential.last_used_at ?? "—"}</Td>
                  <Td>
                    <Badge variant={credential.revoked_at ? "destructive" : "secondary"}>
                      {credential.revoked_at ? "revoked" : "active"}
                    </Badge>
                  </Td>
                  <Td>
                    {credential.revoked_at ? (
                      <span className="text-muted-foreground">—</span>
                    ) : (
                      <details className="space-y-3">
                        <summary className="cursor-pointer text-xs font-medium text-primary">
                          Manage
                        </summary>
                        <div className="mt-3 w-80 max-w-full space-y-4">
                          <MutationForm
                            action={updateAdminCredentialAction}
                            submitLabel="Update credential"
                            confirmEffect="Replaces this credential's scopes and/or expiry. Widening allows more access; narrowing can break callers immediately."
                            hidden={{
                              key_id: credential.id,
                              return_to: href,
                            }}
                          >
                            <label className="flex items-center gap-2 text-xs">
                              <input
                                type="checkbox"
                                name="update_scopes"
                                value="1"
                                defaultChecked
                                className="size-4 rounded border-input accent-primary"
                              />
                              Replace scopes
                            </label>
                            <div className="flex flex-wrap gap-x-3 gap-y-1">
                              {ADMIN_SCOPES.map((scope) => (
                                <label key={scope} className="flex items-center gap-1.5 text-xs">
                                  <input
                                    type="checkbox"
                                    name="scopes"
                                    value={scope}
                                    defaultChecked={credential.scopes.includes(scope)}
                                    className="size-3.5 rounded border-input accent-primary"
                                  />
                                  {scope}
                                </label>
                              ))}
                            </div>
                            <TextFilter
                              id={`credential-expires-${credential.id}`}
                              name="expires_at"
                              label="Expires at (blank keeps current)"
                              placeholder="2027-01-01T00:00:00Z"
                            />
                          </MutationForm>
                          <MutationForm
                            action={rotateAdminCredentialAction}
                            submitLabel="Rotate credential"
                            confirmEffect="Issues a replacement secret for this credential and keeps the previous secret valid for the overlap window. The new secret is shown once."
                            hidden={{ key_id: credential.id }}
                          >
                            <TextFilter
                              id={`credential-overlap-${credential.id}`}
                              name="overlap_seconds"
                              type="number"
                              label="Overlap seconds"
                              defaultValue="3600"
                            />
                          </MutationForm>
                          <MutationForm
                            action={revokeAdminCredentialAction}
                            submitLabel="Revoke credential"
                            danger
                            confirmEffect="Revokes this admin credential immediately. Requests using it fail on their next call; this cannot be undone."
                            hidden={{
                              key_id: credential.id,
                              return_to: href,
                            }}
                          />
                        </div>
                      </details>
                    )}
                  </Td>
                </tr>
              ))}
            </tbody>
          </TableWrap>
        )}
      </Section>
    </div>
  );
}
