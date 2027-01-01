"use client";

import { useState } from "react";
import { Button, Input, Label } from "@sam-audio/ui";
import type { SignupModeView } from "@/lib/types";

export function SignupForm({ options }: { options: SignupModeView }) {
  const [submitted, setSubmitted] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  async function startSignup(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    const form = new FormData(event.currentTarget);
    try {
      const response = await fetch("/api/signup", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          tenantName: String(form.get("tenantName") ?? ""),
          email: String(form.get("email") ?? ""),
          inviteToken:
            options.mode === "invite"
              ? String(form.get("inviteToken") ?? "")
              : undefined,
        }),
      });
      const data = (await response.json().catch(() => null)) as
        | { accepted?: boolean; error?: string }
        | null;
      if (!response.ok || !data?.accepted) {
        throw new Error(data?.error ?? `Sign-up failed (HTTP ${response.status})`);
      }
      setSubmitted(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Sign-up failed");
    } finally {
      setBusy(false);
    }
  }

  async function recover(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setBusy(true);
    setError(null);
    const form = new FormData(event.currentTarget);
    try {
      const response = await fetch("/api/signup/recover", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ email: String(form.get("email") ?? "") }),
      });
      const data = (await response.json().catch(() => null)) as
        | { accepted?: boolean; error?: string }
        | null;
      if (!response.ok || !data?.accepted) {
        throw new Error(data?.error ?? `Recovery failed (HTTP ${response.status})`);
      }
      setSubmitted(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Recovery failed");
    } finally {
      setBusy(false);
    }
  }

  if (options.mode === "closed") {
    return (
      <div className="space-y-4">
        <p className="text-sm text-muted-foreground">
          Public sign-up is closed on this deployment. Existing tenants can
          recover a sign-up verification link below.
        </p>
        <form onSubmit={(event) => void recover(event)} className="space-y-3">
          <div className="space-y-1">
            <Label htmlFor="recover-email">Email address</Label>
            <Input id="recover-email" name="email" type="email" required />
          </div>
          <Button type="submit" variant="outline" className="w-full" disabled={busy}>
            {busy ? "Sending…" : "Recover sign-up link"}
          </Button>
        </form>
        {submitted ? (
          <p role="status" className="text-sm text-muted-foreground">
            If this email has a sign-up, a fresh verification link is on its way.
          </p>
        ) : null}
        {error ? <p role="alert" className="text-sm text-destructive">{error}</p> : null}
      </div>
    );
  }

  if (submitted) {
    return (
      <p role="status" className="text-sm text-muted-foreground">
        Check your email for a verification link. It can be used once. After
        verifying, sign in with the same email address.
      </p>
    );
  }

  const approval = options.mode === "approval";
  const invite = options.mode === "invite" || options.inviteRequired;

  return (
    <form onSubmit={(event) => void startSignup(event)} className="space-y-3">
      {approval ? (
        <p className="text-sm text-muted-foreground">
          New tenants need approval by a deployment admin after verifying their
          email. We will email you when the request is reviewed.
        </p>
      ) : null}
      <div className="space-y-1">
        <Label htmlFor="tenant-name">Tenant or team name</Label>
        <Input id="tenant-name" name="tenantName" required maxLength={200} />
      </div>
      <div className="space-y-1">
        <Label htmlFor="signup-email">Email address</Label>
        <Input id="signup-email" name="email" type="email" required />
      </div>
      {invite ? (
        <div className="space-y-1">
          <Label htmlFor="invite-token">Invite token</Label>
          <Input id="invite-token" name="inviteToken" required />
          <p className="text-xs text-muted-foreground">
            Sign-up on this deployment requires an admin invitation.
          </p>
        </div>
      ) : null}
      <Button type="submit" className="w-full" disabled={busy}>
        {busy ? "Signing up…" : "Create tenant"}
      </Button>
      {error ? <p role="alert" className="text-sm text-destructive">{error}</p> : null}
    </form>
  );
}
