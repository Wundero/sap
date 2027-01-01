"use client";

import { useState } from "react";
import { Input, Label } from "@sam-audio/ui";
import { APP_SCOPES, OAUTH_CLIENT_TYPES, type OAuthClientType } from "@/lib/constants";
import { FormPanel, type PanelAction } from "./form-panel";

export function OAuthClientForm({
  action,
  teamId,
  appId,
}: {
  action: PanelAction;
  teamId: string;
  appId: string;
}) {
  const [clientType, setClientType] = useState<OAuthClientType>("secret");

  return (
    <FormPanel
      action={action}
      submitLabel="Create OAuth client"
      pendingLabel="Creating…"
      resetOnSuccess
    >
      <input type="hidden" name="teamId" value={teamId} />
      <input type="hidden" name="appId" value={appId} />
      <div className="grid gap-3 sm:grid-cols-2">
        <div className="space-y-1">
          <Label htmlFor="client-name">Client name</Label>
          <Input id="client-name" name="name" required maxLength={200} />
        </div>
        <div className="space-y-1">
          <Label htmlFor="client-type">Client type</Label>
          <select
            id="client-type"
            name="clientType"
            value={clientType}
            onChange={(event) =>
              setClientType(event.target.value as OAuthClientType)
            }
            className="h-8 w-full rounded-lg border border-input bg-background px-2 text-sm"
          >
            {OAUTH_CLIENT_TYPES.map((type) => (
              <option key={type} value={type}>
                {type}
              </option>
            ))}
          </select>
        </div>
      </div>

      <fieldset className="space-y-1">
        <legend className="text-sm font-medium">Allowed app scopes</legend>
        <div className="flex flex-wrap gap-3 text-sm">
          {APP_SCOPES.map((scope) => (
            <label key={scope} className="flex items-center gap-1.5">
              <input type="checkbox" name="scopes" value={scope} />
              <span>{scope}</span>
            </label>
          ))}
        </div>
      </fieldset>

      {clientType === "private_key_jwt" ? (
        <div className="space-y-3 rounded-lg border border-border p-3">
          <div className="space-y-1">
            <Label htmlFor="client-algorithms">Allowed algorithms</Label>
            <Input
              id="client-algorithms"
              name="allowedAlgorithms"
              defaultValue="RS256, ES256"
            />
          </div>
          <div className="space-y-1">
            <Label htmlFor="client-jwks-url">JWKS URL</Label>
            <Input id="client-jwks-url" name="jwksUrl" type="url" />
          </div>
          <div className="space-y-1">
            <Label htmlFor="client-jwks-json">
              Or public JWK JSON (kid, alg, jwk)
            </Label>
            <textarea
              id="client-jwks-json"
              name="jwksJson"
              rows={3}
              className="w-full rounded-lg border border-input bg-background p-2 font-mono text-xs"
              placeholder='[{"kid":"k1","alg":"RS256","jwk":{...}}]'
            />
          </div>
        </div>
      ) : null}

      {clientType === "workload" ? (
        <div className="grid gap-3 rounded-lg border border-border p-3 sm:grid-cols-2">
          <div className="space-y-1">
            <Label htmlFor="workload-algorithms">Allowed algorithms</Label>
            <Input
              id="workload-algorithms"
              name="allowedAlgorithms"
              defaultValue="RS256"
            />
          </div>
          <div className="space-y-1">
            <Label htmlFor="workload-jwks">Issuer JWKS URL</Label>
            <Input
              id="workload-jwks"
              name="jwksUrl"
              type="url"
              required
            />
          </div>
          <div className="space-y-1">
            <Label htmlFor="workload-issuer">Workload issuer</Label>
            <Input id="workload-issuer" name="workloadIssuer" required />
          </div>
          <div className="space-y-1">
            <Label htmlFor="workload-audience">Workload audience</Label>
            <Input id="workload-audience" name="workloadAudience" required />
          </div>
          <div className="space-y-1 sm:col-span-2">
            <Label htmlFor="workload-subjects">Subject patterns</Label>
            <Input
              id="workload-subjects"
              name="workloadSubjects"
              placeholder="repo:org/repo:ref:refs/heads/main"
              required
            />
          </div>
        </div>
      ) : null}

      {clientType === "aws_role" ? (
        <div className="space-y-1 rounded-lg border border-border p-3">
          <Label htmlFor="aws-role-arn">IAM role ARN</Label>
          <Input
            id="aws-role-arn"
            name="awsRoleArn"
            required
            placeholder="arn:aws:iam::111122223333:role/team/sap-service"
          />
        </div>
      ) : null}
    </FormPanel>
  );
}
