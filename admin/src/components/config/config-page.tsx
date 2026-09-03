"use client";

import Link from "next/link";

import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@sap-admin/ui/components/card";
import { Skeleton } from "@sap-admin/ui/components/skeleton";

import { authClient } from "@/lib/auth-client";
import type { AuthSessionUser } from "@/lib/auth-client";

import { ConfigForm } from "./config-form";
import type { ConfigField } from "./config-form";

const GENERAL_FIELDS: ConfigField[] = [
  {
    key: "escalation_threshold",
    label: "Escalation threshold",
    description: "Agreement score below which a segment is escalated (0–1).",
    type: "float",
    min: 0,
    max: 1,
    defaultValue: 0.8,
  },
  {
    key: "qa_flag_threshold",
    label: "QA flag threshold",
    description: "Agreement score below which a segment is flagged for review (0–1).",
    type: "float",
    min: 0,
    max: 1,
    defaultValue: 0.7,
  },
  {
    key: "max_http_wait_seconds",
    label: "Max HTTP wait (s)",
    description: "Maximum seconds to wait for a model-service response.",
    type: "int",
    min: 1,
    defaultValue: 30,
  },
  {
    key: "rag.external_api.default_cache_ttl_seconds",
    label: "RAG cache TTL (s)",
    description: "Default cache TTL for external RAG API responses.",
    type: "int",
    min: 0,
    defaultValue: 3600,
  },
  {
    key: "enrollment_confidence_floor",
    label: "Enrollment confidence floor",
    description: "Minimum confidence to auto-enroll a speaker (0–1).",
    type: "float",
    min: 0,
    max: 1,
    defaultValue: 0.95,
  },
  {
    key: "enrollment_sample_cap",
    label: "Enrollment sample cap",
    description: "Maximum samples retained per enrolled speaker (1–100).",
    type: "int",
    min: 1,
    max: 100,
    defaultValue: 10,
  },
];

const LIVE_FIELDS: ConfigField[] = [
  {
    key: "live.turn_silence_threshold_ms",
    label: "Turn silence threshold (ms)",
    description: "Silence duration that ends a turn (100–5000).",
    type: "int",
    min: 100,
    max: 5000,
    defaultValue: 800,
  },
  {
    key: "live.unclaimed_session_ttl_seconds",
    label: "Unclaimed session TTL (s)",
    description: "TTL for unclaimed live sessions (3600–86400).",
    type: "int",
    min: 3600,
    max: 86400,
    defaultValue: 7200,
  },
  {
    key: "live.fallback_model_address",
    label: "Fallback model address",
    description: "URL of the asr-live-fallback service.",
    type: "text",
    defaultValue: "http://asr-live-fallback:8080",
  },
  {
    key: "live.correction_enabled_by_default",
    label: "Correction enabled by default",
    description: "Whether rolling correction is on for new sessions.",
    type: "boolean",
    defaultValue: false,
  },
  {
    key: "live.default_access_token_lifetime_seconds",
    label: "Access token lifetime (s)",
    description: "Default live access-token lifetime.",
    type: "int",
    min: 60,
    defaultValue: 7200,
  },
  {
    key: "live.default_refresh_token_lifetime_seconds",
    label: "Refresh token lifetime (s)",
    description: "Default live refresh-token lifetime.",
    type: "int",
    min: 60,
    defaultValue: 86400,
  },
];

export function ConfigPage() {
  const { data: session, isPending } = authClient.useSession();

  if (isPending) {
    return <Skeleton className="h-64 w-full" />;
  }

  const isAdmin = (session?.user as AuthSessionUser | undefined)?.role === "admin";

  return (
    <div className="space-y-6">
      <div className="flex items-start justify-between">
        <div>
          <h1 className="text-2xl font-semibold tracking-tight">
            Service configuration
          </h1>
          <p className="text-sm text-muted-foreground">
            Tune pipeline and live-system thresholds.
          </p>
        </div>
        <Link
          href="/config/live-languages"
          className="text-sm text-primary hover:underline"
        >
          Fast-tier languages →
        </Link>
      </div>

      <div className="rounded-lg border border-yellow-500/40 bg-yellow-500/10 p-3 text-sm text-yellow-700 dark:text-yellow-400">
        Config changes may require a service restart to take effect.
      </div>

      {!isAdmin ? (
        <div className="rounded-lg ring-1 ring-foreground/10 p-8 text-center text-sm text-muted-foreground">
          Admin access required to edit configuration.
        </div>
      ) : (
        <>
          <Card>
            <CardHeader>
              <CardTitle>General</CardTitle>
              <CardDescription>
                Async pipeline accuracy and enrollment settings
              </CardDescription>
            </CardHeader>
            <CardContent>
              <ConfigForm fields={GENERAL_FIELDS} />
            </CardContent>
          </Card>

          <Card>
            <CardHeader>
              <CardTitle>Live system</CardTitle>
              <CardDescription>
                Live transcription session and routing settings
              </CardDescription>
            </CardHeader>
            <CardContent>
              <ConfigForm fields={LIVE_FIELDS} />
            </CardContent>
          </Card>
        </>
      )}
    </div>
  );
}
