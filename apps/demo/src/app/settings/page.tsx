"use client";

import { useEffect, useState } from "react";
import { CheckCircle2, CircleAlert, RefreshCw, Save } from "lucide-react";
import { toast } from "sonner";
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { getHealth, getRates, saveRates } from "@/lib/client/api";
import type { CostRates, HealthDto } from "@/lib/client/types";

interface RateInputs {
  currency: string;
  finalAudioMinute: string;
  liveAudioMinute: string;
  localDraftMinute: string;
}

function toInputs(rates: CostRates): RateInputs {
  const text = (value: number | null) => (value === null ? "" : String(value));
  return {
    currency: rates.currency,
    finalAudioMinute: text(rates.finalAudioMinute),
    liveAudioMinute: text(rates.liveAudioMinute),
    localDraftMinute: text(rates.localDraftMinute),
  };
}

function parseRate(value: string): number | null | "invalid" {
  if (value.trim() === "") return null;
  const number = Number(value);
  if (!Number.isFinite(number) || number < 0) return "invalid";
  return number;
}

export default function SettingsPage() {
  const [inputs, setInputs] = useState<RateInputs>({
    currency: "USD",
    finalAudioMinute: "",
    liveAudioMinute: "",
    localDraftMinute: "",
  });
  const [health, setHealth] = useState<HealthDto | null>(null);
  const [healthLoading, setHealthLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [loaded, setLoaded] = useState(false);

  async function refreshHealth() {
    setHealthLoading(true);
    try {
      setHealth(await getHealth());
    } catch (caught) {
      setHealth({
        ok: false,
        sapBaseUrl: "",
        authConfigured: false,
        error: caught instanceof Error ? caught.message : String(caught),
      });
    } finally {
      setHealthLoading(false);
    }
  }

  useEffect(() => {
    void getRates()
      .then((result) => {
        setInputs(toInputs(result.rates));
        setLoaded(true);
      })
      .catch((caught) =>
        toast.error("Could not load settings", { description: String(caught) }),
      );
    void refreshHealth();
  }, []);

  async function save() {
    if (!/^[A-Za-z]{3}$/.test(inputs.currency.trim())) {
      toast.error("Currency must be a three-letter code such as USD");
      return;
    }
    const finalAudioMinute = parseRate(inputs.finalAudioMinute);
    const liveAudioMinute = parseRate(inputs.liveAudioMinute);
    const localDraftMinute = parseRate(inputs.localDraftMinute);
    if (
      finalAudioMinute === "invalid" ||
      liveAudioMinute === "invalid" ||
      localDraftMinute === "invalid"
    ) {
      toast.error("Rates must be blank or a non-negative number");
      return;
    }
    setSaving(true);
    try {
      const result = await saveRates({
        currency: inputs.currency.trim().toUpperCase(),
        finalAudioMinute,
        liveAudioMinute,
        localDraftMinute,
      });
      setInputs(toInputs(result.rates));
      toast.success("Rates saved", {
        description: "Existing run estimates recalculate with these rates.",
      });
    } catch (caught) {
      toast.error("Could not save rates", { description: String(caught) });
    } finally {
      setSaving(false);
    }
  }

  return (
    <div className="space-y-6">
      <div>
        <p className="text-xs font-medium uppercase tracking-[0.18em] text-muted-foreground">
          Workspace
        </p>
        <h1 className="mt-1 text-2xl font-semibold tracking-tight">Settings</h1>
        <p className="mt-1 max-w-2xl text-sm text-muted-foreground">
          Connection details come from the demo server&apos;s environment. Rates
          are stored in the demo database and applied to every estimate at view
          time.
        </p>
      </div>

      <div className="grid gap-6 lg:grid-cols-2">
        <Card>
          <CardHeader>
            <CardTitle className="text-base">SAP connection</CardTitle>
            <CardDescription>
              Server-side health check using the workspace server SDK.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            {health ? (
              <>
                <div className="flex items-center gap-2">
                  {health.ok ? (
                    <CheckCircle2 className="size-4 text-emerald-600" />
                  ) : (
                    <CircleAlert className="size-4 text-destructive" />
                  )}
                  <span className="text-sm font-medium">
                    {health.ok ? "Reachable" : "Not reachable"}
                  </span>
                  <Badge variant="outline" className="ml-auto">
                    {health.authConfigured
                      ? "API key configured"
                      : "No API key"}
                  </Badge>
                </div>
                <dl className="space-y-2 rounded-lg border bg-muted/20 p-3 text-sm">
                  <div className="flex justify-between gap-3">
                    <dt className="text-muted-foreground">SAP base URL</dt>
                    <dd
                      className="truncate font-mono text-xs"
                      title={health.sapBaseUrl}
                    >
                      {health.sapBaseUrl}
                    </dd>
                  </div>
                  <div className="flex justify-between gap-3">
                    <dt className="text-muted-foreground">Status</dt>
                    <dd className="font-mono text-xs">
                      {health.ok ? health.status : "error"}
                    </dd>
                  </div>
                </dl>
                {health.error ? (
                  <Alert variant="destructive">
                    <AlertTitle>Connection error</AlertTitle>
                    <AlertDescription className="break-words">
                      {health.error}
                    </AlertDescription>
                  </Alert>
                ) : null}
              </>
            ) : (
              <p className="text-sm text-muted-foreground">Checking SAP…</p>
            )}
            <Button
              variant="outline"
              size="sm"
              onClick={() => void refreshHealth()}
              disabled={healthLoading}
            >
              <RefreshCw
                className={healthLoading ? "animate-spin" : undefined}
              />{" "}
              Check again
            </Button>
          </CardContent>
        </Card>

        <Card>
          <CardHeader>
            <CardTitle className="text-base">Cost estimate rates</CardTitle>
            <CardDescription>
              Optional unit prices. Blank quantities stay unpriced, not zero.
            </CardDescription>
          </CardHeader>
          <CardContent className="space-y-4">
            <div className="space-y-2">
              <Label htmlFor="currency">Currency</Label>
              <Input
                id="currency"
                value={inputs.currency}
                maxLength={3}
                onChange={(event) =>
                  setInputs({
                    ...inputs,
                    currency: event.target.value.toUpperCase(),
                  })
                }
                className="w-28 font-mono uppercase"
              />
            </div>
            <div className="grid gap-4 sm:grid-cols-3">
              <div className="space-y-2">
                <Label htmlFor="final-rate">Final audio / minute</Label>
                <Input
                  id="final-rate"
                  inputMode="decimal"
                  placeholder="unpriced"
                  value={inputs.finalAudioMinute}
                  onChange={(event) =>
                    setInputs({
                      ...inputs,
                      finalAudioMinute: event.target.value,
                    })
                  }
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="live-rate">Server live / minute</Label>
                <Input
                  id="live-rate"
                  inputMode="decimal"
                  placeholder="unpriced"
                  value={inputs.liveAudioMinute}
                  onChange={(event) =>
                    setInputs({
                      ...inputs,
                      liveAudioMinute: event.target.value,
                    })
                  }
                />
              </div>
              <div className="space-y-2">
                <Label htmlFor="local-rate">On-device / minute</Label>
                <Input
                  id="local-rate"
                  inputMode="decimal"
                  placeholder="unpriced"
                  value={inputs.localDraftMinute}
                  onChange={(event) =>
                    setInputs({
                      ...inputs,
                      localDraftMinute: event.target.value,
                    })
                  }
                />
              </div>
            </div>
            <p className="rounded-lg border border-dashed px-3 py-2 text-xs text-muted-foreground">
              Each rate is multiplied by the captured-audio minutes handled by
              that path. These are coarse proxies, not measured GPU seconds or
              provider charges. Enter <span className="font-mono">0</span> to
              make a path free; leave it blank to keep estimates incomplete.
            </p>
            <Button disabled={saving || !loaded} onClick={() => void save()}>
              <Save /> {saving ? "Saving…" : "Save rates"}
            </Button>
          </CardContent>
        </Card>
      </div>
    </div>
  );
}
