"use client";

import Link from "next/link";
import { useEffect, useState } from "react";

import { Button } from "@sap-admin/ui/components/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@sap-admin/ui/components/card";
import { Input } from "@sap-admin/ui/components/input";
import { Label } from "@sap-admin/ui/components/label";
import { Skeleton } from "@sap-admin/ui/components/skeleton";
import { useMutation, useQuery } from "@tanstack/react-query";
import { toast } from "sonner";

import { Badge } from "@/components/ui/badge";
import { authClient } from "@/lib/auth-client";
import type { AuthSessionUser } from "@/lib/auth-client";
import { trpc } from "@/utils/trpc";

const KEY = "live.fast_languages";

type FastLanguage = {
  code: string;
  address: string;
  status: "active" | "inactive";
};

const EMPTY: FastLanguage = { code: "", address: "", status: "active" };

function parseLanguages(value: unknown): FastLanguage[] {
  if (!Array.isArray(value)) return [];
  return value.filter(
    (item): item is FastLanguage =>
      typeof item === "object" &&
      item !== null &&
      typeof (item as FastLanguage).code === "string" &&
      typeof (item as FastLanguage).address === "string",
  );
}

export function LiveLanguagesPage() {
  const { data: session, isPending: sessionPending } = authClient.useSession();
  const config = useQuery(trpc.config.get.queryOptions({ key: KEY }));

  const [languages, setLanguages] = useState<FastLanguage[]>([]);
  const [draft, setDraft] = useState<FastLanguage>(EMPTY);
  const [loaded, setLoaded] = useState(false);

  useEffect(() => {
    if (config.data && !loaded) {
      setLanguages(parseLanguages(config.data.value));
      setLoaded(true);
    }
  }, [config.data, loaded]);

  const setMutation = useMutation({
    ...trpc.config.set.mutationOptions(),
    onSuccess: () => {
      void config.refetch();
      toast.success("Fast-tier languages saved");
    },
    onError: (error) => {
      toast.error(error.message);
    },
  });

  if (sessionPending || config.isLoading) {
    return <Skeleton className="h-64 w-full" />;
  }

  const isAdmin = (session?.user as AuthSessionUser | undefined)?.role === "admin";

  function addLanguage() {
    if (!/^[a-z]{2}$/.test(draft.code)) {
      toast.error("Language code must be a 2-letter ISO 639-1 code");
      return;
    }
    if (!draft.address.trim()) {
      toast.error("Model address is required");
      return;
    }
    if (languages.some((l) => l.code === draft.code)) {
      toast.error("Language already present");
      return;
    }
    setLanguages((prev) => [...prev, { ...draft, address: draft.address.trim() }]);
    setDraft(EMPTY);
  }

  function removeLanguage(code: string) {
    setLanguages((prev) => prev.filter((l) => l.code !== code));
  }

  function save() {
    setMutation.mutate({ key: KEY, value: languages });
  }

  return (
    <div className="space-y-6">
      <div className="flex items-start justify-between">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">
            Fast-tier languages
          </h1>
          <p className="text-sm text-muted-foreground">
            Languages with dedicated live ASR containers, and where to reach
            each model.
          </p>
        </div>
        <Link href="/config" className="text-sm text-muted-foreground hover:text-foreground">
          ← Back to config
        </Link>
      </div>

      {!isAdmin ? (
        <div className="rounded-lg ring-1 ring-foreground/10 p-8 text-center text-sm text-muted-foreground">
          Admin access required.
        </div>
      ) : (
        <>
          <Card>
            <CardHeader>
              <CardTitle>Languages</CardTitle>
              <CardDescription>
                Add or remove fast-tier language models
              </CardDescription>
            </CardHeader>
            <CardContent>
              {languages.length === 0 ? (
                <p className="py-4 text-sm text-muted-foreground">
                  No fast-tier languages configured.
                </p>
              ) : (
                <div className="overflow-x-auto">
                  <table className="w-full border-collapse text-sm">
                    <thead>
                      <tr className="border-b text-left text-xs text-muted-foreground">
                        <th className="px-3 py-2 font-medium">Code</th>
                        <th className="px-3 py-2 font-medium">Model address</th>
                        <th className="px-3 py-2 font-medium">Status</th>
                        <th className="px-3 py-2 font-medium" />
                      </tr>
                    </thead>
                    <tbody>
                      {languages.map((lang) => (
                        <tr key={lang.code} className="border-b last:border-b-0">
                          <td className="px-3 py-2 font-mono uppercase">
                            {lang.code}
                          </td>
                          <td className="px-3 py-2 font-mono text-xs">
                            {lang.address}
                          </td>
                          <td className="px-3 py-2">
                            <Badge
                              variant={lang.status === "active" ? "success" : "neutral"}
                            >
                              {lang.status}
                            </Badge>
                          </td>
                          <td className="px-3 py-2 text-right">
                            <Button
                              size="sm"
                              variant="destructive"
                              onClick={() => removeLanguage(lang.code)}
                            >
                              Remove
                            </Button>
                          </td>
                        </tr>
                      ))}
                    </tbody>
                  </table>
                </div>
              )}

              <div className="mt-4 grid gap-3 rounded-lg ring-1 ring-foreground/10 p-4 sm:grid-cols-[80px_1fr_120px_auto] sm:items-end">
                <div className="space-y-1">
                  <Label htmlFor="lang-code">Code</Label>
                  <Input
                    id="lang-code"
                    value={draft.code}
                    placeholder="en"
                    maxLength={2}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        code: e.target.value.toLowerCase(),
                      }))
                    }
                  />
                </div>
                <div className="space-y-1">
                  <Label htmlFor="lang-address">Model address</Label>
                  <Input
                    id="lang-address"
                    value={draft.address}
                    placeholder="http://asr-live-fast-en:8080"
                    onChange={(e) =>
                      setDraft((d) => ({ ...d, address: e.target.value }))
                    }
                  />
                </div>
                <div className="space-y-1">
                  <Label htmlFor="lang-status">Status</Label>
                  <select
                    id="lang-status"
                    value={draft.status}
                    onChange={(e) =>
                      setDraft((d) => ({
                        ...d,
                        status: e.target.value as FastLanguage["status"],
                      }))
                    }
                    className="h-8 w-full rounded-none border border-input bg-transparent px-2 text-xs outline-none focus-visible:border-ring"
                  >
                    <option value="active">active</option>
                    <option value="inactive">inactive</option>
                  </select>
                </div>
                <Button size="sm" onClick={addLanguage}>
                  Add
                </Button>
              </div>

              <div className="mt-4 flex justify-end">
                <Button
                  onClick={save}
                  disabled={setMutation.isPending}
                >
                  {setMutation.isPending ? "Saving…" : "Save all"}
                </Button>
              </div>
            </CardContent>
          </Card>
        </>
      )}
    </div>
  );
}
