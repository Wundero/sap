export type JobStatus = "queued" | "running" | "succeeded" | "failed";

export type KeytermEntry = string | { keys: string[] };

export interface FindReplaceEntry {
  key: string;
  value: string;
  replace?: boolean;
  keys?: string[] | null;
}

export interface KeytermMatch {
  key: string;
  value: string;
  start_index: number;
  end_index: number;
  confidence: number;
  replaced: boolean;
}

export interface ChannelSpeakers {
  min_speakers?: number | null;
  max_speakers?: number | null;
  speaker_ids?: string[] | null;
  speaker_match_threshold?: number | null;
  speaker_labels?: Record<string, string> | null;
  replace_labels_in_transcript?: boolean | null;
}

export interface TranscribePolicy {
  language?: string | null;
  /** Known ISO 639-1/BCP 47 codes limiting automatic detection when `language` is absent. */
  expected_languages?: string[] | null;
  min_speakers?: number | null;
  max_speakers?: number | null;
  stream_id?: number | null;
  channel_index?: number | null;
  speaker_ids?: string[];
  speaker_match_threshold?: number | null;
  speaker_labels?: Record<string, string> | null;
  replace_labels_in_transcript?: boolean;
  channel_speakers?: ChannelSpeakers[] | null;
  draft_hints?: boolean;
  /** Up to 128 entries, 128 characters per spelling, 2048 characters total. */
  keyterms?: KeytermEntry[] | null;
  /** Short scene-setting description, up to 512 characters. */
  prompt?: string | null;
  /** Agreement review threshold override in [0, 1]. */
  qa_flag_threshold?: number | null;
  /**
   * Find/replace rules applied to final transcript text: up to 128 rules, 128
   * characters per key or alternate spelling, 512 per value, 2048 total.
   */
  find_replace?: FindReplaceEntry[] | null;
  /** Premade mode name: "pharmaceutical" or "legal". */
  mode?: string | null;
  /** Remove standalone filler words from final transcript text. Defaults to false. */
  filter_filler_words?: boolean;
  [key: string]: unknown;
}

export type BinaryBody = Uint8Array | ArrayBuffer | Blob;

export interface CreateJobInput {
  audio_id: string;
  policy?: TranscribePolicy;
  queue?: string;
  priority?: number;
}

export interface CreatedJob {
  id: string;
  queue: string;
  priority: number;
}

export interface Job {
  id: string;
  audio_id: string;
  status: JobStatus;
  result: unknown;
  error: string | null;
}

export interface RollingCorrectionConfig {
  enabled: boolean;
  mode?: "window_lifetime" | "turn_count";
  window_lifetime_seconds?: number | null;
  turn_count?: number | null;
}

export interface TrackRef {
  stream_id: number;
  channel_index: number;
}

export interface TrackRelationship {
  /** Track that may pick up the other person's speaker echo. */
  local: TrackRef;
  /** Track providing the clean remote voice. */
  remote: TrackRef;
}

export interface CreateSessionInput {
  destination?: string;
  draft_mode?: "server" | "client";
  media_type?: string;
  policy?: TranscribePolicy;
  rolling_correction?: RollingCorrectionConfig | null;
  track_relationships?: TrackRelationship[];
}

export interface CreatedSession {
  id: string;
  recording_id: string;
  stream_url: string;
  session_stream_url: string;
  track_relationships: TrackRelationship[];
}

export type ComplianceLevel = "local" | "private" | "baa" | "open";

export interface CompliancePolicy {
  level: ComplianceLevel;
  zero_retention: boolean;
  allow_foreign_residency: boolean;
  overridden: boolean;
  reason?: string;
}

export type CompliancePolicyInput =
  | ComplianceLevel
  | {
      level?: ComplianceLevel;
      zero_retention?: boolean;
      allow_foreign_residency?: boolean;
      reason?: string;
    };

export interface Session {
  id: string;
  destination: string;
  draft_mode: string;
  status: string;
  final_job_id: string | null;
  policy?: {
    compliance?: CompliancePolicy;
    [key: string]: unknown;
  };
  rolling_correction?: RollingCorrectionConfig | null;
  track_relationships?: TrackRelationship[];
}

