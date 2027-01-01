import Link from "next/link";
import type { ComponentProps, ReactNode } from "react";
import {
  Alert,
  AlertDescription,
  AlertTitle,
  Badge,
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
  Input,
  Label,
  buttonVariants,
  cn,
} from "@sam-audio/ui";
import { indicatorSummary, type ReportIndicator } from "@/lib/reporting";

export function PageHeader({
  title,
  description,
  children,
}: {
  title: string;
  description?: string;
  children?: ReactNode;
}) {
  return (
    <div className="flex flex-wrap items-start justify-between gap-3">
      <div className="space-y-1">
        <h1 className="text-2xl font-semibold tracking-tight">{title}</h1>
        {description ? (
          <p className="max-w-3xl text-sm text-muted-foreground">{description}</p>
        ) : null}
      </div>
      {children ? <div className="flex flex-wrap items-center gap-2">{children}</div> : null}
    </div>
  );
}

export function ReportError({
  title,
  message,
  retryHref,
}: {
  title: string;
  message: string;
  retryHref: string;
}) {
  return (
    <Alert variant="destructive">
      <AlertTitle>{title}</AlertTitle>
      <AlertDescription className="space-y-2">
        <p>{message}</p>
        <Link href={retryHref} className={buttonVariants({ variant: "outline", size: "sm" })}>
          Try again
        </Link>
      </AlertDescription>
    </Alert>
  );
}

export function EmptyState({ children }: { children: ReactNode }) {
  return (
    <p
      className="rounded-lg border border-dashed px-3 py-6 text-center text-sm text-muted-foreground"
      role="status"
    >
      {children}
    </p>
  );
}

export function ReportIndicators({
  indicators,
  note,
}: {
  indicators: ReportIndicator | undefined;
  note?: string;
}) {
  if (!indicators) return null;
  const flags = indicatorSummary(indicators);
  return (
    <div className="flex flex-wrap items-center gap-2 text-xs" role="status">
      <Badge variant={flags.estimated ? "secondary" : "outline"}>
        {flags.estimated
          ? `Estimated${indicators.estimated_records ? ` (${indicators.estimated_records} records)` : ""}`
          : "No estimates"}
      </Badge>
      <Badge variant={flags.unpriced ? "destructive" : "outline"}>
        {flags.unpriced
          ? `Unpriced${indicators.unpriced_records ? ` (${indicators.unpriced_records} records)` : ""}`
          : "All priced"}
      </Badge>
      <Badge variant={flags.settling ? "outline" : "outline"}>
        {flags.settling
          ? `Incomplete / settling${indicators.provisional_records ? ` (${indicators.provisional_records} provisional records)` : " (open window)"}`
          : "Complete"}
      </Badge>
      {note ? <span className="text-muted-foreground">{note}</span> : null}
    </div>
  );
}

export function FilterField({
  htmlFor,
  label,
  hint,
  children,
  className,
}: {
  htmlFor: string;
  label: string;
  hint?: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div className={cn("space-y-1", className)}>
      <Label htmlFor={htmlFor} className="text-xs">
        {label}
      </Label>
      {children}
      {hint ? <p className="text-xs text-muted-foreground">{hint}</p> : null}
    </div>
  );
}

export function TextFilter({
  id,
  label,
  name,
  defaultValue,
  placeholder,
  hint,
  type = "text",
  min,
  max,
  step,
}: {
  id: string;
  label: string;
  name: string;
  defaultValue?: string;
  placeholder?: string;
  hint?: string;
  type?: "text" | "number";
  min?: number;
  max?: number;
  step?: string | number;
}) {
  return (
    <FilterField htmlFor={id} label={label} hint={hint}>
      <Input
        id={id}
        name={name}
        type={type}
        defaultValue={defaultValue}
        placeholder={placeholder}
        min={min}
        max={max}
        step={step}
        autoComplete="off"
      />
    </FilterField>
  );
}

export function NativeSelect({
  className,
  ...props
}: ComponentProps<"select">) {
  return (
    <select
      className={cn(
        "h-8 w-full min-w-0 rounded-lg border border-input bg-transparent px-2.5 py-1 text-base outline-none transition-colors focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:pointer-events-none disabled:opacity-50 md:text-sm dark:bg-input/30",
        className,
      )}
      {...props}
    />
  );
}

