import type { ReactNode } from "react";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Label,
  cn,
} from "@sam-audio/ui";

export function PageNotice({
  notice,
  error,
}: {
  notice?: string;
  error?: string;
}) {
  if (!notice && !error) return null;
  return (
    <div className="space-y-2">
      {error ? (
        <Alert variant="destructive">
          <AlertTitle>Could not complete the action</AlertTitle>
          <AlertDescription>{error}</AlertDescription>
        </Alert>
      ) : null}
      {notice ? (
        <Alert>
          <AlertTitle>Saved</AlertTitle>
          <AlertDescription>{notice}</AlertDescription>
        </Alert>
      ) : null}
    </div>
  );
}

export function TextArea({
  id,
  name,
  label,
  defaultValue,
  placeholder,
  hint,
  rows = 3,
  disabled,
  className,
}: {
  id: string;
  name: string;
  label: string;
  defaultValue?: string;
  placeholder?: string;
  hint?: string;
  rows?: number;
  disabled?: boolean;
  className?: string;
}) {
  return (
    <div className={cn("space-y-1", className)}>
      <Label htmlFor={id} className="text-xs">
        {label}
      </Label>
      <textarea
        id={id}
        name={name}
        rows={rows}
        defaultValue={defaultValue}
        placeholder={placeholder}
        disabled={disabled}
        className="w-full min-w-0 rounded-lg border border-input bg-transparent px-2.5 py-1.5 font-mono text-xs outline-none transition-colors placeholder:text-muted-foreground focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:cursor-not-allowed disabled:opacity-60 dark:bg-input/30"
      />
      {hint ? <p className="text-xs text-muted-foreground">{hint}</p> : null}
    </div>
  );
}

export function ReadOnlyNote({ children }: { children: ReactNode }) {
  return (
    <Alert>
      <AlertTitle>Read-only for your role</AlertTitle>
      <AlertDescription>{children}</AlertDescription>
    </Alert>
  );
}

export function Fieldset({
  legend,
  description,
  disabled,
  children,
  className,
}: {
  legend: string;
  description?: string;
  disabled?: boolean;
  children: ReactNode;
  className?: string;
}) {
  return (
    <fieldset disabled={disabled} className={cn("space-y-3", className)}>
      <legend className="text-xs font-medium">{legend}</legend>
      {description ? (
        <p className="text-xs text-muted-foreground">{description}</p>
      ) : null}
      {children}
    </fieldset>
  );
}