export interface CreateSpeakerInput {
  external_id: string;
  display_name?: string | null;
  candidate_names?: string[] | null;
  grant?: CreateRecordingGrantInput | null;
}

export interface CreatedSpeaker {
  id: string;
  external_id: string;
  candidate_names: string[];
  grant?: CreatedRecordingGrant;
}

export interface SpeakerSample {
  id: string;
  audio_id: string;
  media_type: string;
  size_bytes: number;
}

export interface AddedSpeakerSample {
  id: string;
  audio_id: string;
}

export interface Speaker {
  id: string;
  external_id: string;
  display_name: string | null;
  candidate_names: string[];
  samples: SpeakerSample[];
}

export interface CreateConversationInput {
  destination?: string;
  media_type?: string;
  policy?: TranscribePolicy;
  rolling_correction?: RollingCorrectionConfig | null;
  voice?: string;
  language?: string;
  wake_phrases?: string[];
  end_of_thought_silence_ms?: number;
  wake_phrase_tolerance?: number;
  wake_backend?: string;
  grant?: CreateRecordingGrantInput | null;
}

export interface CreatedConversation {
  id: string;
  session_id: string;
  stream_url: string;
  session_stream_url: string;
  stop_url: string;
  grant?: CreatedRecordingGrant;
}

export type ModelPurpose = "asr" | "diarization" | "embedding" | "alignment";
export type ModelStatus = "succeeded" | "failed" | "skipped";

export interface ModelProvenance {
  model: string;
  version: string;
  purpose: ModelPurpose;
  status: ModelStatus;
  error: string | null;
  manifest_id: string | null;
}

export interface TranscriptSpeaker {
  id: string;
  external_id: string | null;
  name: string | null;
}

export interface TranscriptWord {
  start_ms: number;
  end_ms: number;
  text: string;
  confidence: number | null;
  estimated: boolean;
}

export interface TranscriptContestedSpan {
  start_word: number;
  end_word: number;
  start_ms: number;
  end_ms: number;
  text: string;
  margin: number;
}

export interface TranscriptEchoInfo {
  /** Human-readable reason shown during review. */
  reason: string;
  delay_ms: number;
  level_db: number;
  residual_ratio: number;
  text_similarity: number;
}

export type LanguageSource = "detected" | "inherited" | "caller";

export type FlagReason =
  | "low_agreement"
  | "low_word_confidence"
  | "uncertain_language"
  | "repetition"
  | "implausible_text_length"
  | "unknown_word_confidence"
  | "truncated_output"
  | "uncertain_speech_detection"
  | "prompt_echo"
  | "subtitle_credit";

export interface TranscriptUtterance {
  id: string;
  start_ms: number;
  end_ms: number;
  text: string;
  speaker: TranscriptSpeaker | null;
  words: TranscriptWord[];
  agreement_score: number | null;
  confidence_score: number | null;
  flagged_for_review: boolean;
  flag_reasons: FlagReason[];
  contested_spans: TranscriptContestedSpan[];
  keyterms?: KeytermMatch[];
  /** Present when post-processing marked this utterance as remote microphone echo. */
  echo?: TranscriptEchoInfo | null;
  language?: string | null;
  language_confidence?: number | null;
  language_source?: LanguageSource | null;
}

export interface TranscriptSpeechDisagreement {
  start_ms: number;
  end_ms: number;
}

export interface InventedTextRemovals {
  prompt_echo?: number;
  subtitle_credit?: number;
}

export interface LanguageEvidence {
  allowed_mass: number | null;
  fallback_used: boolean;
  low_score: boolean;
}

export interface Transcript {
  invented_text_removed?: InventedTextRemovals;
  status: "provisional" | "final" | "superseded";
  language: string | null;
  language_evidence?: LanguageEvidence | null;
  languages?: string[];
  utterances: TranscriptUtterance[];
  model_provenance: ModelProvenance[];
  skipped_audio_ms?: number;
  speech_disagreements?: TranscriptSpeechDisagreement[];
  second_check_model_ms?: number | null;
  warnings?: string[];
}

