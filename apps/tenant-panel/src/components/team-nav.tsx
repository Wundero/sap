import Link from "next/link";
import { panelConfig } from "@/config/panel";
import type { TeamMembership } from "@/lib/server/teams";

export function TeamNav({
  teamId,
  membership,
}: {
  teamId: string;
  membership: TeamMembership;
}) {
  return (
    <div className="space-y-2">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <p className="text-sm text-muted-foreground">
          Tenant <code>{membership.tenantId}</code> · role{" "}
          <strong>{membership.role}</strong>
        </p>
        <Link
          href={`/quick-start?team=${encodeURIComponent(teamId)}`}
          className="text-sm text-primary hover:underline"
        >
          Quick start
        </Link>
      </div>
      <nav aria-label="Team pages" className="flex flex-wrap gap-3 text-sm">
        <Link
          href={`/teams/${encodeURIComponent(teamId)}`}
          className="text-muted-foreground hover:text-foreground"
        >
          Team &amp; roles
        </Link>
        {panelConfig.teamNav.map((item) => (
          <Link
            key={item.slug}
            href={`/teams/${encodeURIComponent(teamId)}/${item.slug}`}
            className="text-muted-foreground hover:text-foreground"
          >
            {item.label}
          </Link>
        ))}
      </nav>
    </div>
  );
}
