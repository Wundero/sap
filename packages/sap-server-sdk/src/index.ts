import {
  CreateAppKeySchema,
  CreateConversationSchema,
  CreateEmailContactRequestSchema,
  CreateJobSchema,
  CreateLiveTicketSchema,
  CreateManagedAppSchema,
  CreateManagedOAuthClientSchema,
  CreateRecordingSchema,
  CreateRegistrationTokenSchema,
  ApproveMetadataDocumentSchema,
  CreateSessionSchema,
  CreateSignupRequestSchema,
  CreateSpeakerSchema,
  CreateTtsResourceSchema,
  CreateTurnSchema,
  CreateWebhookEndpointSchema,
  DeleteManagedAppSchema,
  EmailVerificationConfirmRequestSchema,
  EmailUnsubscribeRequestSchema,
  FinalizeRecordingSchema,
  NewGrantSchema,
  PanelEmailMessageRequestSchema,
  PrivacyJobCreatedSchema,
  PrivacyJobInfoSchema,
  RecoverSignupRequestSchema,
  RetryRecordingTranscriptionSchema,
  RotateKeySchema,
  RotateOAuthClientSchema,
  SetBudgetAlertsRequestSchema,
  TtsRequestSchema,
  UpdateAppLimitSchema,
  UpdateContactMessagePreferencesSchema,
  UpdateManagedAppSchema,
} from "./zod";
import {
  Transport,
  type CredentialProvider,
  type FetchLike,
  type RequestOptions,
  type RetryOptions,
} from "./transport";
import type {
  AddedSpeakerSample,
  AllowedNamePage,
  ApproveMetadataDocumentInput,
  AppDeletionImpact,
  BinaryBody,
  BudgetAlertHistory,
  BudgetAlerts,
  ChunkAck,
  Conversation,
  ContactMessagePreferences,
  CreateConversationInput,
  CreateEmailContactInput,
  CreateJobInput,
  CreateLiveTicketInput,
  CreateManagedAppInput,
  CreateManagedAppKeyInput,
  CreateManagedOAuthClientInput,
  CreateRecordingGrantInput,
  CreateRegistrationTokenInput,
  CreateRecordingInput,
  CreateSessionInput,
  CreateSignupInput,
  CreateSpeakerInput,
  CreateTtsResourceInput,
  CreatedConversation,
  CreatedJob,
  CreatedLiveTicket,
  CreatedManagedKey,
  CreatedManagedOAuthClient,
  CreatedRegistrationToken,
  CreatedRecording,
  CreatedRecordingGrant,
  CreatedSession,
  CreatedSpeaker,
  CreatedTtsResource,
  CreatedTurn,
  CreatedWebhookEndpoint,
  DeleteManagedAppInput,
  DeletedManagedApp,
  EmailAccepted,
  EmailContactInfo,
  EmailContactList,
  EmailUnsubscribed,
  EmailVerificationConfirmed,
  Job,
  JobIds,
  LimitUpdated,
  LimitsView,
  AuditRecordQuery,
  ManagedApiKeyInfo,
  ManagedApiKeyPage,
  ManagedApp,
  ManagedAppPage,
  ManagedOAuthClientInfo,
  ManagedOAuthClientPage,
  ManagementHistoryPage,
  CostQuery,
  CostReport,
  ModelAuditRecordList,
  ModelManifest,
  PanelEmailMessageInput,
  PrivacyJobCreated,
  PrivacyJobInfo,
  Recording,
  RecordingAudioOptions,
  RecordingCost,
  RecordingEvents,
  RecordingPage,
  RecordingTranscript,
  RecoverSignupInput,
  RegistrationTokenInfo,
  RegistrationTokenPage,
  RevokedGrant,
  RevokedManagedKey,
  RevokedManagedOAuthClient,
  RevokedRegistrationToken,
  RotateManagedKeyInput,
  RotateManagedOAuthClientInput,
  RotatedManagedOAuthClient,
  RotateWebhookSecretResult,
  Session,
  SessionTranscript,
  SetBudgetAlertsInput,
  SetSpendLimitInput,
  SignupAccepted,
  SignupOptions,
  SpendLimit,
  Speaker,
  TranscribePolicy,
  TranscriptRevisions,
  TtsStreamInput,
  UpdateAppLimitInput,
  UpdateContactMessagePreferencesInput,
  UpdateManagedAppInput,
  UploadedAudio,
  UsageQuery,
  UsageReport,
  VerifiedWebhookEndpoint,
  WebhookDelivery,
  WebhookEndpoint,
  WebhookEventType,
} from "./types";
export {
  SapApiError,
  SapConnectionError,
  type CredentialProvider,
  type RequestOptions,
  type RetryOptions,
  type SapApiErrorCode,
} from "./transport";
export {
  OAUTH_AWS_STS_ASSERTION_TYPE,
  createOAuthAwsRoleCredential,
  createOAuthClientSecretCredential,
  createOAuthPrivateKeyJwtCredential,
  createOAuthWorkloadCredential,
  type OAuthAwsPartition,
  type OAuthAwsRoleCredentials,
  type OAuthAwsRoleOptions,
  type OAuthClientSecretOptions,
  type OAuthPrivateKeyAlgorithm,
  type OAuthPrivateKeyJwtOptions,
  type OAuthWorkloadOptions,
} from "./oauth";
export type * from "./types";