export interface RecordingPart {
  stream_id: number | null;
  channel_index: number | null;
  status: string;
  audio_id?: string | null;
  job_id?: string | null;
  job_status?: string | null;
  acked_chunks?: number;
  next_sequence?: number;
  bytes_acked?: number;
  revision?: number;
  transcript?: Transcript | null;
}

export interface Recording {
  id: string;
  source: string;
  title: string | null;
  status: string;
  created_at: string;
  session_id?: string;
  destination?: string;
  media_type?: string;
  policy?: TranscribePolicy;
  track_relationships?: TrackRelationship[];
  draft_mode?: string;
  expected_size_bytes?: number | null;
  checksum_sha256?: string | null;
  uploaded_bytes?: number;
  parts: RecordingPart[];
  provisional?: Transcript | null;
  drafts?: unknown[];
  event_cursor: number | null;
  stream_url?: string;
  events_url?: string;
  chunk_url?: string;
  finalize_url?: string;
}

export interface CreateRecordingInput {
  source: "live" | "upload";
  title?: string | null;
  destination?: string;
  media_type?: string;
  policy?: TranscribePolicy;
  rolling_correction?: RollingCorrectionConfig | null;
  draft_mode?: "server" | "client";
  expected_size_bytes?: number | null;
  checksum_sha256?: string | null;
  track_relationships?: TrackRelationship[];
  grant?: CreateRecordingGrantInput | null;
}

export interface CreatedRecording extends Recording {
  grant?: CreatedRecordingGrant;
}

export interface TranscriptRevision {
  stream_id: number;
  channel_index: number;
  revision: number;
  status: "final" | "superseded";
  transcript: Transcript;
  created_at: string;
}

export interface TranscriptRevisions {
  revisions: TranscriptRevision[];
}

export interface RecordingEvent {
  id: number;
  type: string;
  data: unknown;
}

export interface RecordingEvents {
  event_cursor: number;
  events: RecordingEvent[];
}

export interface RecordingAudioOptions {
  streamId?: number;
  channelIndex?: number;
  range?: string;
}

export interface SessionTranscriptEntry {
  stream_id: number | null;
  channel_index: number | null;
  transcript: Transcript;
}

export interface SessionTranscript {
  session_id: string;
  status: "open" | "closed";
  final_job_id: string | null;
  transcript: Transcript | null;
  transcripts: SessionTranscriptEntry[];
  provisional: Transcript | null;
  provisional_transcripts?: SessionTranscriptEntry[];
}

export interface RecordingPage {
  items: Recording[];
  next_cursor: string | null;
}

export interface RecordingTranscript {
  recording_id: string;
  status: string;
  parts: RecordingPart[];
  provisional: Transcript | null;
  drafts: unknown[];
}

export interface Conversation {
  id: string;
  session_id: string;
  state: string;
  config: Record<string, unknown>;
}

export interface CreatedTurn {
  turn_id: string;
  reply: string;
  audio_url: string;
}

export type SpendResetUnit = "day" | "week" | "month";

export interface SpendPeriodInfo {
  length: number;
  unit: SpendResetUnit;
  start_date: string;
  period_start: string;
  next_reset_at: string;
}

export interface PendingSpendPeriodInfo {
  length: number;
  unit: SpendResetUnit;
  start_date: string;
  effective_at: string;
}

export interface SpendLimit {
  tenant_id: string;
  admin_limit_usd: string | null;
  tenant_limit_usd: string | null;
  effective_limit_usd: string | null;
  current_spend_usd: string;
  reserved_spend_usd: string;
  period: SpendPeriodInfo;
  pending_period: PendingSpendPeriodInfo | null;
  updated_at: string;
}

export interface SetSpendLimitInput {
  limit_usd?: string | null;
  reason?: string | null;
}

export interface BudgetAlertAmount {
  amount_usd: string;
  active: boolean;
}

export interface BudgetAlerts {
  tenant_id: string;
  admin_limit_usd: string | null;
  tenant_limit_usd: string | null;
  effective_limit_usd: string | null;
  current_spend_usd: string;
  reserved_spend_usd: string;
  period: SpendPeriodInfo;
  alerts: BudgetAlertAmount[];
  updated_at: string;
}

