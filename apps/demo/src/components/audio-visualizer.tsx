"use client";

import { useEffect, useRef, useState } from "react";
import { cn } from "@/lib/utils";

/**
 * Bar meter adapted from LiveKit Agents UI's AgentAudioVisualizerBar
 * (Apache-2.0). The public visual language is kept, but levels come from a
 * browser AnalyserNode instead of a LiveKit audio track.
 */
export function AudioVisualizer({
  active,
  bars = 5,
  className,
}: {
  active: boolean;
  bars?: number;
  className?: string;
}) {
  const [levels, setLevels] = useState<number[]>(() =>
    Array.from({ length: bars }, () => 12),
  );
  const frame = useRef<number | null>(null);

  useEffect(() => {
    if (
      !active ||
      typeof navigator === "undefined" ||
      !navigator.mediaDevices
    ) {
      setLevels(Array.from({ length: bars }, () => 12));
      return;
    }

    let cancelled = false;
    let stream: MediaStream | null = null;
    let context: AudioContext | null = null;

    async function start() {
      try {
        stream = await navigator.mediaDevices.getUserMedia({ audio: true });
        if (cancelled) {
          stream.getTracks().forEach((track) => track.stop());
          return;
        }
        context = new AudioContext();
        const analyser = context.createAnalyser();
        analyser.fftSize = 256;
        analyser.smoothingTimeConstant = 0.72;
        context.createMediaStreamSource(stream).connect(analyser);
        const data = new Uint8Array(analyser.frequencyBinCount);

        const tick = () => {
          analyser.getByteFrequencyData(data);
          const next = Array.from({ length: bars }, (_, index) => {
            const start = Math.floor((index / bars) * data.length * 0.55);
            const end = Math.max(
              start + 1,
              Math.floor(((index + 1) / bars) * data.length * 0.55),
            );
            let sum = 0;
            for (let bin = start; bin < end; bin++) sum += data[bin] ?? 0;
            const average = sum / (end - start) / 255;
            return Math.max(12, Math.min(100, Math.round(average * 150)));
          });
          setLevels((previous) =>
            previous.map((value, index) =>
              Math.round(value * 0.45 + (next[index] ?? 12) * 0.55),
            ),
          );
          frame.current = requestAnimationFrame(tick);
        };
        frame.current = requestAnimationFrame(tick);
      } catch {
        if (!cancelled) setLevels(Array.from({ length: bars }, () => 12));
      }
    }

    void start();
    return () => {
      cancelled = true;
      if (frame.current !== null) cancelAnimationFrame(frame.current);
      stream?.getTracks().forEach((track) => track.stop());
      void context?.close();
    };
  }, [active, bars]);

  return (
    <div
      aria-hidden="true"
      className={cn("flex h-20 items-center justify-center gap-1.5", className)}
    >
      {levels.map((level, index) => (
        <span
          key={index}
          className={cn(
            "w-2 rounded-full bg-primary transition-[height,opacity] duration-150 ease-out",
            active ? "opacity-100" : "opacity-30",
          )}
          style={{ height: `${active ? level : 12}%` }}
        />
      ))}
    </div>
  );
}