export interface PrivacyRequestOptions extends RequestOptions {
  userReference?: string;
}

export interface SapClientOptions {
  baseUrl: string;
  credential: string | CredentialProvider;
  fetch?: FetchLike;
  retry?: RetryOptions;
  timeoutMs?: number;
}

const createJobInput = CreateJobSchema;
const createGrantInput = NewGrantSchema;
const createRecordingInput = CreateRecordingSchema;
const retranscribeInput = RetryRecordingTranscriptionSchema;
const finalizeRecordingInput = FinalizeRecordingSchema;
const createLiveTicketInput = CreateLiveTicketSchema;
const createTtsResourceInput = CreateTtsResourceSchema;
const ttsStreamInput = TtsRequestSchema;
const createSessionInput = CreateSessionSchema;
const createSpeakerInput = CreateSpeakerSchema;
const createConversationInput = CreateConversationSchema;
const createTurnInput = CreateTurnSchema;
const createEndpointInput = CreateWebhookEndpointSchema;
const createManagedAppInput = CreateManagedAppSchema;
const updateManagedAppInput = UpdateManagedAppSchema;
const deleteManagedAppInput = DeleteManagedAppSchema;
const createManagedAppKeyInput = CreateAppKeySchema;
const rotateManagedKeyInput = RotateKeySchema;
const createManagedOAuthClientInput = CreateManagedOAuthClientSchema;
const rotateManagedOAuthClientInput = RotateOAuthClientSchema;
const createRegistrationTokenInput = CreateRegistrationTokenSchema;
const approveMetadataDocumentInput = ApproveMetadataDocumentSchema;
const updateAppLimitInput = UpdateAppLimitSchema;
const setBudgetAlertsInput = SetBudgetAlertsRequestSchema;
const createEmailContactInput = CreateEmailContactRequestSchema;
const updateContactPreferencesInput = UpdateContactMessagePreferencesSchema;
const panelEmailMessageInput = PanelEmailMessageRequestSchema;
const confirmEmailVerificationInput = EmailVerificationConfirmRequestSchema;
const unsubscribeEmailInput = EmailUnsubscribeRequestSchema;
const privacyJobCreatedSchema = PrivacyJobCreatedSchema;
const privacyJobInfoSchema = PrivacyJobInfoSchema;
const createSignupInput = CreateSignupRequestSchema;
const recoverSignupInput = RecoverSignupRequestSchema;

function queryString(
  query: Record<string, string | number | boolean | undefined> = {},
): string {
  const params = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value !== undefined) params.set(key, String(value));
  }
  return params.size ? `?${params}` : "";
}

function withHeaders(
  request: RequestOptions,
  additions: Record<string, string>,
): RequestOptions {
  if (Object.keys(additions).length === 0) return request;
  const headers = new Headers(request.headers);
  for (const [key, value] of Object.entries(additions)) headers.set(key, value);
  return { ...request, headers };
}

function reportingQueryString(query: UsageQuery, format?: "csv"): string {
  return queryString({
    from: query.from,
    to: query.to,
    recorded_from: query.recordedFrom,
    recorded_to: query.recordedTo,
    app_id: query.appId,
    user_id: query.userId,
    user_reference: query.userReference,
    recording_id: query.recordingId,
    resource_type: query.resourceType,
    operation: query.operation,
    adjustments_only: query.adjustmentsOnly,
    step: query.step,
    group_by: Array.isArray(query.groupBy) ? query.groupBy.join(",") : query.groupBy,
    limit: query.limit,
    cursor: query.cursor,
    format,
  });
}