export interface SetBudgetAlertsInput {
  alert_amounts_usd: string[];
  reason?: string | null;
}

export interface BudgetAlertHistoryItem {
  id: string;
  batch_id: string;
  tenant_id: string;
  kind: "threshold" | "limit_reached";
  threshold_usd: string | null;
  current_spend_usd: string;
  limit_usd: string | null;
  period_start: string;
  triggered_at: string;
}

export interface BudgetAlertHistory {
  items: BudgetAlertHistoryItem[];
}

export const WEBHOOK_EVENT_TYPES = [
  "job.created",
  "job.started",
  "job.succeeded",
  "job.failed",
  "session.closed",
  "transcript.ready",
  "spend.limit.updated",
  "spend.period.updated",
  "spend.alerts.updated",
  "spend.alert.triggered",
] as const;

export type WebhookEventType = (typeof WEBHOOK_EVENT_TYPES)[number];

export interface WebhookEndpoint {
  id: string;
  url: string;
  event_types: WebhookEventType[];
  status: "pending" | "active" | "disabled";
}

export interface CreatedWebhookEndpoint extends WebhookEndpoint {
  secret: string;
}

export interface WebhookDelivery {
  id: string;
  event_id: string;
  event_type: WebhookEventType;
  endpoint_id: string;
  status: "pending" | "succeeded" | "failed";
  attempts: number;
  last_status: number | null;
  last_error: string | null;
}

export interface SapKnownEventMap {
  "job.created": { job_id: string; audio_id: string | null };
  "job.started": { job_id: string };
  "job.succeeded": { job_id: string };
  "job.failed": { job_id: string };
  "session.closed": { session_id: string };
  "transcript.ready": { transcript_id: string; job_id: string };
  "spend.limit.updated": {
    tenant_id: string;
    admin_limit_usd: string | null;
    tenant_limit_usd: string | null;
    effective_limit_usd: string | null;
    next_reset_at: string;
  };
  "spend.period.updated": {
    tenant_id: string;
    period_unit: SpendResetUnit;
    period_length: number;
    period_start: string;
    next_reset_at: string;
    start_new_period_now: boolean;
  };
  "spend.alerts.updated": {
    tenant_id: string;
    effective_limit_usd: string | null;
    current_spend_usd: string;
    next_reset_at: string;
    alerts: BudgetAlertAmount[];
  };
  "spend.alert.triggered": {
    tenant_id: string;
    batch_id: string;
    period_start: string;
    next_reset_at: string;
    current_spend_usd: string;
    effective_limit_usd: string | null;
    thresholds_usd: string[];
    limit_reached: boolean;
  };
}

export type SapKnownEvent = {
  [K in WebhookEventType]: {
    known: true;
    id: string;
    type: K;
    createdAt: string;
    data: SapKnownEventMap[K];
  };
}[WebhookEventType];

export interface SapUnknownEvent {
  known: false;
  id: string;
  type: string;
  createdAt: string;
  data: unknown;
}

export type SapEvent = SapKnownEvent | SapUnknownEvent;

export interface CreateRecordingGrantInput {
  user_ref: string;
  role?: "member" | "viewer";
  scopes?: string[];
  ttl_seconds?: number;
}

export interface CreatedRecordingGrant {
  id: string;
  token: string;
  user_ref: string;
}

export type CreatedGrant = CreatedRecordingGrant;

export interface RevokedGrant {
  revoked: boolean;
}

export type CreateLiveTicketInput =
  | {
      resource_kind: "recording";
      resource_id: string;
      operation: "stream" | "events" | "upload" | "download";
      user_ref?: string | null;
    }
  | {
      resource_kind: "conversation";
      resource_id: string;
      operation: "stream";
      user_ref?: string | null;
    };

export interface CreatedLiveTicket {
  ticket: string;
  url: string;
  operation: string;
  expires_in_seconds: number;
}

export interface TtsStreamInput {
  text: string;
  language?: string;
  voice?: string;
}

export interface CreateTtsResourceInput {
  grant?: CreateRecordingGrantInput | null;
}

export interface CreatedTtsResource {
  id: string;
  grant?: CreatedRecordingGrant;
}

