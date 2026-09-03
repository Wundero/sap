import { PIPELINE_STAGES } from "@sap-admin/api/pipeline";
import { cn } from "@sap-admin/ui/lib/utils";

export interface StageStatus {
  stageName: string;
  status: string;
}

export function PipelineProgress({ stages }: { stages: StageStatus[] }) {
  const statusByStage = new Map(stages.map((s) => [s.stageName, s.status]));

  return (
    <div className="flex items-start gap-0 overflow-x-auto py-3">
      {PIPELINE_STAGES.map((stage, i) => {
        const status = statusByStage.get(stage.name) ?? "pending";
        return (
          <div key={stage.name} className="flex items-start">
            <div className="flex w-16 flex-col items-center gap-1.5">
              <div
                className={cn(
                  "h-2.5 w-2.5 rounded-full",
                  status === "completed" && "bg-emerald-500",
                  status === "failed" && "bg-red-500",
                  status === "processing" && "animate-pulse bg-blue-500",
                  status === "pending" && "bg-muted-foreground/40",
                )}
              />
              <span className="whitespace-nowrap text-[10px] text-muted-foreground">
                {stage.label}
              </span>
            </div>
            {i < PIPELINE_STAGES.length - 1 && (
              <div className="mt-1 h-px w-5 shrink-0 bg-border" />
            )}
          </div>
        );
      })}
    </div>
  );
}
