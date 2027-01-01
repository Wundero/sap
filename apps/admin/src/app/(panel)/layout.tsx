import Link from "next/link";
import { redirect } from "next/navigation";
import { Badge } from "@sam-audio/ui";
import { SignOutButton } from "@/components/sign-out-button";
import { requirePageSession } from "@/lib/server/page-session";
import { canUseReporting } from "@/lib/reporting";
import { canManageCredentials } from "@/lib/operations";

export const dynamic = "force-dynamic";

const NAV_ITEMS = [
  { href: "/", label: "Overview" },
  { href: "/usage", label: "Usage and costs" },
  { href: "/overhead", label: "Overhead" },
  { href: "/performance", label: "Performance" },
  { href: "/machines", label: "Machines" },
  { href: "/models", label: "Models" },
  { href: "/settings", label: "Settings" },
  { href: "/tenants", label: "Tenants" },
  { href: "/defaults", label: "Defaults" },
  { href: "/email", label: "Email" },
  { href: "/admin-access", label: "Admin access", ownerOnly: true },
  { href: "/audit", label: "Audit" },
] as const;

export default async function PanelLayout({ children }: { children: React.ReactNode }) {
  const state = await requirePageSession();
  if (!canUseReporting(state.role, "reports")) {
    redirect("/denied?reason=not_authorized");
  }
  const visibleNav = NAV_ITEMS.filter(
    (item) => !("ownerOnly" in item) || canManageCredentials(state.role),
  );

  return (
    <div className="space-y-6">
      <header className="space-y-4 border-b pb-4">
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="space-y-1">
            <p className="text-xs font-medium tracking-wide text-muted-foreground uppercase">
              SAP Admin
            </p>
            <p className="text-sm font-medium">
              {state.user.name} · {state.user.email}
            </p>
            <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
              <span>
                Subject{" "}
                <code className="rounded bg-muted px-1 py-0.5 text-foreground">
                  {state.subject}
                </code>
              </span>
              <span>Role</span>
              <Badge>{state.role}</Badge>
              {state.scopes.map((scope) => (
                <Badge key={scope} variant="secondary">
                  {scope}
                </Badge>
              ))}
            </div>
          </div>
          <SignOutButton />
        </div>
        <nav aria-label="Admin sections" className="flex flex-wrap gap-1">
          {visibleNav.map((item) => (
            <Link
              key={item.href}
              href={item.href}
              className="rounded-md px-2.5 py-1.5 text-sm font-medium text-muted-foreground transition-colors hover:bg-muted hover:text-foreground focus-visible:ring-3 focus-visible:ring-ring/50 focus-visible:outline-none"
            >
              {item.label}
            </Link>
          ))}
        </nav>
      </header>
      {children}
    </div>
  );
}