export interface UploadedAudio {
  id: string;
  size_bytes: number;
  recording_id: string;
}

export interface ChunkAck {
  type: "chunk_ack";
  stream_id: number;
  channel_index: number;
  sequence_index: number;
  watermark: number;
  bytes_acked: number;
}

export interface JobIds {
  job_ids: string[];
}

export interface ModelFileDescriptor {
  name: string;
  url: string;
  sha256: string;
  media_type: string;
  size_bytes: number | null;
}

export interface ModelDescriptor {
  id: string;
  name: string;
  version: string;
  languages: string[];
  detects_language: boolean;
  memory_bytes: number | null;
  license: string | null;
  attribution: string | null;
  files: ModelFileDescriptor[];
}

export interface ModelManifest {
  models: ModelDescriptor[];
}

export interface ModelAuditCompliance {
  level: ComplianceLevel;
  zero_retention: boolean;
  allow_foreign_residency: boolean;
  overridden: boolean;
  override_reason_hash: string | null;
}

export interface ModelAuditRecord {
  seq: number;
  id: string;
  event_id: string;
  session_id: string | null;
  job_id: string | null;
  model_id: string;
  model_version: string;
  checksum: string;
  purpose: string;
  compliance: ModelAuditCompliance;
  subject_hash: string | null;
  parameters: Record<string, unknown>;
  prev_hash: string;
  record_hash: string;
  created_at: string;
}

export interface ModelAuditRecordList {
  records: ModelAuditRecord[];
}

export interface AuditRecordQuery {
  sessionId?: string;
  model?: string;
  checksum?: string;
  override?: boolean;
  overrideReason?: string;
  purpose?: string;
  limit?: number;
}

export interface RotateWebhookSecretResult {
  secret: string;
  previous_secret_expires_in: number;
}

export interface VerifiedWebhookEndpoint {
  dns_challenge: {
    name: string;
    value: string;
    required: boolean;
  };
}

export interface CreateManagedAppInput {
  name: string;
}

export interface ManagedApp {
  id: string;
  tenant_id: string;
  name: string;
  principal_id: string;
  version: number;
  created_at: string;
  updated_at: string;
}

export interface ManagedAppPage {
  items: ManagedApp[];
  next_cursor: string | null;
}

export interface UpdateManagedAppInput {
  name: string;
  expected_version: number;
}

export interface DeleteManagedAppInput {
  confirm: string;
}

export interface AppDeletionImpact {
  app_id: string;
  app_name: string;
  audio_objects: number;
  session_chunks: number;
  recordings: number;
  transcripts: number;
  sessions: number;
  jobs: number;
  speakers: number;
  conversations: number;
  tts_requests: number;
  api_keys: number;
  oauth_clients: number;
  destinations: number;
  speaker_sources: number;
  resource_grants: number;
  webhook_endpoints: number;
  quota_policies: number;
}

export interface DeletedManagedApp {
  deleted: boolean;
  impact: AppDeletionImpact;
}

export interface ManagedApiKeyInfo {
  id: string;
  principal_id: string;
  role: string;
  scopes: string[];
  expires_at: string | null;
  revoked_at: string | null;
  created_at: string;
  last_used_at: string | null;
}

export interface ManagedApiKeyPage {
  items: ManagedApiKeyInfo[];
  next_cursor: string | null;
}

export interface CreateManagedAppKeyInput {
  role: "member" | "viewer";
  scopes?: string[];
  expires_at?: string | null;
}

export interface CreatedManagedKey {
  id: string;
  key: string;
}

export interface RotateManagedKeyInput {
  overlap_seconds?: number;
}

export interface RevokedManagedKey {
  revoked: boolean;
}

export interface OAuthJwkInput {
  kid: string;
  alg: string;
  jwk: Record<string, unknown>;
}

export interface OAuthClientKeyInfo {
  id: string;
  kid: string;
  alg: string;
  jwk: Record<string, unknown>;
  expires_at: string | null;
  revoked_at: string | null;
  created_at: string;
}