export function createSapClient(options: SapClientOptions) {
  const transport = new Transport(options);

  const jobs = {
    async create(input: CreateJobInput, request: RequestOptions = {}): Promise<CreatedJob> {
      const body = createJobInput.parse(input);
      return transport.request({ method: "POST", path: "/v1/jobs", body, idempotent: true, options: request });
    },
    get(id: string, request: RequestOptions = {}): Promise<Job> {
      return transport.request({ method: "GET", path: `/v1/jobs/${encodeURIComponent(id)}`, options: request });
    },
  };

  const audit = {
    list(
      auditQuery: AuditRecordQuery = {},
      request: RequestOptions = {},
    ): Promise<ModelAuditRecordList> {
      const query = queryString({
        session_id: auditQuery.sessionId,
        model: auditQuery.model,
        checksum: auditQuery.checksum,
        override: auditQuery.override,
        override_reason: auditQuery.overrideReason,
        purpose: auditQuery.purpose,
        limit: auditQuery.limit,
      });
      return transport.request({
        method: "GET",
        path: `/v1/audit-records${query}`,
        options: request,
      });
    },
  };

  const audio = {
    upload(
      body: BinaryBody,
      uploadOptions: { destination?: string; contentType?: string } = {},
      request: RequestOptions = {},
    ): Promise<UploadedAudio> {
      const query = queryString({ destination: uploadOptions.destination });
      return transport.request({
        method: "POST",
        path: `/v1/audio${query}`,
        rawBody: body as BodyInit,
        contentType: uploadOptions.contentType ?? "application/octet-stream",
        options: request,
      });
    },
  };

  const models = {
    list(request: RequestOptions = {}): Promise<ModelManifest> {
      return transport.request({ method: "GET", path: "/v1/models", options: request });
    },
    file(
      modelId: string,
      fileName: string,
      fileOptions: { range?: string; ifNoneMatch?: string } = {},
      request: RequestOptions = {},
    ): Promise<Response> {
      const headers: Record<string, string> = {};
      if (fileOptions.range) headers.range = fileOptions.range;
      if (fileOptions.ifNoneMatch) headers["if-none-match"] = fileOptions.ifNoneMatch;
      return transport.requestRaw({
        method: "GET",
        path: `/v1/models/${encodeURIComponent(modelId)}/files/${encodeURIComponent(fileName)}`,
        options: withHeaders(request, headers),
      });
    },
  };

  const recordings = {
    async create(
      input: CreateRecordingInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecording> {
      const body = createRecordingInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/recordings",
        body,
        idempotent: true,
        options: request,
      });
    },
    list(
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<RecordingPage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/recordings${query}`,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<Recording> {
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    delete(id: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "DELETE",
        path: `/v1/recordings/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    transcript(
      id: string,
      transcriptOptions: { includeEcho?: boolean } = {},
      request: RequestOptions = {},
    ): Promise<RecordingTranscript> {
      const query = queryString({ include_echo: transcriptOptions.includeEcho });
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}/transcript${query}`,
        options: request,
      });
    },
    revisions(
      id: string,
      revisionOptions: { streamId?: number; channelIndex?: number; includeEcho?: boolean } = {},
      request: RequestOptions = {},
    ): Promise<TranscriptRevisions> {
      const query = queryString({
        stream_id: revisionOptions.streamId,
        channel_index: revisionOptions.channelIndex,
        include_echo: revisionOptions.includeEcho,
      });
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}/transcript/revisions${query}`,
        options: request,
      });
    },
    audio(
      id: string,
      audioOptions: RecordingAudioOptions = {},
      request: RequestOptions = {},
    ): Promise<Response> {
      const query = queryString({
        stream_id: audioOptions.streamId,
        channel_index: audioOptions.channelIndex,
      });
      const additions: Record<string, string> = {};
      if (audioOptions.range) additions.range = audioOptions.range;
      return transport.requestRaw({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}/audio${query}`,
        options: withHeaders(request, additions),
      });
    },
    events(
      id: string,
      eventOptions: { after?: number; limit?: number } = {},
      request: RequestOptions = {},
    ): Promise<RecordingEvents> {
      const query = queryString({
        after: eventOptions.after,
        limit: eventOptions.limit,
      });
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(id)}/events${query}`,
        options: request,
      });
    },
    async retranscribe(
      id: string,
      input: { policy?: TranscribePolicy } = {},
      request: RequestOptions = {},
    ): Promise<JobIds> {
      const body = retranscribeInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/recordings/${encodeURIComponent(id)}/transcriptions`,
        body,
        idempotent: true,
        options: request,
      });
    },
    async finalize(
      id: string,
      input: { checksum_sha256?: string } = {},
      request: RequestOptions = {},
    ): Promise<JobIds> {
      const body = finalizeRecordingInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/recordings/${encodeURIComponent(id)}/finalize`,
        body,
        options: request,
      });
    },
    uploadChunk(
      id: string,
      chunk: BinaryBody,
      request: RequestOptions = {},
    ): Promise<ChunkAck> {
      return transport.request({
        method: "POST",
        path: `/v1/recordings/${encodeURIComponent(id)}/chunks`,
        rawBody: chunk as BodyInit,
        contentType: "application/octet-stream",
        options: request,
      });
    },
  };

  const grants = {
    async createRecordingGrant(
      recordingId: string,
      input: CreateRecordingGrantInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecordingGrant> {
      const body = createGrantInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/recordings/${encodeURIComponent(recordingId)}/grants`,
        body,
        idempotent: true,
        options: request,
      });
    },
    revokeGrant(grantId: string, request: RequestOptions = {}): Promise<RevokedGrant> {
      return transport.request({
        method: "DELETE",
        path: `/v1/grants/${encodeURIComponent(grantId)}`,
        options: request,
      });
    },
    async createLiveTicket(
      input: CreateLiveTicketInput,
      request: RequestOptions = {},
    ): Promise<CreatedLiveTicket> {
      const body = createLiveTicketInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/live-tickets",
        body,
        idempotent: true,
        options: request,
      });
    },
  };

  const tts = {
    async stream(input: TtsStreamInput, request: RequestOptions = {}): Promise<Response> {
      const body = ttsStreamInput.parse(input);
      return transport.requestRaw({
        method: "POST",
        path: "/v1/tts/stream",
        body,
        options: request,
      });
    },
    cancel(requestId: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "POST",
        path: `/v1/tts/stream/${encodeURIComponent(requestId)}/cancel`,
        options: request,
      });
    },
    async createRequest(
      input: CreateTtsResourceInput = {},
      request: RequestOptions = {},
    ): Promise<CreatedTtsResource> {
      const body = createTtsResourceInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/tts/requests",
        body,
        idempotent: true,
        options: request,
      });
    },
    async createGrant(
      requestId: string,
      input: CreateRecordingGrantInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecordingGrant> {
      const body = createGrantInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/tts/requests/${encodeURIComponent(requestId)}/grants`,
        body,
        idempotent: true,
        options: request,
      });
    },
    async streamExisting(
      requestId: string,
      input: TtsStreamInput,
      request: RequestOptions = {},
    ): Promise<Response> {
      const body = ttsStreamInput.parse(input);
      return transport.requestRaw({
        method: "POST",
        path: `/v1/tts/requests/${encodeURIComponent(requestId)}/stream`,
        body,
        options: request,
      });
    },
  };

  const sessions = {
    async create(
      input: CreateSessionInput = {},
      request: RequestOptions = {},
    ): Promise<CreatedSession> {
      const body = createSessionInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/sessions",
        body,
        idempotent: true,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<Session> {
      return transport.request({
        method: "GET",
        path: `/v1/sessions/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    transcript(
      id: string,
      transcriptOptions: { includeEcho?: boolean } = {},
      request: RequestOptions = {},
    ): Promise<SessionTranscript> {
      const query = queryString({ include_echo: transcriptOptions.includeEcho });
      return transport.request({
        method: "GET",
        path: `/v1/sessions/${encodeURIComponent(id)}/transcript${query}`,
        options: request,
      });
    },
  };

  const speakers = {
    async create(
      input: CreateSpeakerInput,
      request: RequestOptions = {},
    ): Promise<CreatedSpeaker> {
      const body = createSpeakerInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/speakers",
        body,
        idempotent: true,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<Speaker> {
      return transport.request({
        method: "GET",
        path: `/v1/speakers/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    delete(id: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "DELETE",
        path: `/v1/speakers/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    addSample(
      speakerId: string,
      body: BinaryBody,
      sampleOptions: { destination?: string; contentType?: string } = {},
      request: RequestOptions = {},
    ): Promise<AddedSpeakerSample> {
      const query = queryString({ destination: sampleOptions.destination });
      return transport.request({
        method: "POST",
        path: `/v1/speakers/${encodeURIComponent(speakerId)}/samples${query}`,
        rawBody: body as BodyInit,
        contentType: sampleOptions.contentType ?? "audio/wav",
        options: request,
      });
    },
    deleteSample(
      speakerId: string,
      sampleId: string,
      request: RequestOptions = {},
    ): Promise<void> {
      return transport.request({
        method: "DELETE",
        path: `/v1/speakers/${encodeURIComponent(speakerId)}/samples/${encodeURIComponent(sampleId)}`,
        options: request,
      });
    },
    async createGrant(
      speakerId: string,
      input: CreateRecordingGrantInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecordingGrant> {
      const body = createGrantInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/speakers/${encodeURIComponent(speakerId)}/grants`,
        body,
        idempotent: true,
        options: request,
      });
    },
  };

  const conversations = {
    async create(
      input: CreateConversationInput = {},
      request: RequestOptions = {},
    ): Promise<CreatedConversation> {
      const body = createConversationInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/conversations",
        body,
        idempotent: true,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<Conversation> {
      return transport.request({
        method: "GET",
        path: `/v1/conversations/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    stop(id: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "POST",
        path: `/v1/conversations/${encodeURIComponent(id)}/stop`,
        idempotent: true,
        options: request,
      });
    },
    async createTurn(
      id: string,
      text: string,
      request: RequestOptions = {},
    ): Promise<CreatedTurn> {
      const body = createTurnInput.parse({ text });
      return transport.request({
        method: "POST",
        path: `/v1/conversations/${encodeURIComponent(id)}/turns`,
        body,
        idempotent: true,
        options: request,
      });
    },
    turnAudio(
      conversationId: string,
      turnId: string,
      request: RequestOptions = {},
    ): Promise<Response> {
      return transport.requestRaw({
        method: "POST",
        path: `/v1/conversations/${encodeURIComponent(conversationId)}/turns/${encodeURIComponent(turnId)}/audio`,
        options: request,
      });
    },
    async createGrant(
      conversationId: string,
      input: CreateRecordingGrantInput,
      request: RequestOptions = {},
    ): Promise<CreatedRecordingGrant> {
      const body = createGrantInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/conversations/${encodeURIComponent(conversationId)}/grants`,
        body,
        idempotent: true,
        options: request,
      });
    },
  };

  const apps = {
    list(
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<ManagedAppPage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/apps${query}`,
        options: request,
      });
    },
    async create(
      input: CreateManagedAppInput,
      request: RequestOptions = {},
    ): Promise<ManagedApp> {
      const body = createManagedAppInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/apps",
        body,
        idempotent: true,
        options: request,
      });
    },
    get(id: string, request: RequestOptions = {}): Promise<ManagedApp> {
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    async update(
      id: string,
      input: UpdateManagedAppInput,
      request: RequestOptions = {},
    ): Promise<ManagedApp> {
      const body = updateManagedAppInput.parse(input);
      return transport.request({
        method: "PATCH",
        path: `/v1/apps/${encodeURIComponent(id)}`,
        body,
        options: request,
      });
    },
    async delete(
      id: string,
      input: DeleteManagedAppInput,
      request: RequestOptions = {},
    ): Promise<DeletedManagedApp> {
      const body = deleteManagedAppInput.parse(input);
      return transport.request({
        method: "DELETE",
        path: `/v1/apps/${encodeURIComponent(id)}`,
        body,
        options: request,
      });
    },
    deletionImpact(id: string, request: RequestOptions = {}): Promise<AppDeletionImpact> {
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(id)}/deletion-impact`,
        options: request,
      });
    },
    listKeys(
      appId: string,
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<ManagedApiKeyPage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(appId)}/keys${query}`,
        options: request,
      });
    },
    getKey(
      appId: string,
      keyId: string,
      request: RequestOptions = {},
    ): Promise<ManagedApiKeyInfo> {
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(appId)}/keys/${encodeURIComponent(keyId)}`,
        options: request,
      });
    },
    async createKey(
      appId: string,
      input: CreateManagedAppKeyInput,
      request: RequestOptions = {},
    ): Promise<CreatedManagedKey> {
      const body = createManagedAppKeyInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/apps/${encodeURIComponent(appId)}/keys`,
        body,
        idempotent: true,
        options: request,
      });
    },
    async rotateKey(
      appId: string,
      keyId: string,
      input: RotateManagedKeyInput = {},
      request: RequestOptions = {},
    ): Promise<CreatedManagedKey> {
      const body = rotateManagedKeyInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/apps/${encodeURIComponent(appId)}/keys/${encodeURIComponent(keyId)}/rotate`,
        body,
        options: request,
      });
    },
    revokeKey(
      appId: string,
      keyId: string,
      request: RequestOptions = {},
    ): Promise<RevokedManagedKey> {
      return transport.request({
        method: "DELETE",
        path: `/v1/apps/${encodeURIComponent(appId)}/keys/${encodeURIComponent(keyId)}`,
        options: request,
      });
    },
    listOAuthClients(
      appId: string,
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<ManagedOAuthClientPage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(appId)}/oauth-clients${query}`,
        options: request,
      });
    },
    getOAuthClient(
      appId: string,
      clientId: string,
      request: RequestOptions = {},
    ): Promise<ManagedOAuthClientInfo> {
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(appId)}/oauth-clients/${encodeURIComponent(clientId)}`,
        options: request,
      });
    },
    async createOAuthClient(
      appId: string,
      input: CreateManagedOAuthClientInput,
      request: RequestOptions = {},
    ): Promise<CreatedManagedOAuthClient> {
      const body = createManagedOAuthClientInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/apps/${encodeURIComponent(appId)}/oauth-clients`,
        body,
        idempotent: true,
        options: request,
      });
    },
    async rotateOAuthClient(
      appId: string,
      clientId: string,
      input: RotateManagedOAuthClientInput = {},
      request: RequestOptions = {},
    ): Promise<RotatedManagedOAuthClient> {
      const body = rotateManagedOAuthClientInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/apps/${encodeURIComponent(appId)}/oauth-clients/${encodeURIComponent(clientId)}/rotate`,
        body,
        options: request,
      });
    },
    revokeOAuthClient(
      appId: string,
      clientId: string,
      request: RequestOptions = {},
    ): Promise<RevokedManagedOAuthClient> {
      return transport.request({
        method: "DELETE",
        path: `/v1/apps/${encodeURIComponent(appId)}/oauth-clients/${encodeURIComponent(clientId)}`,
        options: request,
      });
    },
    listRegistrationTokens(
      appId: string,
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<RegistrationTokenPage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(appId)}/registration-tokens${query}`,
        options: request,
      });
    },
    getRegistrationToken(
      appId: string,
      tokenId: string,
      request: RequestOptions = {},
    ): Promise<RegistrationTokenInfo> {
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(appId)}/registration-tokens/${encodeURIComponent(tokenId)}`,
        options: request,
      });
    },
    async createRegistrationToken(
      appId: string,
      input: CreateRegistrationTokenInput,
      request: RequestOptions = {},
    ): Promise<CreatedRegistrationToken> {
      const body = createRegistrationTokenInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/apps/${encodeURIComponent(appId)}/registration-tokens`,
        body,
        options: request,
      });
    },
    revokeRegistrationToken(
      appId: string,
      tokenId: string,
      revokeOptions: { revokeClients?: boolean } = {},
      request: RequestOptions = {},
    ): Promise<RevokedRegistrationToken> {
      const query = revokeOptions.revokeClients ? "?revoke_clients=true" : "";
      return transport.request({
        method: "DELETE",
        path: `/v1/apps/${encodeURIComponent(appId)}/registration-tokens/${encodeURIComponent(tokenId)}${query}`,
        options: request,
      });
    },
    async approveClientMetadataDocument(
      appId: string,
      input: ApproveMetadataDocumentInput,
      request: RequestOptions = {},
    ): Promise<ManagedOAuthClientInfo> {
      const body = approveMetadataDocumentInput.parse(input);
      return transport.request({
        method: "POST",
        path: `/v1/apps/${encodeURIComponent(appId)}/oauth-client-metadata`,
        body,
        options: request,
      });
    },
    destinations(
      appId: string,
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<AllowedNamePage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(appId)}/destinations${query}`,
        options: request,
      });
    },
    speakerSources(
      appId: string,
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<AllowedNamePage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/apps/${encodeURIComponent(appId)}/speaker-sources${query}`,
        options: request,
      });
    },
    async updateLimit(
      appId: string,
      input: UpdateAppLimitInput,
      request: RequestOptions = {},
    ): Promise<LimitUpdated> {
      const body = updateAppLimitInput.parse(input);
      return transport.request({
        method: "PUT",
        path: `/v1/apps/${encodeURIComponent(appId)}/limits`,
        body,
        options: request,
      });
    },
  };

  const limits = {
    get(
      limitOptions: { appId?: string; userRef?: string } = {},
      request: RequestOptions = {},
    ): Promise<LimitsView> {
      const query = queryString({
        app_id: limitOptions.appId,
        user_ref: limitOptions.userRef,
      });
      return transport.request({
        method: "GET",
        path: `/v1/limits${query}`,
        options: request,
      });
    },
  };

  const managementHistory = {
    list(
      listOptions: { limit?: number; cursor?: string } = {},
      request: RequestOptions = {},
    ): Promise<ManagementHistoryPage> {
      const query = queryString({
        limit: listOptions.limit,
        cursor: listOptions.cursor,
      });
      return transport.request({
        method: "GET",
        path: `/v1/management-history${query}`,
        options: request,
      });
    },
  };

  const spend = {
    get(request: RequestOptions = {}): Promise<SpendLimit> {
      return transport.request({
        method: "GET",
        path: "/v1/spend-limit",
        options: request,
      });
    },
    setLimit(
      input: SetSpendLimitInput,
      request: RequestOptions = {},
    ): Promise<SpendLimit> {
      return transport.request({
        method: "PUT",
        path: "/v1/spend-limit",
        body: {
          limit_usd: input.limit_usd ?? null,
          ...(input.reason !== undefined ? { reason: input.reason } : {}),
        },
        options: request,
      });
    },
    removeLimit(request: RequestOptions = {}): Promise<SpendLimit> {
      return transport.request({
        method: "DELETE",
        path: "/v1/spend-limit",
        options: request,
      });
    },
    getAlerts(request: RequestOptions = {}): Promise<BudgetAlerts> {
      return transport.request({
        method: "GET",
        path: "/v1/budget-alerts",
        options: request,
      });
    },
    async setAlerts(
      input: SetBudgetAlertsInput,
      request: RequestOptions = {},
    ): Promise<BudgetAlerts> {
      const body = setBudgetAlertsInput.parse(input);
      return transport.request({
        method: "PUT",
        path: "/v1/budget-alerts",
        body,
        options: request,
      });
    },
    alertHistory(request: RequestOptions = {}): Promise<BudgetAlertHistory> {
      return transport.request({
        method: "GET",
        path: "/v1/budget-alerts/history",
        options: request,
      });
    },
  };

  const webhooks = {
    async create(
      input: { url: string; event_types: WebhookEventType[] },
      request: RequestOptions = {},
    ): Promise<CreatedWebhookEndpoint> {
      const body = createEndpointInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/webhook-endpoints",
        body,
        idempotent: true,
        options: request,
      });
    },
    list(request: RequestOptions = {}): Promise<WebhookEndpoint[]> {
      return transport.request({ method: "GET", path: "/v1/webhook-endpoints", options: request });
    },
    delete(id: string, request: RequestOptions = {}): Promise<void> {
      return transport.request({
        method: "DELETE",
        path: `/v1/webhook-endpoints/${encodeURIComponent(id)}`,
        options: request,
      });
    },
    verify(
      id: string,
      request: RequestOptions = {},
    ): Promise<VerifiedWebhookEndpoint> {
      return transport.request({
        method: "POST",
        path: `/v1/webhook-endpoints/${encodeURIComponent(id)}/verify`,
        idempotent: true,
        options: request,
      });
    },
    rotateSecret(
      id: string,
      request: RequestOptions = {},
    ): Promise<RotateWebhookSecretResult> {
      return transport.request({
        method: "POST",
        path: `/v1/webhook-endpoints/${encodeURIComponent(id)}/rotate-secret`,
        idempotent: true,
        options: request,
      });
    },
    deliveries(endpointId?: string, request: RequestOptions = {}): Promise<WebhookDelivery[]> {
      const query = endpointId ? `?endpoint_id=${encodeURIComponent(endpointId)}` : "";
      return transport.request({ method: "GET", path: `/v1/webhook-deliveries${query}`, options: request });
    },
    redeliver(deliveryId: string, request: RequestOptions = {}): Promise<{ id: string }> {
      return transport.request({
        method: "POST",
        path: `/v1/webhook-deliveries/${encodeURIComponent(deliveryId)}/redeliver`,
        idempotent: true,
        options: request,
      });
    },
  };

  const reporting = {
    usage(filters: UsageQuery = {}, request: RequestOptions = {}): Promise<UsageReport> {
      const query = reportingQueryString(filters);
      return transport.request({
        method: "GET",
        path: `/v1/usage${query}`,
        options: request,
      });
    },
    costs(filters: CostQuery = {}, request: RequestOptions = {}): Promise<CostReport> {
      const query = reportingQueryString(filters);
      return transport.request({
        method: "GET",
        path: `/v1/costs${query}`,
        options: request,
      });
    },
    recordingCost(
      recordingId: string,
      request: RequestOptions = {},
    ): Promise<RecordingCost> {
      return transport.request({
        method: "GET",
        path: `/v1/recordings/${encodeURIComponent(recordingId)}/cost`,
        options: request,
      });
    },
    usageCsv(filters: UsageQuery = {}, request: RequestOptions = {}): Promise<Response> {
      const query = reportingQueryString(filters, "csv");
      return transport.requestRaw({
        method: "GET",
        path: `/v1/usage${query}`,
        options: request,
      });
    },
    costsCsv(filters: CostQuery = {}, request: RequestOptions = {}): Promise<Response> {
      const query = reportingQueryString(filters, "csv");
      return transport.requestRaw({
        method: "GET",
        path: `/v1/costs${query}`,
        options: request,
      });
    },
  };

  const contacts = {
    list(request: RequestOptions = {}): Promise<EmailContactList> {
      return transport.request({ method: "GET", path: "/v1/contacts", options: request });
    },
    async create(
      input: CreateEmailContactInput,
      request: RequestOptions = {},
    ): Promise<EmailContactInfo> {
      const body = createEmailContactInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/contacts",
        body,
        options: request,
      });
    },
    delete(contactId: string, request: RequestOptions = {}): Promise<{ deleted: boolean }> {
      return transport.request({
        method: "DELETE",
        path: `/v1/contacts/${encodeURIComponent(contactId)}`,
        options: request,
      });
    },
    resendVerification(contactId: string, request: RequestOptions = {}): Promise<EmailAccepted> {
      return transport.request({
        method: "POST",
        path: `/v1/contacts/${encodeURIComponent(contactId)}/verify`,
        options: request,
      });
    },
    getPreferences(
      contactId: string,
      request: RequestOptions = {},
    ): Promise<ContactMessagePreferences> {
      return transport.request({
        method: "GET",
        path: `/v1/contacts/${encodeURIComponent(contactId)}/preferences`,
        options: request,
      });
    },
    async updatePreferences(
      contactId: string,
      input: UpdateContactMessagePreferencesInput,
      request: RequestOptions = {},
    ): Promise<ContactMessagePreferences> {
      const body = updateContactPreferencesInput.parse(input);
      return transport.request({
        method: "PUT",
        path: `/v1/contacts/${encodeURIComponent(contactId)}/preferences`,
        body,
        options: request,
      });
    },
  };

  const signup = {
    options(request: RequestOptions = {}): Promise<SignupOptions> {
      return transport.request({ method: "GET", path: "/v1/signup", options: request });
    },
    async start(input: CreateSignupInput, request: RequestOptions = {}): Promise<SignupAccepted> {
      const body = createSignupInput.parse(input);
      return transport.request({ method: "POST", path: "/v1/signup", body, options: request });
    },
    async recover(input: RecoverSignupInput, request: RequestOptions = {}): Promise<SignupAccepted> {
      const body = recoverSignupInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/signup/recover",
        body,
        options: request,
      });
    },
  };

  const email = {
    async sendMessage(
      input: PanelEmailMessageInput,
      request: RequestOptions = {},
    ): Promise<EmailAccepted> {
      const body = panelEmailMessageInput.parse(input);
      return transport.request({
        method: "POST",
        path: "/v1/email/messages",
        body,
        options: request,
      });
    },
    confirmVerification(
      token: string,
      request: RequestOptions = {},
    ): Promise<EmailVerificationConfirmed> {
      const body = confirmEmailVerificationInput.parse({ token });
      return transport.request({
        method: "POST",
        path: "/v1/email/verifications/confirm",
        body,
        options: request,
      });
    },
    unsubscribe(token: string, request: RequestOptions = {}): Promise<EmailUnsubscribed> {
      const body = unsubscribeEmailInput.parse({ token });
      return transport.request({
        method: "POST",
        path: "/v1/email/unsubscribe",
        body,
        options: request,
      });
    },
  };

  function privacyRequest(options: PrivacyRequestOptions): RequestOptions {
    const { userReference, ...request } = options;
    return userReference
      ? withHeaders(request, { "Sap-User-Reference": userReference })
      : request;
  }

  const privacy = {
    async createExport(
      options: PrivacyRequestOptions = {},
    ): Promise<PrivacyJobCreated> {
      const request = privacyRequest(options);
      const created: unknown = await transport.request({
        method: "POST",
        path: "/v1/privacy/exports",
        idempotent: true,
        options: request,
      });
      return privacyJobCreatedSchema.parse(created);
    },
    async createDeletion(
      options: PrivacyRequestOptions = {},
    ): Promise<PrivacyJobCreated> {
      const request = privacyRequest(options);
      const created: unknown = await transport.request({
        method: "POST",
        path: "/v1/privacy/deletions",
        idempotent: true,
        options: request,
      });
      return privacyJobCreatedSchema.parse(created);
    },
    async getJob(
      id: string,
      options: PrivacyRequestOptions = {},
    ): Promise<PrivacyJobInfo> {
      const request = privacyRequest(options);
      const job: unknown = await transport.request({
        method: "GET",
        path: `/v1/privacy/jobs/${encodeURIComponent(id)}`,
        options: request,
      });
      return privacyJobInfoSchema.parse(job);
    },
    async retryJob(
      id: string,
      options: PrivacyRequestOptions = {},
    ): Promise<PrivacyJobInfo> {
      const request = privacyRequest(options);
      const job: unknown = await transport.request({
        method: "POST",
        path: `/v1/privacy/jobs/${encodeURIComponent(id)}/retry`,
        options: request,
      });
      return privacyJobInfoSchema.parse(job);
    },
    downloadExport(
      id: string,
      options: PrivacyRequestOptions = {},
    ): Promise<Response> {
      const request = privacyRequest(options);
      return transport.requestRaw({
        method: "GET",
        path: `/v1/privacy/exports/${encodeURIComponent(id)}/download`,
        options: request,
      });
    },
    downloadAudio(
      token: string,
      request: RequestOptions = {},
    ): Promise<Response> {
      return transport.requestRaw({
        method: "GET",
        path: `/v1/privacy/audio/${encodeURIComponent(token)}`,
        options: request,
      });
    },
  };

  async function request<T>(
    method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    requestOptions: RequestOptions & { body?: unknown; idempotent?: boolean } = {},
  ): Promise<T> {
    const { body, idempotent, ...rest } = requestOptions;
    return transport.request({
      method,
      path,
      body,
      idempotent,
      options: rest,
    });
  }

  async function requestRaw(
    method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    requestOptions: RequestOptions & { body?: unknown } = {},
  ): Promise<Response> {
    const { body, ...rest } = requestOptions;
    return transport.requestRaw({
      method,
      path,
      body,
      options: rest,
    });
  }

  return {
    jobs,
    audit,
    audio,
    models,
    recordings,
    grants,
    tts,
    sessions,
    speakers,
    conversations,
    spend,
    webhooks,
    apps,
    limits,
    managementHistory,
    reporting,
    contacts,
    email,
    privacy,
    signup,
    request,
    requestRaw,
  };
}
