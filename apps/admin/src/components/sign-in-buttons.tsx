"use client";

import { useState } from "react";
import { Button } from "@sam-audio/ui";

export interface SignInProviderOption {
  providerId: "oidc" | "saml";
  label: string;
}

export function SignInButtons({
  providers,
  reauth,
}: {
  providers: SignInProviderOption[];
  reauth?: boolean;
}) {
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  async function start(provider: SignInProviderOption) {
    setBusy(provider.providerId);
    setError(null);
    try {
      const body: Record<string, unknown> = {
        providerId: provider.providerId,
        callbackURL: "/",
        errorCallbackURL: "/sign-in",
      };
      if (reauth && provider.providerId === "oidc") {
        body.additionalParams = { prompt: "login" };
      }
      const response = await fetch("/api/auth/sign-in/sso", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(body),
      });
      const data = (await response.json().catch(() => null)) as
        | { url?: string; message?: string }
        | null;
      if (!response.ok || !data?.url) {
        throw new Error(data?.message ?? `Sign-in failed (HTTP ${response.status})`);
      }
      window.location.assign(data.url);
    } catch (err) {
      setBusy(null);
      setError(err instanceof Error ? err.message : "Sign-in failed");
    }
  }

  if (providers.length === 0) {
    return null;
  }

  return (
    <div className="space-y-3">
      {providers.map((provider) => (
        <Button
          key={provider.providerId}
          type="button"
          className="h-10 w-full"
          disabled={busy !== null}
          onClick={() => void start(provider)}
        >
          {busy === provider.providerId ? "Redirecting…" : provider.label}
        </Button>
      ))}
      {error ? (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      ) : null}
    </div>
  );
}