export interface ManagedOAuthClientInfo {
  id: string;
  tenant_id: string;
  app_id: string;
  name: string;
  client_type: "secret" | "private_key_jwt" | "workload" | "aws_role";
  allowed_scopes: string[];
  allowed_algorithms: string[];
  jwks_url: string | null;
  workload_issuer: string | null;
  workload_audience: string | null;
  workload_subject_patterns: string[];
  aws_role_arn: string | null;
  keys: OAuthClientKeyInfo[];
  registration_source: "management" | "rfc7591" | "metadata_document";
  registration_token_id: string | null;
  metadata_document_url: string | null;
  expires_at: string | null;
  last_used_at: string | null;
  created_at: string;
  revoked_at: string | null;
}

export interface CreateManagedOAuthClientInput {
  name: string;
  client_type: "secret" | "private_key_jwt" | "workload" | "aws_role";
  allowed_scopes?: string[];
  allowed_algorithms?: string[];
  jwks_url?: string | null;
  jwks?: OAuthJwkInput[];
  workload_issuer?: string | null;
  workload_audience?: string | null;
  workload_subject_patterns?: string[];
  aws_role_arn?: string | null;
}

export interface CreatedManagedOAuthClient {
  client: ManagedOAuthClientInfo;
  secret?: string;
}

export interface ManagedOAuthClientPage {
  items: ManagedOAuthClientInfo[];
  next_cursor: string | null;
}

export interface RotateManagedOAuthClientInput {
  overlap_seconds?: number;
  jwk?: OAuthJwkInput | null;
}

export interface RotatedManagedOAuthClient {
  client: ManagedOAuthClientInfo;
  secret?: string;
  key?: OAuthClientKeyInfo | null;
}

export interface RevokedManagedOAuthClient {
  revoked: boolean;
}

export type OAuthClientType = "secret" | "private_key_jwt" | "workload" | "aws_role";

export interface RegistrationTokenInfo {
  id: string;
  app_id: string;
  name: string;
  allowed_scopes: string[];
  allowed_client_types: OAuthClientType[];
  expires_at: string;
  max_uses: number;
  uses_count: number;
  created_at: string;
  last_used_at: string | null;
  revoked_at: string | null;
  expired: boolean;
}

export interface CreateRegistrationTokenInput {
  name?: string;
  allowed_scopes?: string[];
  allowed_client_types: OAuthClientType[];
  expires_at?: string;
  max_uses?: number;
}

export interface CreatedRegistrationToken {
  registration_token: string;
  token: RegistrationTokenInfo;
}

export interface RegistrationTokenPage {
  items: RegistrationTokenInfo[];
  next_cursor: string | null;
}

export interface RevokedRegistrationToken {
  revoked: boolean;
  clients_revoked: number;
}

export interface ApproveMetadataDocumentInput {
  url: string;
  allowed_scopes?: string[] | null;
  allowed_client_types?: OAuthClientType[] | null;
  name?: string | null;
}

export interface AllowedNamePage {
  items: string[];
  next_cursor: string | null;
}

export interface LimitStatus {
  scope_kind: string;
  scope_id: string;
  dimension: string;
  limit_value: number | null;
  used: number;
  reserved: number;
  window_start: string | null;
}

export interface LimitsView {
  tenant: LimitStatus[];
  app?: LimitStatus[];
  user?: LimitStatus[];
}

export interface UpdateAppLimitInput {
  user_ref?: string | null;
  dimension: string;
  limit_value: number;
  expected_limit_value?: number | null;
}

export interface LimitUpdated {
  scope_kind: string;
  scope_id: string;
  dimension: string;
  limit_value: number;
  previous_limit_value: number | null;
}

export interface ManagementEvent {
  id: number;
  actor_principal_id: string | null;
  action: string;
  target_type: string;
  target_id: string;
  details: unknown;
  created_at: string;
}

export interface ManagementHistoryPage {
  items: ManagementEvent[];
  next_cursor: number | null;
}

export type ReportStep = "hour" | "day" | "month";
export type ReportGroup = "time" | "app" | "user" | "recording" | "resource_type";

export interface UsageQuery {
  from?: string;
  to?: string;
  recordedFrom?: string;
  recordedTo?: string;
  appId?: string;
  userId?: string;
  userReference?: string;
  recordingId?: string;
  resourceType?: string;
  operation?: string;
  adjustmentsOnly?: boolean;
  step?: ReportStep;
  groupBy?: ReportGroup[] | string;
  limit?: number;
  cursor?: string;
}

