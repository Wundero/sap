"use client";

import { Check, MonitorSmartphone, Server, Upload } from "lucide-react";
import type { RunConfig, RunMode } from "@/lib/domain";
import type { ModelInfo, SpeakerDto } from "@/lib/client/types";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Switch } from "@/components/ui/switch";
import { cn } from "@/lib/utils";

const MODES: {
  id: RunMode;
  label: string;
  hint: string;
  icon: typeof Server;
}[] = [
  {
    id: "live",
    label: "Live",
    hint: "Microphone streams now; final runs after stop.",
    icon: Server,
  },
  {
    id: "record-upload",
    label: "Record then process",
    hint: "Record a clip, upload reliably, then get the final.",
    icon: MonitorSmartphone,
  },
  {
    id: "file-upload",
    label: "Upload file",
    hint: "Send an existing audio file as an async job.",
    icon: Upload,
  },
];

const selectClass =
  "h-9 w-full rounded-lg border border-input bg-background px-3 text-sm outline-none focus-visible:border-ring focus-visible:ring-3 focus-visible:ring-ring/50 disabled:opacity-50";

function optionalNumber(value: string): number | undefined {
  if (value.trim() === "") return undefined;
  const number = Number(value);
  return Number.isFinite(number) ? number : undefined;
}

export function RunForm({
  config,
  onChange,
  title,
  onTitleChange,
  models,
  speakers,
  file,
  onFileChange,
  errors,
}: {
  config: RunConfig;
  onChange: (config: RunConfig) => void;
  title: string;
  onTitleChange: (title: string) => void;
  models: ModelInfo[];
  speakers: SpeakerDto[];
  file: File | null;
  onFileChange: (file: File | null) => void;
  errors: Record<string, string>;
}) {
  function selectMode(mode: RunMode) {
    if (mode === "live") {
      onChange({
        ...config,
        mode,
        draftSource:
          config.draftSource === "none" ? "server" : config.draftSource,
        localModelId:
          config.draftSource === "local"
            ? (config.localModelId ?? models[0]?.id)
            : undefined,
      });
      return;
    }
    onChange({ ...config, mode, draftSource: "none", localModelId: undefined });
  }

  function toggleSpeaker(id: string, selected: boolean) {
    onChange({
      ...config,
      speakerIds: selected
        ? [...new Set([...config.speakerIds, id])]
        : config.speakerIds.filter((speakerId) => speakerId !== id),
    });
  }

  return (
    <Card className="overflow-hidden">
      <CardHeader className="border-b bg-muted/30">
        <CardTitle>Run matrix</CardTitle>
        <CardDescription>
          Choose the input path and the behaviours to exercise. Each start
          submits independently.
        </CardDescription>
      </CardHeader>
      <CardContent className="space-y-7 pt-6">
        <section className="space-y-3">
          <Label>Input path</Label>
          <div className="grid gap-2" role="radiogroup" aria-label="Input path">
            {MODES.map((mode) => {
              const active = config.mode === mode.id;
              const Icon = mode.icon;
              return (
                <button
                  key={mode.id}
                  type="button"
                  role="radio"
                  aria-checked={active}
                  onClick={() => selectMode(mode.id)}
                  className={cn(
                    "flex items-start gap-3 rounded-xl border px-3 py-3 text-left transition-colors",
                    active
                      ? "border-primary bg-primary/5 ring-1 ring-primary"
                      : "hover:bg-muted/50",
                  )}
                >
                  <Icon className="mt-0.5 size-4 shrink-0" />
                  <span className="min-w-0 flex-1">
                    <span className="block text-sm font-medium">
                      {mode.label}
                    </span>
                    <span className="block text-xs text-muted-foreground">
                      {mode.hint}
                    </span>
                  </span>
                  {active ? (
                    <Check className="size-4 shrink-0 text-primary" />
                  ) : null}
                </button>
              );
            })}
          </div>
        </section>

        <section className="space-y-2">
          <Label htmlFor="run-title">Title (optional)</Label>
          <Input
            id="run-title"
            value={title}
            onChange={(event) => onTitleChange(event.target.value)}
            placeholder="e.g. Two speakers, server drafts"
            maxLength={120}
          />
        </section>

        {config.mode === "live" ? (
          <section className="space-y-3">
            <Label>Live drafts</Label>
            <div className="grid grid-cols-2 gap-2">
              <button
                type="button"
                onClick={() =>
                  onChange({
                    ...config,
                    draftSource: "server",
                    localModelId: undefined,
                  })
                }
                className={cn(
                  "rounded-lg border px-3 py-2 text-sm transition-colors",
                  config.draftSource === "server"
                    ? "border-primary bg-primary/5 font-medium"
                    : "hover:bg-muted/50",
                )}
              >
                Server
              </button>
              <button
                type="button"
                onClick={() =>
                  onChange({
                    ...config,
                    draftSource: "local",
                    localModelId: config.localModelId ?? models[0]?.id,
                  })
                }
                disabled={models.length === 0}
                className={cn(
                  "rounded-lg border px-3 py-2 text-sm transition-colors disabled:opacity-50",
                  config.draftSource === "local"
                    ? "border-primary bg-primary/5 font-medium"
                    : "hover:bg-muted/50",
                )}
              >
                On-device
              </button>
            </div>
            {config.draftSource === "local" ? (
              <div className="space-y-2 rounded-lg border bg-muted/20 p-3">
                <Label htmlFor="local-model">On-device model</Label>
                <select
                  id="local-model"
                  className={selectClass}
                  value={config.localModelId ?? ""}
                  onChange={(event) =>
                    onChange({
                      ...config,
                      localModelId: event.target.value || undefined,
                    })
                  }
                >
                  {models.map((model) => (
                    <option key={model.id} value={model.id}>
                      {model.name}
                      {model.sizeBytes
                        ? ` · ${Math.round(model.sizeBytes / 1_000_000)} MB`
                        : ""}
                    </option>
                  ))}
                </select>
                <p className="text-xs text-muted-foreground">
                  Downloads and loads before capture. SAP is the model proxy;
                  the SDK may fall back to server transcription if the model
                  fails or lags.
                </p>
                {errors.localModelId ? (
                  <p className="text-xs text-destructive">
                    {errors.localModelId}
                  </p>
                ) : null}
              </div>
            ) : null}
          </section>
        ) : null}

        {config.mode === "file-upload" ? (
          <section className="space-y-2">
            <Label htmlFor="audio-file">Audio file</Label>
            <Input
              id="audio-file"
              type="file"
              accept="audio/*,.wav,.webm,.mp3,.m4a,.ogg"
              onChange={(event) =>
                onFileChange(event.target.files?.[0] ?? null)
              }
              className="h-auto py-2 file:mr-3"
            />
            <p className="text-xs text-muted-foreground">
              {file
                ? `${file.name} · ${(file.size / 1024 / 1024).toFixed(2)} MiB`
                : "WAV, WebM/Opus, MP3, M4A or OGG."}
            </p>
            {errors.file ? (
              <p className="text-xs text-destructive">{errors.file}</p>
            ) : null}
          </section>
        ) : null}

        <section className="space-y-4 border-t pt-6">
          <div>
            <h3 className="text-sm font-medium">Final transcript options</h3>
            <p className="text-xs text-muted-foreground">
              Applied after audio is finalized. Leave blank to use the SAP
              deployment defaults.
            </p>
          </div>
          <div className="grid gap-4 sm:grid-cols-3">
            <div className="space-y-2">
              <Label htmlFor="language">Language</Label>
              <Input
                id="language"
                placeholder="auto"
                value={config.language ?? ""}
                onChange={(event) =>
                  onChange({
                    ...config,
                    language: event.target.value || undefined,
                  })
                }
                maxLength={32}
              />
            </div>
            <div className="space-y-2">
              <Label htmlFor="min-speakers">Min speakers</Label>
              <Input
                id="min-speakers"
                type="number"
                min={1}
                max={32}
                placeholder="default"
                value={config.minSpeakers ?? ""}
                onChange={(event) =>
                  onChange({
                    ...config,
                    minSpeakers: optionalNumber(event.target.value),
                  })
                }
              />
            </div>
            <div className="space-y-2">
              <Label htmlFor="max-speakers">Max speakers</Label>
              <Input
                id="max-speakers"
                type="number"
                min={1}
                max={32}
                placeholder="default"
                value={config.maxSpeakers ?? ""}
                onChange={(event) =>
                  onChange({
                    ...config,
                    maxSpeakers: optionalNumber(event.target.value),
                  })
                }
              />
              {errors.maxSpeakers ? (
                <p className="text-xs text-destructive">{errors.maxSpeakers}</p>
              ) : null}
            </div>
          </div>

          <div className="space-y-3 rounded-xl border bg-muted/20 p-3">
            <div>
              <p className="text-sm font-medium">Known-speaker matching</p>
              <p className="text-xs text-muted-foreground">
                Select enrolled speakers. Unchecked means no speaker filter is
                sent.
              </p>
            </div>
            {speakers.length === 0 ? (
              <p className="text-xs text-muted-foreground">
                No speakers enrolled yet. Add snippets on the Speakers page.
              </p>
            ) : (
              <div className="space-y-2">
                {speakers.map((speaker) => {
                  const selected = config.speakerIds.includes(speaker.id);
                  return (
                    <label
                      key={speaker.id}
                      className="flex cursor-pointer items-center justify-between gap-3 rounded-lg border bg-background px-3 py-2"
                    >
                      <span className="min-w-0">
                        <span className="block truncate text-sm font-medium">
                          {speaker.displayName ?? speaker.externalId}
                        </span>
                        <span className="block text-xs text-muted-foreground">
                          {speaker.sampleCount} sample
                          {speaker.sampleCount === 1 ? "" : "s"}
                        </span>
                      </span>
                      <Switch
                        checked={selected}
                        onCheckedChange={(checked) =>
                          toggleSpeaker(speaker.id, checked)
                        }
                      />
                    </label>
                  );
                })}
                {config.speakerIds.length > 0 ? (
                  <div className="flex items-center gap-3 pt-1">
                    <Label htmlFor="threshold" className="shrink-0 text-xs">
                      Match threshold
                    </Label>
                    <Input
                      id="threshold"
                      type="number"
                      min={0}
                      max={1}
                      step={0.01}
                      placeholder="SAP default"
                      value={config.speakerMatchThreshold ?? ""}
                      onChange={(event) =>
                        onChange({
                          ...config,
                          speakerMatchThreshold: optionalNumber(
                            event.target.value,
                          ),
                        })
                      }
                    />
                  </div>
                ) : null}
              </div>
            )}
            {errors.speakerIds ? (
              <p className="text-xs text-destructive">{errors.speakerIds}</p>
            ) : null}
          </div>

          <p className="rounded-lg border border-dashed px-3 py-2 text-xs text-muted-foreground">
            Diarization and known-speaker labels are produced only by the final
            pass, when configured in SAP. Timings are always shown. Live
            provisional text never contains diarization.
          </p>
        </section>
      </CardContent>
    </Card>
  );
}
