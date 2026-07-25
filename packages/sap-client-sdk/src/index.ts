/**
 * sap-client-sdk: ReliableAudioRecorder for browser.
 * Stub — see plans/17-fallback-sdk.md for full spec.
 */
export interface RecorderConfig {
  sessionId: string;
  authToken: string;
  primaryUrl: string;
  fallbackUrl: string;
  codec?: "opus" | "pcm";
  fallbackFailureThreshold?: number;
  refreshToken: string;
}

export interface RecorderState {
  status: "idle" | "recording" | "stopping" | "stopped";
  deliveryPath: "primary" | "fallback";
  pendingChunks: number;
  ackedChunks: number;
}

export class ReliableAudioRecorder {
  constructor(_config: RecorderConfig) {
    throw new Error("ReliableAudioRecorder not yet implemented (stub)");
  }

  async start(): Promise<void> {
    throw new Error("Not implemented");
  }

  async stop(): Promise<void> {
    throw new Error("Not implemented");
  }

  getState(): RecorderState {
    throw new Error("Not implemented");
  }

  async destroy(): Promise<void> {
    throw new Error("Not implemented");
  }
}
