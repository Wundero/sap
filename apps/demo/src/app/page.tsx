import { Workbench } from "@/components/workbench";

export default function Home() {
  return (
    <div className="space-y-6">
      <div className="max-w-2xl">
        <p className="text-xs font-medium uppercase tracking-[0.18em] text-muted-foreground">
          Local test bench
        </p>
        <h1 className="mt-1.5 text-2xl font-semibold tracking-tight sm:text-3xl">
          Configure a run, start it, move on.
        </h1>
        <p className="mt-2 text-sm text-muted-foreground">
          Exercise SAP&apos;s live, recorded and uploaded paths with real
          workspace SDKs. Runs continue independently after submission, so you
          never wait for one to finish before starting the next.
        </p>
      </div>
      <Workbench />
    </div>
  );
}
