import Link from "next/link";
import { Badge } from "@sam-audio/ui";
import {
  COMPLIANCE_LEVELS,
  TENANT_STATES,
  canWriteTenants,
  parseTenantFilters,
  tenantListHref,
} from "@/lib/operations";
import { readParam, type SearchParams } from "@/lib/reporting";
import { createPanelAdminClient } from "@/lib/server/admin-client";
import { requirePageSession } from "@/lib/server/page-session";
import { loadReport } from "@/lib/server/reporting";
import {
  approveTenantAction,
  activateTenantAction,
  createTenantAction,
  createTenantInviteAction,
  deleteTenantAction,
  rejectTenantAction,
  revokeTenantInviteAction,
  suspendTenantAction,
} from "@/lib/server/actions/tenants";
import { MutationForm } from "@/components/mutation-form";
import {
  PageNotice,
  ReadOnlyNote,
  TextArea,
} from "@/components/operation-ui";
import {
  EmptyState,
  FilterActions,
  FilterField,
  IdValue,
  NativeSelect,
  PageHeader,
  Pagination,
  ReportError,
  Section,
  TableHead,
  TableWrap,
  Td,
  TextFilter,
  Th,
} from "@/components/report-ui";

export const dynamic = "force-dynamic";

export default async function TenantsPage({
  searchParams,
}: {
  searchParams: Promise<SearchParams>;
}) {
  const session = await requirePageSession();
  const params = await searchParams;
  const filters = parseTenantFilters(params);
  const cursor = readParam(params, "cursor");
  const notice = readParam(params, "notice");
  const error = readParam(params, "error");
  const returnHref = tenantListHref(filters, cursor);
  const canWrite = canWriteTenants(session.role);
  const client = createPanelAdminClient(session);

  const [tenants, invites] = await Promise.all([
    loadReport(() =>
      client.listTenants({
        query: {
          state: filters.state
            ? (filters.state as (typeof TENANT_STATES)[number])
            : undefined,
          limit: filters.limit,
          cursor: cursor || undefined,
        },
      }),
    ),
    loadReport(() => client.listTenantInvites({ query: { limit: 50 } })),
  ]);
  const retryHref = returnHref;

  return (
    <div className="space-y-6">
      <PageHeader
        title="Tenants"
        description="Create tenants, issue sign-up invites, approve or reject pending sign-ups, suspend, activate and delete tenants. Tenant data is shown by ID; invite addresses and tokens are never returned after creation."
      />
      <PageNotice notice={notice} error={error} />
      {!canWrite ? (
        <ReadOnlyNote>
          Your role can view tenants and invites but cannot change them. Tenant
          write actions need the operator or owner role.
        </ReadOnlyNote>
      ) : null}

      <form
        method="get"
        action="/tenants"
        className="grid gap-3 rounded-xl border p-3 sm:grid-cols-2 lg:grid-cols-4"
      >
        <FilterField htmlFor="tenants-state" label="State">
          <NativeSelect id="tenants-state" name="state" defaultValue={filters.state}>
            <option value="">All states</option>
            {TENANT_STATES.map((state) => (
              <option key={state} value={state}>
                {state}
              </option>
            ))}
          </NativeSelect>
        </FilterField>
        <TextFilter
          id="tenants-limit"
          name="limit"
          type="number"
          label="Rows per page"
          defaultValue={String(filters.limit)}
        />
        <div className="flex items-end sm:col-span-2">
          <FilterActions clearHref="/tenants" />
        </div>
      </form>

      {canWrite ? (
        <div className="grid gap-4 lg:grid-cols-2">
          <Section
            title="Create tenant"
            description="Creates a tenant directly in the chosen state. New tenants inherit current spend defaults and tenant quota defaults."
          >
            <MutationForm action={createTenantAction} submitLabel="Create tenant">
              <div className="grid gap-3 sm:grid-cols-2">
                <TextFilter
                  id="tenant-create-name"
                  name="name"
                  label="Tenant name"
                  placeholder="Organization name"
                />
                <FilterField htmlFor="tenant-create-state" label="Initial state">
                  <NativeSelect id="tenant-create-state" name="state" defaultValue="active">
                    <option value="active">active</option>
                    <option value="pending">pending</option>
                    <option value="suspended">suspended</option>
                  </NativeSelect>
                </FilterField>
              </div>
            </MutationForm>
          </Section>

          <Section
            title="Invite tenant"
            description="Creates a single-use email invite with optional preset limits, spend limit, markup and compliance. The token is shown once and the email is never displayed again."
          >
            <MutationForm
              action={createTenantInviteAction}
              submitLabel="Create invite"
            >
              <div className="grid gap-3 sm:grid-cols-2">
                <TextFilter
                  id="tenant-invite-email"
                  name="email"
                  label="Invited email"
                  placeholder="person@example.com"
                />
                <TextFilter
                  id="tenant-invite-expires"
                  name="expires_in_seconds"
                  type="number"
                  label="Expires in seconds (optional)"
                  placeholder="604800"
                />
                <TextFilter
                  id="tenant-invite-spend"
                  name="spend_limit_usd"
                  label="Preset admin spend limit USD (optional)"
                  placeholder="100"
                />
                <TextFilter
                  id="tenant-invite-markup"
                  name="markup_bps"
                  type="number"
                  label="Preset markup basis points (optional)"
                  placeholder="0"
                />
                <FilterField htmlFor="tenant-invite-compliance" label="Preset compliance level">
                  <NativeSelect id="tenant-invite-compliance" name="compliance_level" defaultValue="">
                    <option value="">Inherit deployment default</option>
                    {COMPLIANCE_LEVELS.map((level) => (
                      <option key={level} value={level}>
                        {level}
                      </option>
                    ))}
                  </NativeSelect>
                </FilterField>
                <TextArea
                  id="tenant-invite-limits"
                  name="limits"
                  label="Preset limits (dimension=limit per line)"
                  rows={3}
                  placeholder="concurrent_jobs=2"
                />
              </div>
            </MutationForm>
          </Section>
        </div>
      ) : null}

      <Section
        title="Tenant list"
        description="Filters and cursor are kept in the URL. Names are organization labels; app names, user references and content are never shown."
      >
        {!tenants.ok ? (
          <ReportError
            title="Could not load tenants"
            message={tenants.error}
            retryHref={retryHref}
          />
        ) : tenants.data.tenants.length === 0 ? (
          <EmptyState>No tenants match these filters.</EmptyState>
        ) : (
          <TableWrap label="Tenants">
            <TableHead>
              <Th>Tenant ID</Th>
              <Th>Name</Th>
              <Th>State</Th>
              <Th>Created</Th>
              <Th>Updated</Th>
              {canWrite ? <Th>Actions</Th> : null}
            </TableHead>
            <tbody>
              {tenants.data.tenants.map((tenant) => (
                <tr key={tenant.id} className="border-t align-top">
                  <Td>
                    <Link
                      href={`/tenants/${tenant.id}`}
                      className="font-medium text-primary underline-offset-4 hover:underline"
                    >
                      <IdValue value={tenant.id} />
                    </Link>
                  </Td>
                  <Td>{tenant.name}</Td>
                  <Td>
                    <Badge
                      variant={
                        tenant.state === "active"
                          ? "secondary"
                          : tenant.state === "suspended" || tenant.state === "deleting"
                            ? "destructive"
                            : "outline"
                      }
                    >
                      {tenant.state}
                    </Badge>
                  </Td>
                  <Td>{tenant.created_at}</Td>
                  <Td>{tenant.updated_at}</Td>
                  {canWrite ? (
                    <Td>
                      <div className="flex min-w-48 flex-col gap-2">
                        {tenant.state === "pending" ? (
                          <>
                            <MutationForm
                              action={approveTenantAction}
                              submitLabel="Approve"
                              hidden={{
                                tenant_id: tenant.id,
                                return_to: returnHref,
                              }}
                            />
                            <MutationForm
                              action={rejectTenantAction}
                              submitLabel="Reject"
                              danger
                              confirmEffect="Moves the pending tenant to rejected and sends the rejection notice. This cannot be undone from the panel."
                              hidden={{
                                tenant_id: tenant.id,
                                return_to: returnHref,
                              }}
                            />
                          </>
                        ) : null}
                        {tenant.state === "active" ? (
                          <MutationForm
                            action={suspendTenantAction}
                            submitLabel="Suspend"
                            danger
                            confirmEffect="Suspends the tenant immediately: live sessions close and authentication/new work is blocked."
                            hidden={{
                              tenant_id: tenant.id,
                              return_to: returnHref,
                            }}
                          />
                        ) : null}
                        {tenant.state === "suspended" || tenant.state === "rejected" ? (
                          <MutationForm
                            action={activateTenantAction}
                            submitLabel="Activate"
                            confirmEffect="Activates the tenant so credentials and new work are allowed again."
                            hidden={{
                              tenant_id: tenant.id,
                              return_to: returnHref,
                            }}
                          />
                        ) : null}
                        <MutationForm
                          action={deleteTenantAction}
                          submitLabel="Delete"
                          danger
                          confirmEffect="Deletes the tenant's apps, credentials, content and audio. Billing and audit records are retained; deletion cannot be undone."
                          hidden={{
                            tenant_id: tenant.id,
                            return_to: returnHref,
                          }}
                        />
                      </div>
                    </Td>
                  ) : null}
                </tr>
              ))}
            </tbody>
          </TableWrap>
        )}
        {tenants.ok ? (
          <Pagination
            firstHref={tenantListHref(filters)}
            nextHref={
              tenants.data.next_cursor
                ? tenantListHref(filters, tenants.data.next_cursor)
                : null
            }
            hasCursor={Boolean(cursor)}
          />
        ) : null}
      </Section>

      <Section
        title="Tenant invites"
        description="Invite metadata without addresses or tokens. Tokens are only returned once when an invite is created."
      >
        {!invites.ok ? (
          <ReportError
            title="Could not load tenant invites"
            message={invites.error}
            retryHref={retryHref}
          />
        ) : invites.data.invites.length === 0 ? (
          <EmptyState>No tenant invites.</EmptyState>
        ) : (
          <TableWrap label="Tenant invites">
            <TableHead>
              <Th>Invite ID</Th>
              <Th>Status</Th>
              <Th>Preset limits</Th>
              <Th>Preset spend / markup / compliance</Th>
              <Th>Created</Th>
              <Th>Expires</Th>
              {canWrite ? <Th>Actions</Th> : null}
            </TableHead>
            <tbody>
              {invites.data.invites.map((invite) => (
                <tr key={invite.id} className="border-t align-top">
                  <Td>
                    <IdValue value={invite.id} />
                  </Td>
                  <Td>{invite.status}</Td>
                  <Td>
                    {Object.entries(invite.preset_limits).length === 0
                      ? "—"
                      : Object.entries(invite.preset_limits)
                          .map(([key, value]) => `${key}=${value}`)
                          .join(", ")}
                  </Td>
                  <Td>
                    {[
                      invite.preset_spend_limit_usd
                        ? `$${invite.preset_spend_limit_usd}`
                        : null,
                      invite.preset_markup_bps !== null
                        ? `${invite.preset_markup_bps} bps`
                        : null,
                      invite.preset_compliance_level,
                    ]
                      .filter(Boolean)
                      .join(" · ") || "—"}
                  </Td>
                  <Td>{invite.created_at}</Td>
                  <Td>{invite.expires_at}</Td>
                  {canWrite ? (
                    <Td>
                      {!invite.consumed_at && !invite.revoked_at ? (
                        <MutationForm
                          action={revokeTenantInviteAction}
                          submitLabel="Revoke"
                          danger
                          confirmEffect="Revokes this unused invite token so it can no longer be redeemed."
                          hidden={{
                            invite_id: invite.id,
                            return_to: returnHref,
                          }}
                        />
                      ) : (
                        <span className="text-muted-foreground">—</span>
                      )}
                    </Td>
                  ) : null}
                </tr>
              ))}
            </tbody>
          </TableWrap>
        )}
      </Section>
    </div>
  );
}
