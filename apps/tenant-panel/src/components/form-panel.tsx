"use client";

import { useActionState, useEffect, useRef } from "react";
import { useRouter } from "next/navigation";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Button,
} from "@sam-audio/ui";
import type { ActionResult } from "@/lib/types";

export type PanelAction = (
  state: ActionResult | null,
  formData: FormData,
) => Promise<ActionResult>;

export function FormPanel({
  action,
  submitLabel,
  pendingLabel = "Working…",
  children,
  className,
  resetOnSuccess = false,
  showResult = true,
}: {
  action: PanelAction;
  submitLabel: string;
  pendingLabel?: string;
  children?: React.ReactNode;
  className?: string;
  resetOnSuccess?: boolean;
  showResult?: boolean;
}) {
  const [state, formAction, pending] = useActionState(action, null);
  const router = useRouter();
  const formRef = useRef<HTMLFormElement>(null);

  useEffect(() => {
    if (!state?.ok) return;
    if (resetOnSuccess) formRef.current?.reset();
    router.refresh();
  }, [state, resetOnSuccess, router]);

  return (
    <form ref={formRef} action={formAction} className={className ?? "space-y-3"}>
      {children}
      <Button type="submit" disabled={pending}>
        {pending ? pendingLabel : submitLabel}
      </Button>
      {showResult && state ? (
        <div className="space-y-2" aria-live="polite">
          {state.message ? (
            <Alert variant={state.ok ? "default" : "destructive"}>
              <AlertTitle>{state.ok ? "Done" : "Action failed"}</AlertTitle>
              <AlertDescription>{state.message}</AlertDescription>
            </Alert>
          ) : !state.ok ? (
            <Alert variant="destructive">
              <AlertTitle>Action failed</AlertTitle>
              <AlertDescription>Something went wrong.</AlertDescription>
            </Alert>
          ) : null}
          {state.secret ? (
            <div
              data-testid="once-secret"
              className="space-y-1 rounded-lg border border-amber-300 bg-amber-50 p-3 text-sm text-amber-950"
            >
              <p className="font-medium">
                {state.secret.label} — copy this now. It is shown once and is
                never stored by the panel.
              </p>
              <code className="block break-all rounded bg-white/70 p-2 font-mono text-xs">
                {state.secret.value}
              </code>
            </div>
          ) : null}
          {state.fields && state.fields.length > 0 ? (
            <dl className="grid gap-1 text-sm sm:grid-cols-[auto_1fr] sm:gap-x-3">
              {state.fields.map((field) => (
                <div key={field.label} className="contents">
                  <dt className="text-muted-foreground">{field.label}</dt>
                  <dd className="break-all font-mono text-xs">{field.value}</dd>
                </div>
              ))}
            </dl>
          ) : null}
          {state.lines && state.lines.length > 0 ? (
            <div className="space-y-1 rounded-lg border border-border p-3 text-sm">
              {state.lines.map((line, index) => (
                <p key={index}>{line}</p>
              ))}
            </div>
          ) : null}
        </div>
      ) : null}
    </form>
  );
}
