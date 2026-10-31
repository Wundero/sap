"use client";

import Link from "next/link";
import type { Route } from "next";
import { usePathname } from "next/navigation";

import { cn } from "@sap-admin/ui/lib/utils";

import { ModeToggle } from "./mode-toggle";
import UserMenu from "./user-menu";

const links: { to: Route; label: string }[] = [
  { to: "/jobs", label: "Jobs" },
  { to: "/analytics", label: "Analytics" },
  { to: "/metrics", label: "Metrics" },
  { to: "/config", label: "Config" },
  { to: "/live", label: "Live" },
];

export default function Header() {
  const pathname = usePathname();

  return (
    <div className="sticky top-0 z-10 border-b bg-background">
      <div className="container mx-auto flex items-center justify-between px-4 py-2">
        <div className="flex items-center gap-6">
          <Link href="/jobs" className="text-lg font-semibold">
            SAP Admin
          </Link>
          <nav className="flex gap-1">
            {links.map(({ to, label }) => {
              const active = pathname === to || pathname.startsWith(`${to}/`);
              return (
                <Link
                  key={to}
                  href={to}
                  className={cn(
                    "rounded-md px-3 py-1.5 text-sm font-medium transition-colors",
                    active
                      ? "bg-secondary text-foreground"
                      : "text-muted-foreground hover:text-foreground",
                  )}
                >
                  {label}
                </Link>
              );
            })}
          </nav>
        </div>
        <div className="flex items-center gap-2">
          <ModeToggle />
          <UserMenu />
        </div>
      </div>
    </div>
  );
}
