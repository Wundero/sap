"use client";

import { Fragment, useState } from "react";

import type { Segment } from "@sap-admin/api/types";
import { cn } from "@sap-admin/ui/lib/utils";

import { Badge } from "@/components/ui/badge";

function speakerLabel(segment: Segment): string {
  return segment.speaker.label ?? segment.speaker.cluster_id;
}

function formatSeconds(seconds: number): string {
  return `${seconds.toFixed(1)}s`;
}

export function SegmentsTable({ segments }: { segments: Segment[] }) {
  const [expanded, setExpanded] = useState<number | null>(null);

  if (segments.length === 0) {
    return (
      <p className="py-4 text-sm text-muted-foreground">
        No segments in result.
      </p>
    );
  }

  return (
    <div className="overflow-x-auto">
      <table className="w-full border-collapse text-sm">
        <thead>
          <tr className="border-b text-left text-xs text-muted-foreground">
            <th className="px-3 py-2 font-medium">Start</th>
            <th className="px-3 py-2 font-medium">End</th>
            <th className="px-3 py-2 font-medium">Speaker</th>
            <th className="px-3 py-2 font-medium">Lang</th>
            <th className="px-3 py-2 font-medium">Text</th>
            <th className="px-3 py-2 font-medium">Conf</th>
            <th className="px-3 py-2 font-medium">Flags</th>
          </tr>
        </thead>
        <tbody>
          {segments.map((segment, i) => (
            <Fragment key={`${segment.start}-${i}`}>
              <tr
                onClick={() => setExpanded(expanded === i ? null : i)}
                className={cn(
                  "cursor-pointer border-b last:border-b-0",
                  segment.escalated && "hover:bg-muted/50",
                )}
              >
                <td className="px-3 py-2 tabular-nums text-muted-foreground">
                  {formatSeconds(segment.start)}
                </td>
                <td className="px-3 py-2 tabular-nums text-muted-foreground">
                  {formatSeconds(segment.end)}
                </td>
                <td className="px-3 py-2">{speakerLabel(segment)}</td>
                <td className="px-3 py-2 uppercase">{segment.language}</td>
                <td className="max-w-md px-3 py-2">{segment.text}</td>
                <td className="px-3 py-2 tabular-nums">
                  {segment.confidence.toFixed(2)}
                </td>
                <td className="px-3 py-2">
                  <div className="flex flex-wrap gap-1">
                    {segment.escalated && <Badge variant="warning">escalated</Badge>}
                    {segment.flagged_for_review && (
                      <Badge variant="danger">review</Badge>
                    )}
                    {segment.escalation_failed && (
                      <Badge variant="danger">escalation failed</Badge>
                    )}
                  </div>
                </td>
              </tr>
              {expanded === i && (
                <tr className="border-b">
                  <td colSpan={7} className="bg-muted/30 px-3 py-3">
                    <div className="space-y-3 text-sm">
                      {segment.agreement_score !== null && (
                        <div>
                          <span className="text-xs text-muted-foreground">
                            agreement score:{" "}
                          </span>
                          {segment.agreement_score.toFixed(3)}
                        </div>
                      )}
                      {segment.hypotheses && segment.hypotheses.length > 0 && (
                        <div className="space-y-1">
                          <div className="text-xs text-muted-foreground">
                            Hypotheses
                          </div>
                          {segment.hypotheses.map((h) => (
                            <div key={h.model} className="flex gap-2">
                              <span className="font-mono text-xs text-muted-foreground">
                                {h.model}
                              </span>
                              <span>“{h.text}”</span>
                              <span className="tabular-nums text-muted-foreground">
                                ({h.confidence.toFixed(2)})
                              </span>
                            </div>
                          ))}
                        </div>
                      )}
                      {segment.contested_spans &&
                        segment.contested_spans.length > 0 && (
                          <div className="space-y-1">
                            <div className="text-xs text-muted-foreground">
                              Contested spans
                            </div>
                            {segment.contested_spans.map((span, j) => (
                              <div key={j} className="flex gap-2">
                                <span className="font-mono text-xs text-muted-foreground">
                                  [{span.start_word}–{span.end_word}]
                                </span>
                                <span>“{span.text}”</span>
                                <span className="tabular-nums text-muted-foreground">
                                  margin {span.margin.toFixed(2)}
                                </span>
                              </div>
                            ))}
                          </div>
                        )}
                    </div>
                  </td>
                </tr>
              )}
            </Fragment>
          ))}
        </tbody>
      </table>
    </div>
  );
}
