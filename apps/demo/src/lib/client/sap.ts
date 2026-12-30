import {
  AsyncJobsClient,
  RecordingsClient,
  SdkTransport,
  SpeakersClient,
} from "@sam-audio/client-sdk";
import type { CredentialProvider } from "@sam-audio/client-sdk";
import type { PublicConfig } from "./types";

export interface BrowserSap {
  transport: SdkTransport;
  recordings: RecordingsClient;
  jobs: AsyncJobsClient;
  speakers: SpeakersClient;
  credentials: CredentialProvider;
}

export function browserSap(config: PublicConfig): BrowserSap {
  const credentials: CredentialProvider = config.sapApiKey
    ? { getAccessToken: () => config.sapApiKey }
    : {};
  const transport = new SdkTransport({
    baseUrl: config.sapBaseUrl,
    credentials,
  });
  return {
    transport,
    recordings: new RecordingsClient(transport),
    jobs: new AsyncJobsClient(transport),
    speakers: new SpeakersClient(transport),
    credentials,
  };
}