export function FilterActions({ clearHref }: { clearHref: string }) {
  return (
    <div className="flex flex-wrap items-end gap-2">
      <button type="submit" className={buttonVariants({ variant: "default", size: "sm" })}>
        Apply filters
      </button>
      <Link href={clearHref} className={buttonVariants({ variant: "outline", size: "sm" })}>
        Clear filters
      </Link>
    </div>
  );
}

export function CsvExportLink({ href, children }: { href: string; children: ReactNode }) {
  return (
    <a href={href} className={buttonVariants({ variant: "outline", size: "sm" })}>
      {children}
    </a>
  );
}

export function StatCard({
  label,
  value,
  detail,
}: {
  label: string;
  value: ReactNode;
  detail?: ReactNode;
}) {
  return (
    <Card size="sm">
      <CardHeader>
        <CardDescription>{label}</CardDescription>
        <CardTitle className="text-xl tabular-nums">{value}</CardTitle>
      </CardHeader>
      {detail ? <CardContent className="text-xs text-muted-foreground">{detail}</CardContent> : null}
    </Card>
  );
}

export function Section({
  title,
  description,
  children,
  actions,
}: {
  title: string;
  description?: string;
  children: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <Card>
      <CardHeader>
        <div className="flex flex-wrap items-start justify-between gap-2">
          <div className="space-y-1">
            <CardTitle role="heading" aria-level={2}>
              {title}
            </CardTitle>
            {description ? <CardDescription>{description}</CardDescription> : null}
          </div>
          {actions ? <div className="flex flex-wrap gap-2">{actions}</div> : null}
        </div>
      </CardHeader>
      <CardContent className="space-y-3">{children}</CardContent>
    </Card>
  );
}

export function TableWrap({ children, label }: { children: ReactNode; label?: string }) {
  return (
    <div className="overflow-x-auto rounded-lg border" tabIndex={0} aria-label={label}>
      <table className="w-full text-left text-xs">{children}</table>
    </div>
  );
}

export function TableHead({ children }: { children: ReactNode }) {
  return (
    <thead className="bg-muted/60 text-muted-foreground">
      <tr>{children}</tr>
    </thead>
  );
}

export function Th({ children, className }: { children?: ReactNode; className?: string }) {
  return (
    <th scope="col" className={cn("whitespace-nowrap px-3 py-2 font-medium", className)}>
      {children}
    </th>
  );
}

export function Td({ children, className }: { children?: ReactNode; className?: string }) {
  return (
    <td className={cn("max-w-xs align-top px-3 py-2 break-words", className)}>{children}</td>
  );
}

export function IdValue({ value }: { value: string | null | undefined }) {
  if (!value) return <span className="text-muted-foreground">—</span>;
  return <code className="break-all text-[11px]">{value}</code>;
}

export function Pagination({
  firstHref,
  nextHref,
  hasCursor,
}: {
  firstHref: string;
  nextHref: string | null;
  hasCursor: boolean;
}) {
  if (!hasCursor && !nextHref) return null;
  return (
    <nav aria-label="Pagination" className="flex flex-wrap items-center gap-2">
      {hasCursor ? (
        <Link href={firstHref} className={buttonVariants({ variant: "outline", size: "sm" })}>
          First page
        </Link>
      ) : null}
      {nextHref ? (
        <Link href={nextHref} className={buttonVariants({ variant: "outline", size: "sm" })}>
          Next page
        </Link>
      ) : null}
    </nav>
  );
}

export function FlagBadges({
  estimated,
  unpriced,
  settling,
  missingPrices,
}: {
  estimated?: boolean;
  unpriced?: boolean;
  settling?: boolean;
  missingPrices?: string;
}) {
  return (
    <span className="flex flex-wrap gap-1">
      {estimated ? <Badge variant="secondary">Estimated</Badge> : null}
      {unpriced ? (
        <Badge variant="destructive">
          {missingPrices ?? "Unpriced"}
        </Badge>
      ) : null}
      {settling ? <Badge variant="outline">Incomplete</Badge> : null}
    </span>
  );
}
