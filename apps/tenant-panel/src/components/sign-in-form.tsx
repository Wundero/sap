"use client";

import { useState } from "react";
import { Button, Input, Label } from "@sam-audio/ui";

export interface OidcOption {
  providerId: "oidc";
  label: string;
}

export function SignInForm({
  initialEmail,
  inviteToken,
  oidc,
}: {
  initialEmail?: string;
  inviteToken?: string;
  oidc: OidcOption | null;
}) {
  const [email, setEmail] = useState(initialEmail ?? "");
  const [status, setStatus] = useState<"idle" | "sending" | "sent" | "error">("idle");
  const [message, setMessage] = useState<string | null>(null);
  const [oidcBusy, setOidcBusy] = useState(false);

  const callbackURL = inviteToken
    ? `/team/invites?token=${encodeURIComponent(inviteToken)}`
    : "/";

  async function sendLink(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setStatus("sending");
    setMessage(null);
    try {
      if (inviteToken) {
        document.cookie = `tenant_invite_token=${encodeURIComponent(inviteToken)}; path=/; max-age=3600; samesite=lax`;
      }
      const response = await fetch("/api/auth/sign-in/magic-link", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ email, callbackURL, errorCallbackURL: "/sign-in" }),
      });
      const data = (await response.json().catch(() => null)) as
        | { message?: string }
        | null;
      if (!response.ok) {
        throw new Error(data?.message ?? `Sign-in failed (HTTP ${response.status})`);
      }
      setStatus("sent");
      setMessage(
        "If this email has an account or invitation, a sign-in link is on its way.",
      );
    } catch (error) {
      setStatus("error");
      setMessage(error instanceof Error ? error.message : "Sign-in failed");
    }
  }

  async function signInWithOidc() {
    if (!oidc) return;
    setOidcBusy(true);
    setMessage(null);
    try {
      const response = await fetch("/api/auth/sign-in/social", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          provider: oidc.providerId,
          callbackURL,
          errorCallbackURL: "/sign-in",
        }),
      });
      const data = (await response.json().catch(() => null)) as
        | { url?: string; message?: string }
        | null;
      if (!response.ok || !data?.url) {
        throw new Error(data?.message ?? `Sign-in failed (HTTP ${response.status})`);
      }
      window.location.assign(data.url);
    } catch (error) {
      setOidcBusy(false);
      setStatus("error");
      setMessage(error instanceof Error ? error.message : "Sign-in failed");
    }
  }

  return (
    <div className="space-y-4">
      <form onSubmit={(event) => void sendLink(event)} className="space-y-3">
        <div className="space-y-1">
          <Label htmlFor="sign-in-email">Email address</Label>
          <Input
            id="sign-in-email"
            name="email"
            type="email"
            autoComplete="email"
            required
            value={email}
            onChange={(event) => setEmail(event.target.value)}
          />
        </div>
        <Button type="submit" className="w-full" disabled={status === "sending"}>
          {status === "sending" ? "Sending link…" : "Email me a sign-in link"}
        </Button>
      </form>
      {oidc ? (
        <>
          <p className="text-center text-xs text-muted-foreground">or</p>
          <Button
            type="button"
            variant="outline"
            className="w-full"
            disabled={oidcBusy}
            onClick={() => void signInWithOidc()}
          >
            {oidcBusy ? "Redirecting…" : oidc.label}
          </Button>
        </>
      ) : null}
      {message ? (
        <p
          role="status"
          className={
            status === "error"
              ? "text-sm text-destructive"
              : "text-sm text-muted-foreground"
          }
        >
          {message}
        </p>
      ) : null}
    </div>
  );
}
