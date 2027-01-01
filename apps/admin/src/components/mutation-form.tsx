"use client";

import { useActionState, useState, type ReactNode } from "react";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Button,
  cn,
} from "@sam-audio/ui";
import type { ActionState, MutationAction } from "@/lib/operations";

export function MutationForm({
  action,
  submitLabel,
  children,
  hidden,
  confirmEffect,
  confirmLabel,
  danger = false,
  disabled = false,
  disabledNote,
  className,
}: {
  action: MutationAction;
  submitLabel: string;
  children?: ReactNode;
  hidden?: Record<string, string>;
  /** When set, the action requires a second explicit confirmation. */
  confirmEffect?: string;
  confirmLabel?: string;
  danger?: boolean;
  disabled?: boolean;
  disabledNote?: string;
  className?: string;
}) {
  const [state, formAction, pending] = useActionState(action, null);
  const [confirming, setConfirming] = useState(false);
  const needsConfirm = Boolean(confirmEffect);
  const label = confirmLabel ?? submitLabel;

  return (
    <form
      action={formAction}
      className={cn("space-y-3", className)}
      onSubmit={(event) => {
        if (!needsConfirm || confirming) return;
        event.preventDefault();
        setConfirming(true);
      }}
    >
      {hidden
        ? Object.entries(hidden).map(([name, value]) => (
            <input key={name} type="hidden" name={name} value={value} />
          ))
        : null}
      {children}
      {disabled ? (
        <p className="text-xs text-muted-foreground" role="note">
          {disabledNote ?? "Your panel role is read-only for this action."}
        </p>
      ) : null}
      {needsConfirm && confirming ? (
        <div
          role="alertdialog"
          aria-label={`Confirm ${label}`}
          className="space-y-2 rounded-lg border border-destructive/40 bg-destructive/5 p-3"
        >
          <p className="text-sm font-medium">Confirm: {label}</p>
          <p className="text-xs text-muted-foreground">{confirmEffect}</p>
          <input type="hidden" name="confirmed" value="1" />
          <div className="flex flex-wrap items-center gap-2">
            <Button
              type="submit"
              variant={danger ? "destructive" : "default"}
              size="sm"
              disabled={pending || disabled}
              autoFocus
            >
              {pending ? "Working…" : `Confirm ${label}`}
            </Button>
            <Button
              type="button"
              variant="outline"
              size="sm"
              disabled={pending}
              onClick={() => setConfirming(false)}
            >
              Cancel
            </Button>
          </div>
        </div>
      ) : needsConfirm ? (
        <div className="space-y-1">
          <Button
            type="button"
            variant={danger ? "destructive" : "outline"}
            size="sm"
            disabled={pending || disabled}
            onClick={() => setConfirming(true)}
          >
            {pending ? "Working…" : submitLabel}
          </Button>
          <p className="text-xs text-muted-foreground">{confirmEffect}</p>
        </div>
      ) : (
        <Button
          type="submit"
          variant={danger ? "destructive" : "default"}
          size="sm"
          disabled={pending || disabled}
        >
          {pending ? "Working…" : submitLabel}
        </Button>
      )}
      <ActionResultAlert state={state} />
    </form>
  );
}

export function ActionResultAlert({ state }: { state: ActionState | null }) {
  if (!state) return null;
  if (state.error) {
    return (
      <Alert variant="destructive">
        <AlertTitle>Action failed</AlertTitle>
        <AlertDescription className="space-y-1">
          <p>{state.error}</p>
          {state.reauth ? (
            <a
              href="/sign-in?reauth=1"
              className="font-medium underline underline-offset-4"
            >
              Sign in again
            </a>
          ) : null}
        </AlertDescription>
      </Alert>
    );
  }
  if (!state.ok || (!state.message && !state.secret)) return null;
  return (
    <Alert>
      <AlertTitle>Done</AlertTitle>
      <AlertDescription className="space-y-2">
        {state.message ? <p>{state.message}</p> : null}
        {state.secret ? (
          <div className="space-y-1">
            <p className="text-xs font-medium text-foreground">
              {state.secret.label}
            </p>
            <code className="block rounded bg-muted p-2 text-[11px] break-all text-foreground">
              {state.secret.value}
            </code>
            <p className="text-xs">
              Shown once. Copy it now; it cannot be retrieved again.
            </p>
          </div>
        ) : null}
      </AlertDescription>
    </Alert>
  );
}
