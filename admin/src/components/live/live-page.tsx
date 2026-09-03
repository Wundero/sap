"use client";

import { useState } from "react";
import type { ReactNode } from "react";

import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@sap-admin/ui/components/card";
import { Skeleton } from "@sap-admin/ui/components/skeleton";
import { cn } from "@sap-admin/ui/lib/utils";
import { useQuery } from "@tanstack/react-query";

import { formatDuration } from "@/lib/format";
import { trpc } from "@/utils/trpc";

import { SessionsTable } from "./sessions-table";
import type { LiveState } from "./sessions-table";

const FILTERS = [
  { value: "all", label: "All" },
  { value: "open", label: "Open" },
  { value: "closed", label: "Closed" },
  { value: "expired", label: "Expired" },
] as const;

type FilterValue = (typeof FILTERS)[number]["value"];

function StatCard({
  label,
  value,
  loading,
}: {
  label: string;
  value: ReactNode;
  loading: boolean;
}) {
  return (
    <Card>
      <CardHeader>
        <CardDescription>{label}</CardDescription>
        <CardTitle className="text-2xl font-semibold tabular-nums">
          {loading ? <Skeleton className="h-8 w-16" /> : value}
        </CardTitle>
      </CardHeader>
    </Card>
  );
}

export default function LivePage() {
  const [filter, setFilter] = useState<FilterValue>("all");
  const state: LiveState | undefined = filter === "all" ? undefined : filter;

  const statsQuery = useQuery({
    ...trpc.live.stats.queryOptions(),
    refetchInterval: 5000,
  });
  const listQuery = useQuery({
    ...trpc.live.list.queryOptions({
      limit: 100,
      ...(state ? { state } : {}),
    }),
    refetchInterval: filter === "all" || filter === "open" ? 5000 : false,
  });

  const stats = statsQuery.data;

  return (
    <div className="space-y-6">
      <div>
        <h1 className="text-2xl font-semibold tracking-tight">Live sessions</h1>
        <p className="text-sm text-muted-foreground">
          Monitor real-time ASR sessions as they stream through the pipeline.
        </p>
      </div>

      <div className="grid grid-cols-1 gap-4 sm:grid-cols-3">
        <StatCard
          label="Active sessions"
          loading={statsQuery.isLoading}
          value={stats?.active ?? 0}
        />
        <StatCard
          label="Total today"
          loading={statsQuery.isLoading}
          value={stats?.totalToday ?? 0}
        />
        <StatCard
          label="Avg session duration"
          loading={statsQuery.isLoading}
          value={formatDuration(stats?.avgDurationSeconds)}
        />
      </div>

      <div className="flex flex-wrap items-center gap-1">
        {FILTERS.map((f) => (
          <button
            key={f.value}
            type="button"
            onClick={() => setFilter(f.value)}
            aria-pressed={filter === f.value}
            className={cn(
              "rounded-md px-3 py-1.5 text-sm font-medium transition-colors",
              filter === f.value
                ? "bg-secondary text-foreground"
                : "text-muted-foreground hover:text-foreground",
            )}
          >
            {f.label}
          </button>
        ))}
      </div>

      <Card>
        <CardHeader>
          <CardTitle>Sessions</CardTitle>
          <CardDescription>
            {listQuery.data ? `${listQuery.data.total} total` : "Loading…"}
          </CardDescription>
        </CardHeader>
        <CardContent>
          <SessionsTable
            items={listQuery.data?.items ?? []}
            isLoading={listQuery.isLoading}
          />
        </CardContent>
      </Card>
    </div>
  );
}
