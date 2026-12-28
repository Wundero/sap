/** Small REST clients for async jobs and speaker snippets. */

import type { TranscribePolicy } from "./recordings";
import { SdkRequestError, type SdkTransport } from "./transport";

export interface Speaker {
  id: string;
  external_id: string;
  display_name?: string | null;
  candidate_names?: string[];
  samples?: unknown[];
}

export class SpeakersClient {
  public constructor(private readonly transport: SdkTransport) {}

  public create(
    externalId: string,
    displayName?: string,
    candidateNames?: string[],
  ): Promise<Speaker> {
    return this.transport.json<Speaker>("/v1/speakers", {
      method: "POST",
      body: JSON.stringify({
        external_id: externalId,
        ...(displayName === undefined ? {} : { display_name: displayName }),
        ...(candidateNames === undefined ? {} : { candidate_names: candidateNames }),
      }),
    });
  }

  public get(id: string): Promise<Speaker> {
    return this.transport.json<Speaker>(`/v1/speakers/${encodeURIComponent(id)}`);
  }

  public addSample(
    id: string,
    audio: Blob | ArrayBuffer | Uint8Array,
    options: { contentType?: string; destination?: string } = {},
  ): Promise<unknown> {
    const body =
      audio instanceof Blob
        ? audio
        : audio instanceof Uint8Array
          ? audio.slice().buffer
          : audio;
    const params = new URLSearchParams();
    if (options.destination) params.set("destination", options.destination);
    const query = params.toString();
    return this.transport.json(
      `/v1/speakers/${encodeURIComponent(id)}/samples${query ? `?${query}` : ""}`,
      {
        method: "POST",
        headers: {
          "Content-Type": options.contentType ?? "application/octet-stream",
        },
        body,
      },
    );
  }

  public async deleteSample(id: string, sampleId: string): Promise<void> {
    const response = await this.transport.request(
      `/v1/speakers/${encodeURIComponent(id)}/samples/${encodeURIComponent(sampleId)}`,
      { method: "DELETE" },
    );
    if (!response.ok && response.status !== 404) {
      throw await SdkRequestError.fromResponse(response);
    }
  }

  public async delete(id: string): Promise<void> {
    const response = await this.transport.request(`/v1/speakers/${encodeURIComponent(id)}`, {
      method: "DELETE",
    });
    if (!response.ok && response.status !== 404) {
      throw await SdkRequestError.fromResponse(response);
    }
  }
}

export interface AsyncJob {
  id: string;
  audio_id?: string;
  status?: string;
  result?: unknown;
  error?: string | null;
  [key: string]: unknown;
}

export class AsyncJobsClient {
  public constructor(private readonly transport: SdkTransport) {}

  public async uploadAudio(
    audio: Blob | ArrayBuffer | Uint8Array,
    options: { destination?: string; mediaType?: string } = {},
  ): Promise<{ id: string; size_bytes: number }> {
    const body =
      audio instanceof Blob
        ? audio
        : audio instanceof Uint8Array
          ? audio.slice().buffer
          : audio;
    const params = new URLSearchParams();
    if (options.destination) params.set("destination", options.destination);
    const query = params.toString();
    return this.transport.json(`/v1/audio${query ? `?${query}` : ""}`, {
      method: "POST",
      headers: {
        "Content-Type":
          options.mediaType ??
          (audio instanceof Blob && audio.type ? audio.type : "application/octet-stream"),
      },
      body,
    });
  }

  public createJob(
    audioId: string,
    policy: TranscribePolicy = {},
  ): Promise<AsyncJob> {
    return this.transport.json<AsyncJob>("/v1/jobs", {
      method: "POST",
      body: JSON.stringify({ audio_id: audioId, policy }),
    });
  }

  public getJob(id: string): Promise<AsyncJob> {
    return this.transport.json<AsyncJob>(`/v1/jobs/${encodeURIComponent(id)}`);
  }
}