export type CostQuery = UsageQuery;

export interface UsageReportRow {
  bucket_start: string | null;
  app_id: string | null;
  user_id: string | null;
  user_reference: string | null;
  recording_id: string | null;
  resource_type: string | null;
  quantity: number;
  adjustment_quantity: number;
  adjustments_count: number;
  estimated: boolean;
  latest_recorded_at: string | null;
}

export interface UsageReport {
  rows: UsageReportRow[];
  next_cursor: string | null;
  group_by: string[];
  step: string;
  dollars_enabled: boolean;
}

export interface CostReportRow {
  bucket_start: string | null;
  app_id: string | null;
  user_id: string | null;
  user_reference: string | null;
  recording_id: string | null;
  resource_type: string | null;
  quantity: string;
  amount_usd: string;
  adjustments_usd: string;
  adjustments_count: number;
  provisional: boolean;
  unpriced: boolean;
  latest_recorded_at: string | null;
}

export interface CostReport {
  rows: CostReportRow[];
  next_cursor: string | null;
  group_by: string[];
  step: string;
  dollars_enabled: boolean;
}

export type RecordingCostStatus = "provisional" | "final" | "adjusted";

export interface RecordingCostAdjustment {
  occurred_at: string;
  recorded_at: string;
  amount_usd: string;
  reason: string;
  resource_type: string;
}

export interface RecordingCost {
  recording_id: string;
  status: RecordingCostStatus;
  currency: string;
  amount_usd: string;
  original_amount_usd: string;
  adjustment_amount_usd: string;
  unpriced: boolean;
  adjustments: RecordingCostAdjustment[];
  latest_recorded_at: string | null;
}

export type EmailContactPurpose = "billing" | "security" | "general";

export interface EmailContactInfo {
  id: string;
  purpose: EmailContactPurpose;
  address: string;
  verified: boolean;
  verified_at: string | null;
  created_at: string;
  updated_at: string;
}

export interface EmailContactList {
  items: EmailContactInfo[];
}

export interface CreateEmailContactInput {
  purpose: EmailContactPurpose;
  address: string;
}

export interface ContactMessagePreferences {
  contact_id: string;
  address: string;
  budget_alert: boolean;
  credential_created: boolean;
  credential_expiring: boolean;
}

export interface UpdateContactMessagePreferencesInput {
  budget_alert?: boolean;
  credential_created?: boolean;
  credential_expiring?: boolean;
}

export interface EmailAccepted {
  accepted: boolean;
  expires_in_seconds: number | null;
}

export type PanelEmailMessageType =
  | "verify_email"
  | "tenant_invite"
  | "signup_approved"
  | "signup_rejected"
  | "team_invite";

export interface PanelEmailMessageInput {
  message_type: PanelEmailMessageType;
  recipient: string;
  token?: string | null;
}

export type SignupMode = "invite" | "approval" | "open" | "closed";

export interface CreateSignupInput {
  tenant_name: string;
  email: string;
  invite_token?: string | null;
}

export interface RecoverSignupInput {
  email: string;
}

export interface SignupAccepted {
  accepted: boolean;
}

export interface SignupOptions {
  mode: SignupMode;
  invite_required: boolean;
}

export interface SignupCredential {
  tenant_id: string;
  id: string;
  principal_id: string;
  key: string;
  scopes: string[];
}

export interface EmailVerificationConfirmed {
  verified: boolean;
  purpose: "contact" | "signup";
  tenant_id: string | null;
  contact_id: string | null;
  signup_status?: "active" | "pending" | "unavailable" | null;
  credential?: SignupCredential | null;
}

export interface EmailUnsubscribed {
  unsubscribed: boolean;
}

export interface PrivacyJobCreated {
  id: string;
  kind: string;
  status: string;
}

export interface PrivacyJobInfo {
  id: string;
  kind: string;
  status: string;
  attempts: number;
  error: string | null;
  created_at: string;
  updated_at: string;
  completed_at: string | null;
  download_url: string | null;
  result: unknown;
}
