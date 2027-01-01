"use client";

import { useActionState, useEffect, useRef, useState, type ReactNode } from "react";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Button,
} from "@sam-audio/ui";
import type { ActionState, MutationAction } from "@/lib/operations";

function formatValue(value: unknown): string {
  if (typeof value === "string") return value;
  if (value === undefined) return "—";
  try {
    return JSON.stringify(value, null, 2);
  } catch {
    return String(value);
  }
}

function ResultAlert({ state }: { state: ActionState | null }) {
  if (!state) return null;
  if (state.error) {
    return (
      <Alert variant="destructive">
        <AlertTitle>{state.conflict ? "Version conflict" : "Action failed"}</AlertTitle>
        <AlertDescription className="space-y-1">
          <p>{state.error}</p>
          {state.conflict ? (
            <a href="/settings" className="font-medium underline underline-offset-4">
              Reload current settings
            </a>
          ) : null}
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
            <p className="text-xs font-medium text-foreground">{state.secret.label}</p>
            <code className="block rounded bg-muted p-2 text-[11px] break-all text-foreground">
              {state.secret.value}
            </code>
            <p className="text-xs">Shown once. Copy it now.</p>
          </div>
        ) : null}
      </AlertDescription>
    </Alert>
  );
}

export function SettingsForm({
  action,
  children,
  hidden,
  disabled = false,
  disabledNote,
  confirmEffect,
}: {
  action: MutationAction;
  children?: ReactNode;
  hidden?: Record<string, string>;
  disabled?: boolean;
  disabledNote?: string;
  confirmEffect: string;
}) {
  const [state, formAction, pending] = useActionState(action, null);
  const [confirming, setConfirming] = useState(false);
  const formRef = useRef<HTMLFormElement>(null);
  const submittedRef = useRef<Map<string, string>>(new Map());
  const validation = state?.validation;

  useEffect(() => {
    if (!state?.validation || !formRef.current) return;
    for (const [name, value] of submittedRef.current) {
      const field = formRef.current.elements.namedItem(name);
      if (
        field instanceof HTMLInputElement ||
        field instanceof HTMLTextAreaElement ||
        field instanceof HTMLSelectElement
      ) {
        if (
          field instanceof HTMLInputElement &&
          (field.type === "checkbox" || field.type === "radio")
        ) {
          field.checked = field.value === value;
        } else {
          field.value = value;
        }
      }
    }
  }, [state]);

  return (
    <form
      ref={formRef}
      action={formAction}
      className="space-y-4"
      onSubmit={(event) => {
        const form = event.currentTarget;
        const captured = new FormData(form);
        const values = new Map<string, string>();
        for (const [name, value] of captured.entries()) {
          if (typeof value === "string") values.set(name, value);
        }
        submittedRef.current = values;
        const submitter = (event.nativeEvent as SubmitEvent).submitter;
        const intent =
          submitter instanceof HTMLButtonElement ? submitter.value : "";
        if (intent === "save" && !confirming) {
          event.preventDefault();
          setConfirming(true);
        }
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
          {disabledNote ?? "Your panel role is read-only for runtime settings."}
        </p>
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        <Button
          type="submit"
          name="intent"
          value="preview"
          variant="outline"
          size="sm"
          disabled={pending || disabled}
        >
          {pending ? "Working…" : "Compare / preview changes"}
        </Button>
        {!confirming ? (
          <Button
            type="button"
            variant="default"
            size="sm"
            disabled={pending || disabled}
            onClick={() => setConfirming(true)}
          >
            Apply settings
          </Button>
        ) : null}
      </div>
      {confirming ? (
        <div
          role="alertdialog"
          aria-label="Confirm apply settings"
          className="space-y-2 rounded-lg border border-destructive/40 bg-destructive/5 p-3"
        >
          <p className="text-sm font-medium">Confirm: Apply settings</p>
          <p className="text-xs text-muted-foreground">{confirmEffect}</p>
          <input type="hidden" name="confirmed" value="1" />
          <div className="flex flex-wrap items-center gap-2">
            <Button
              type="submit"
              name="intent"
              value="save"
              size="sm"
              disabled={pending || disabled}
              autoFocus
            >
              {pending ? "Working…" : "Confirm apply settings"}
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
      ) : (
        <p className="text-xs text-muted-foreground">{confirmEffect}</p>
      )}
      <ResultAlert state={state} />
      {validation ? (
        <section
          aria-label="Settings preview result"
          className="space-y-3 rounded-lg border p-3"
        >
          <div className="flex flex-wrap items-center gap-2">
            <h3 className="text-sm font-semibold">Preview result</h3>
            <Badge variant={validation.valid ? "secondary" : "destructive"}>
              {validation.valid ? "Valid" : "Invalid"}
            </Badge>
            {validation.dangerous.loosens_compliance ? (
              <Badge variant="destructive">Loosens compliance</Badge>
            ) : null}
            {validation.dangerous.shortens_audit_retention ? (
              <Badge variant="destructive">Shortens audit retention</Badge>
            ) : null}
          </div>
          {validation.errors.length > 0 ? (
            <ul className="list-disc space-y-1 pl-5 text-xs text-destructive">
              {validation.errors.map((error, index) => (
                <li key={index}>{error}</li>
              ))}
            </ul>
          ) : null}
          {validation.warnings.length > 0 ? (
            <ul className="list-disc space-y-1 pl-5 text-xs text-muted-foreground">
              {validation.warnings.map((warning, index) => (
                <li key={index}>{warning}</li>
              ))}
            </ul>
          ) : null}
          {validation.changes.length === 0 ? (
            <p className="text-xs text-muted-foreground">No settings changed.</p>
          ) : (
            <div className="overflow-x-auto rounded-lg border" tabIndex={0}>
              <table className="w-full text-left text-xs">
                <thead className="bg-muted/60 text-muted-foreground">
                  <tr>
                    <th scope="col" className="px-3 py-2 font-medium">Setting</th>
                    <th scope="col" className="px-3 py-2 font-medium">Before</th>
                    <th scope="col" className="px-3 py-2 font-medium">After</th>
                    <th scope="col" className="px-3 py-2 font-medium">State</th>
                  </tr>
                </thead>
                <tbody>
                  {validation.changes.map((change) => (
                    <tr key={change.key} className="border-t align-top">
                      <td className="px-3 py-2 font-mono text-[11px]">{change.key}</td>
                      <td className="max-w-xs px-3 py-2">
                        <pre className="max-h-32 overflow-auto whitespace-pre-wrap text-[11px]">
                          {formatValue(change.before)}
                        </pre>
                      </td>
                      <td className="max-w-xs px-3 py-2">
                        <pre className="max-h-32 overflow-auto whitespace-pre-wrap text-[11px]">
                          {formatValue(change.after)}
                        </pre>
                      </td>
                      <td className="px-3 py-2">
                        {change.locked ? (
                          <Badge variant="outline">Locked</Badge>
                        ) : (
                          <Badge variant="secondary">Changed</Badge>
                        )}
                      </td>
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </section>
      ) : null}
    </form>
  );
}
