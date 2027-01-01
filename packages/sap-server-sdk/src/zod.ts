/**
 * Generated Zod schemas from openapi/public.json.
 * Run `bun run generate:zod` to regenerate. Do not edit directly.
 */
import { z } from "zod";

export const AddedSpeakerSampleSchema = z.object({
  audio_id: z.uuid(),
  id: z.uuid()
}).loose();

export const AdminKeyRoleSchema = z.enum(["member","viewer"]);

export const AllowedNamePageSchema = z.object({
  items: z.array(z.string()),
  next_cursor: z.string().nullable().optional()
}).loose();

export const AppDeletionImpactSchema = z.object({
  api_keys: z.number().int(),
  app_id: z.uuid(),
  app_name: z.string(),
  audio_objects: z.number().int(),
  conversations: z.number().int(),
  destinations: z.number().int(),
  jobs: z.number().int(),
  oauth_clients: z.number().int(),
  quota_policies: z.number().int(),
  recordings: z.number().int(),
  resource_grants: z.number().int(),
  session_chunks: z.number().int(),
  sessions: z.number().int(),
  speaker_sources: z.number().int(),
  speakers: z.number().int(),
  transcripts: z.number().int(),
  tts_requests: z.number().int(),
  webhook_endpoints: z.number().int()
}).loose();

export const OAuthClientKindSchema = z.enum(["secret","private_key_jwt","workload","aws_role"]);

export const ApproveMetadataDocumentSchema = z.object({
  allowed_client_types: z.array(OAuthClientKindSchema).nullable().optional(),
  allowed_scopes: z.array(z.string()).nullable().optional(),
  name: z.string().nullable().optional(),
  url: z.string()
}).strict();

export const BudgetAlertAmountEventDataSchema = z.object({
  active: z.boolean(),
  amount_usd: z.string().min(1)
}).strict();

export const BudgetAlertAmountInfoSchema = z.object({
  active: z.boolean(),
  amount_usd: z.string()
}).loose();

export const BudgetAlertHistoryItemSchema = z.object({
  batch_id: z.uuid(),
  current_spend_usd: z.string(),
  id: z.uuid(),
  kind: z.string(),
  limit_usd: z.string().nullable(),
  period_start: z.string(),
  tenant_id: z.uuid(),
  threshold_usd: z.string().nullable(),
  triggered_at: z.string()
}).loose();

export const BudgetAlertHistorySchema = z.object({
  items: z.array(BudgetAlertHistoryItemSchema)
}).loose();

export const SpendPeriodInfoSchema = z.object({
  length: z.number().int().min(0),
  next_reset_at: z.string(),
  period_start: z.string(),
  start_date: z.string(),
  unit: z.enum(["day","week","month"])
}).loose();

export const BudgetAlertsInfoSchema = z.object({
  admin_limit_usd: z.string().nullable(),
  alerts: z.array(BudgetAlertAmountInfoSchema),
  current_spend_usd: z.string(),
  effective_limit_usd: z.string().nullable(),
  period: SpendPeriodInfoSchema,
  reserved_spend_usd: z.string(),
  tenant_id: z.uuid(),
  tenant_limit_usd: z.string().nullable(),
  updated_at: z.string()
}).loose();

export const CandidateNamesSchema = z.array(z.string().max(128)).max(128);

export const ChannelSpeakersSchema = z.object({
  max_speakers: z.number().int().min(0).nullable().optional(),
  min_speakers: z.number().int().min(0).nullable().optional(),
  replace_labels_in_transcript: z.boolean().nullable().optional(),
  speaker_ids: z.array(z.string().max(512)).max(100).nullable().optional(),
  speaker_labels: z.record(z.string().max(512), z.string().max(128)).nullable().optional(),
  speaker_match_threshold: z.number().min(0).max(1).nullable().optional()
}).loose();

export const ChunkAckSchema = z.object({
  bytes_acked: z.number().int().min(0),
  channel_index: z.number().int().min(0),
  sequence_index: z.number().int().min(0),
  stream_id: z.number().int().min(0),
  type: z.enum(["chunk_ack"]),
  watermark: z.number().int().min(0)
}).loose();

export const CompliancePolicySchema = z.object({
  allow_foreign_residency: z.boolean(),
  level: z.enum(["local","private","baa","open"]),
  overridden: z.boolean(),
  reason: z.string().optional(),
  zero_retention: z.boolean()
}).loose();

export const CompliancePolicyInputSchema = z.union([z.enum(["local","private","baa","open"]), z.object({
  allow_foreign_residency: z.boolean().optional(),
  level: z.enum(["local","private","baa","open"]).optional(),
  reason: z.string().optional(),
  zero_retention: z.boolean().optional()
}).strict()]);

export const ContactMessagePreferencesSchema = z.object({
  address: z.string(),
  budget_alert: z.boolean(),
  contact_id: z.uuid(),
  credential_created: z.boolean(),
  credential_expiring: z.boolean()
}).loose();

export const ConversationSchema = z.object({
  config: z.record(z.string(), z.unknown()),
  id: z.uuid(),
  session_id: z.uuid(),
  state: z.enum(["active","stopped"])
}).loose();

export const CorrectionRangeSchema = z.object({
  end_ms: z.number().int().min(0),
  start_ms: z.number().int().min(0)
}).loose();

export const CorrectionKindSchema = z.enum(["replace","insert","delete"]);

export const CorrectionSpanSchema = z.object({
  from_ms: z.number().int().min(0),
  from_word_id: z.uuid().nullable().optional(),
  from_word_index: z.number().int().min(0),
  kind: CorrectionKindSchema,
  old_text: z.string().optional(),
  text: z.string(),
  to_ms: z.number().int().min(0),
  to_word_id: z.uuid().nullable().optional(),
  to_word_index: z.number().int().min(0),
  utterance_id: z.uuid()
}).loose();

export const CorrectionEventSchema = z.object({
  session_id: z.uuid(),
  spans: z.array(CorrectionSpanSchema),
  window: CorrectionRangeSchema,
  window_id: z.uuid()
}).loose();

export const CostReportRowSchema = z.object({
  adjustments_count: z.number().int(),
  adjustments_usd: z.string(),
  amount_usd: z.string(),
  app_id: z.uuid().nullable().optional(),
  bucket_start: z.string().nullable().optional(),
  latest_recorded_at: z.string().nullable().optional(),
  provisional: z.boolean(),
  quantity: z.string(),
  recording_id: z.uuid().nullable().optional(),
  resource_type: z.string().nullable().optional(),
  unpriced: z.boolean(),
  user_id: z.uuid().nullable().optional(),
  user_reference: z.string().nullable().optional()
}).loose();

export const CostReportResponseSchema = z.object({
  dollars_enabled: z.boolean(),
  group_by: z.array(z.string()),
  next_cursor: z.string().nullable().optional(),
  rows: z.array(CostReportRowSchema),
  step: z.string()
}).loose();

export const CreateAppKeySchema = z.object({
  expires_at: z.string().nullable().optional(),
  role: AdminKeyRoleSchema,
  scopes: z.array(z.string()).optional()
}).strict();

export const NewGrantSchema = z.object({
  role: z.enum(["member","viewer"]).optional(),
  scopes: z.array(z.string()).optional(),
  ttl_seconds: z.number().int().optional(),
  user_ref: z.string().min(1).max(512)
}).strict();

export const RollingCorrectionModeSchema = z.enum(["window_lifetime","turn_count"]);

export const RollingCorrectionConfigSchema = z.object({
  enabled: z.boolean(),
  mode: RollingCorrectionModeSchema.optional(),
  turn_count: z.number().int().min(5).max(50).nullable().optional(),
  window_lifetime_seconds: z.number().int().min(15).max(900).nullable().optional()
}).strict();

export const FindReplaceEntrySchema = z.object({
  key: z.string().max(128),
  keys: z.array(z.string().max(128)).max(128).nullable().optional(),
  replace: z.boolean().optional(),
  value: z.string().max(512)
}).strict();

export const KeytermEntrySchema = z.union([z.string().max(128), z.object({
  keys: z.array(z.string().max(128)).min(1).max(128)
}).strict()]);

export const SpeakerSourceSelectionSchema = z.object({
  name: z.string(),
  user_ids: z.array(z.string()).optional()
}).loose();

export const TranscribePolicySchema = z.object({
  align_words: z.boolean().optional(),
  channel_index: z.number().int().min(0).max(65535).nullable().optional(),
  channel_speakers: z.array(ChannelSpeakersSchema).max(64).nullable().optional(),
  compliance: CompliancePolicyInputSchema.optional(),
  draft_hints: z.boolean().optional(),
  expected_languages: z.array(z.string().max(32)).min(1).max(100).nullable().optional(),
  filter_filler_words: z.boolean().optional(),
  find_replace: z.array(FindReplaceEntrySchema).max(128).nullable().optional(),
  keyterms: z.array(KeytermEntrySchema).max(128).nullable().optional(),
  language: z.string().nullable().optional(),
  max_speakers: z.number().int().min(0).nullable().optional(),
  min_speakers: z.number().int().min(0).nullable().optional(),
  mode: z.string().nullable().optional(),
  prompt: z.string().max(512).nullable().optional(),
  qa_flag_threshold: z.number().min(0).max(1).nullable().optional(),
  replace_labels_in_transcript: z.boolean().optional(),
  speaker_ids: z.array(z.string().max(512)).max(100).optional(),
  speaker_labels: z.record(z.string().max(512), z.string().max(128)).nullable().optional(),
  speaker_match_threshold: z.number().min(0).max(1).nullable().optional(),
  speaker_source: SpeakerSourceSelectionSchema.optional(),
  stream_id: z.number().int().min(0).max(65535).nullable().optional()
}).loose();

export const CreateConversationSchema = z.object({
  destination: z.string().optional(),
  end_of_thought_silence_ms: z.number().int().min(0).optional(),
  grant: NewGrantSchema.nullable().optional(),
  language: z.string().optional(),
  media_type: z.string().optional(),
  policy: TranscribePolicySchema.optional(),
  rolling_correction: RollingCorrectionConfigSchema.nullable().optional(),
  voice: z.string().optional(),
  wake_backend: z.string().optional(),
  wake_phrase_tolerance: z.number().optional(),
  wake_phrases: z.array(z.string()).optional()
}).strict();

export const CreateEmailContactRequestSchema = z.object({
  address: z.string(),
  purpose: z.string()
}).strict();

export const CreateJobSchema = z.object({
  audio_id: z.uuid(),
  policy: TranscribePolicySchema.optional(),
  priority: z.number().int().optional(),
  queue: z.string().optional()
}).strict();

export const CreateLiveTicketSchema = z.union([z.object({
  operation: z.enum(["stream","events","upload","download"]),
  resource_id: z.uuid(),
  resource_kind: z.enum(["recording"]),
  user_ref: z.string().min(1).max(512).nullable().optional()
}).strict(), z.object({
  operation: z.enum(["stream"]),
  resource_id: z.uuid(),
  resource_kind: z.enum(["conversation"]),
  user_ref: z.string().min(1).max(512).nullable().optional()
}).strict()]);

export const CreateManagedAppSchema = z.object({
  name: z.string()
}).strict();

export const OAuthJwkInputSchema = z.object({
  alg: z.string(),
  jwk: z.unknown(),
  kid: z.string()
}).strict();

export const CreateManagedOAuthClientSchema = z.object({
  allowed_algorithms: z.array(z.string()).optional(),
  allowed_scopes: z.array(z.string()).optional(),
  aws_role_arn: z.string().nullable().optional(),
  client_type: OAuthClientKindSchema,
  jwks: z.array(OAuthJwkInputSchema).optional(),
  jwks_url: z.string().nullable().optional(),
  name: z.string(),
  workload_audience: z.string().nullable().optional(),
  workload_issuer: z.string().nullable().optional(),
  workload_subject_patterns: z.array(z.string()).optional()
}).strict();

export const TrackRefSchema = z.object({
  channel_index: z.number().int().min(0),
  stream_id: z.number().int().min(0)
}).loose();

export const CreateRecordingSchema = z.object({
  checksum_sha256: z.string().regex(new RegExp("^[0-9a-fA-F]{64}$")).nullable().optional(),
  destination: z.string().optional(),
  draft_mode: z.enum(["server","client"]).optional(),
  expected_size_bytes: z.number().int().min(0).nullable().optional(),
  grant: NewGrantSchema.nullable().optional(),
  media_type: z.string().optional(),
  policy: TranscribePolicySchema.optional(),
  rolling_correction: RollingCorrectionConfigSchema.nullable().optional(),
  source: z.enum(["live","upload"]),
  title: z.string().nullable().optional(),
  track_relationships: z.array(z.object({
    local: TrackRefSchema,
    remote: TrackRefSchema
  }).strict()).optional()
}).strict();

export const CreateRegistrationTokenSchema = z.object({
  allowed_client_types: z.array(OAuthClientKindSchema),
  allowed_scopes: z.array(z.string()).optional(),
  expires_at: z.string().nullable().optional(),
  max_uses: z.number().int().nullable().optional(),
  name: z.string().nullable().optional()
}).strict();

export const CreateSessionSchema = z.object({
  destination: z.string().optional(),
  draft_mode: z.enum(["server","client"]).optional(),
  media_type: z.string().optional(),
  policy: TranscribePolicySchema.optional(),
  rolling_correction: RollingCorrectionConfigSchema.nullable().optional(),
  track_relationships: z.array(z.object({
    local: TrackRefSchema,
    remote: TrackRefSchema
  }).strict()).optional()
}).strict();

export const CreateSignupRequestSchema = z.object({
  email: z.string(),
  invite_token: z.string().nullable().optional(),
  tenant_name: z.string()
}).strict();

export const CreateSpeakerSchema = z.object({
  candidate_names: CandidateNamesSchema.nullable().optional(),
  display_name: z.string().nullable().optional(),
  external_id: z.string().min(1),
  grant: NewGrantSchema.nullable().optional()
}).strict();

export const CreateTtsResourceSchema = z.object({
  grant: NewGrantSchema.nullable().optional()
}).strict();

export const CreateTurnSchema = z.object({
  text: z.string().min(1).regex(new RegExp("\\S"))
}).strict();

export const WebhookEventTypeSchema = z.enum(["job.created","job.started","job.succeeded","job.failed","session.closed","transcript.ready","spend.limit.updated","spend.period.updated","spend.alerts.updated","spend.alert.triggered"]);

export const CreateWebhookEndpointSchema = z.object({
  event_types: z.array(WebhookEventTypeSchema).min(1),
  url: z.url()
}).strict();

export const CreatedGrantSchema = z.object({
  id: z.uuid(),
  token: z.string(),
  user_ref: z.string()
}).loose();

export const CreatedConversationSchema = z.object({
  grant: CreatedGrantSchema.optional(),
  id: z.uuid(),
  session_id: z.uuid(),
  session_stream_url: z.string(),
  stop_url: z.string(),
  stream_url: z.string()
}).loose();

export const CreatedJobSchema = z.object({
  id: z.uuid(),
  priority: z.number().int(),
  queue: z.string()
}).loose();

export const CreatedKeySchema = z.object({
  id: z.uuid(),
  key: z.string()
}).loose();

export const OAuthClientKeyInfoSchema = z.object({
  alg: z.string(),
  created_at: z.string(),
  expires_at: z.string().nullable().optional(),
  id: z.uuid(),
  jwk: z.unknown(),
  kid: z.string(),
  revoked_at: z.string().nullable().optional()
}).loose();

export const OAuthClientRegistrationSourceSchema = z.enum(["management","rfc7591","metadata_document"]);

export const OAuthClientInfoSchema = z.object({
  allowed_algorithms: z.array(z.string()),
  allowed_scopes: z.array(z.string()),
  app_id: z.uuid(),
  aws_role_arn: z.string().nullable().optional(),
  client_type: OAuthClientKindSchema,
  created_at: z.string(),
  expires_at: z.string().nullable().optional(),
  id: z.uuid(),
  jwks_url: z.string().nullable().optional(),
  keys: z.array(OAuthClientKeyInfoSchema),
  last_used_at: z.string().nullable().optional(),
  metadata_document_url: z.string().nullable().optional(),
  name: z.string(),
  registration_source: OAuthClientRegistrationSourceSchema,
  registration_token_id: z.uuid().nullable().optional(),
  revoked_at: z.string().nullable().optional(),
  tenant_id: z.uuid(),
  workload_audience: z.string().nullable().optional(),
  workload_issuer: z.string().nullable().optional(),
  workload_subject_patterns: z.array(z.string())
}).loose();

export const CreatedOAuthClientSchema = z.object({
  client: OAuthClientInfoSchema,
  secret: z.string().nullable().optional()
}).loose();

export const DraftAnnotationSchema = z.object({
  channel_index: z.number().int().min(0),
  draft_id: z.uuid().nullable(),
  end_ms: z.number().int().min(0),
  revision: z.number().int().min(0).nullable(),
  start_ms: z.number().int().min(0),
  stream_id: z.number().int().min(0),
  text: z.string()
}).loose();

export const PolicySchema = z.object({
  align_words: z.boolean().optional(),
  channel_index: z.number().int().min(0).max(65535).nullable().optional(),
  channel_speakers: z.array(ChannelSpeakersSchema).max(64).nullable().optional(),
  compliance: CompliancePolicySchema.optional(),
  draft_hints: z.boolean().optional(),
  expected_languages: z.array(z.string().max(32)).min(1).max(100).nullable().optional(),
  filter_filler_words: z.boolean().optional(),
  find_replace: z.array(FindReplaceEntrySchema).max(128).nullable().optional(),
  keyterms: z.array(KeytermEntrySchema).max(128).nullable().optional(),
  language: z.string().nullable().optional(),
  max_speakers: z.number().int().min(0).nullable().optional(),
  min_speakers: z.number().int().min(0).nullable().optional(),
  mode: z.string().nullable().optional(),
  prompt: z.string().max(512).nullable().optional(),
  qa_flag_threshold: z.number().min(0).max(1).nullable().optional(),
  replace_labels_in_transcript: z.boolean().optional(),
  speaker_ids: z.array(z.string().max(512)).max(100).optional(),
  speaker_labels: z.record(z.string().max(512), z.string().max(128)).nullable().optional(),
  speaker_match_threshold: z.number().min(0).max(1).nullable().optional(),
  speaker_source: SpeakerSourceSelectionSchema.optional(),
  stream_id: z.number().int().min(0).max(65535).nullable().optional()
}).loose();

export const InventedTextRemovalsSchema = z.object({
  prompt_echo: z.number().int().min(0).optional(),
  subtitle_credit: z.number().int().min(0).optional()
}).loose();

export const LanguageEvidenceSchema = z.object({
  allowed_mass: z.number().nullable(),
  fallback_used: z.boolean(),
  low_score: z.boolean()
}).loose();

export const ModelPurposeSchema = z.enum(["asr","diarization","embedding","alignment"]);

export const ModelStatusSchema = z.enum(["succeeded","failed","skipped"]);

export const ModelProvenanceSchema = z.object({
  error: z.string().nullable(),
  manifest_id: z.string().nullable(),
  model: z.string(),
  purpose: ModelPurposeSchema,
  status: ModelStatusSchema,
  version: z.string()
}).loose();

export const TranscriptSpeechDisagreementSchema = z.object({
  end_ms: z.number().int().min(0),
  start_ms: z.number().int().min(0)
}).loose();

export const FlagReasonSchema = z.enum(["low_agreement","low_word_confidence","uncertain_language","repetition","implausible_text_length","unknown_word_confidence","truncated_output","uncertain_speech_detection","prompt_echo","subtitle_credit"]);

export const KeytermMatchSchema = z.object({
  confidence: z.number(),
  end_index: z.number().int(),
  key: z.string(),
  replaced: z.boolean(),
  start_index: z.number().int(),
  value: z.string()
}).loose();

export const LanguageSourceSchema = z.enum(["detected","inherited","caller"]);

export const TranscriptContestedSpanSchema = z.object({
  end_ms: z.number().int().min(0),
  end_word: z.number().int().min(0),
  margin: z.number(),
  start_ms: z.number().int().min(0),
  start_word: z.number().int().min(0),
  text: z.string()
}).loose();

export const TranscriptEchoInfoSchema = z.object({
  delay_ms: z.number().int(),
  level_db: z.number(),
  reason: z.string(),
  residual_ratio: z.number(),
  text_similarity: z.number()
}).loose();

export const TranscriptSpeakerSchema = z.object({
  external_id: z.string().nullable(),
  id: z.string(),
  name: z.string().nullable()
}).loose();

export const TranscriptWordSchema = z.object({
  confidence: z.number().nullable(),
  end_ms: z.number().int().min(0),
  estimated: z.boolean().optional(),
  id: z.uuid().optional(),
  start_ms: z.number().int().min(0),
  text: z.string()
}).loose();

export const TranscriptUtteranceSchema = z.object({
  agreement_score: z.number().nullable(),
  confidence_score: z.number().nullable(),
  contested_spans: z.array(TranscriptContestedSpanSchema),
  echo: TranscriptEchoInfoSchema.nullable().optional(),
  end_ms: z.number().int().min(0),
  flag_reasons: z.array(FlagReasonSchema),
  flagged_for_review: z.boolean(),
  id: z.uuid(),
  keyterms: z.array(KeytermMatchSchema).optional(),
  language: z.string().nullable().optional(),
  language_confidence: z.number().nullable().optional(),
  language_source: LanguageSourceSchema.nullable().optional(),
  speaker: TranscriptSpeakerSchema.nullable(),
  start_ms: z.number().int().min(0),
  text: z.string(),
  words: z.array(TranscriptWordSchema)
}).loose();

export const TranscriptSchema = z.object({
  invented_text_removed: InventedTextRemovalsSchema.optional(),
  language: z.string().nullable(),
  language_evidence: LanguageEvidenceSchema.nullable().optional(),
  languages: z.array(z.string()).optional(),
  model_provenance: z.array(ModelProvenanceSchema),
  second_check_model_ms: z.number().int().min(0).nullable().optional(),
  skipped_audio_ms: z.number().int().min(0).optional(),
  skipped_speaker_ids: z.array(z.string()).optional(),
  speech_disagreements: z.array(TranscriptSpeechDisagreementSchema).optional(),
  status: z.enum(["provisional","final","superseded"]),
  utterances: z.array(TranscriptUtteranceSchema),
  warnings: z.array(z.string()).optional()
}).loose();

export const RecordingPartSchema = z.object({
  acked_chunks: z.number().int(),
  audio_id: z.uuid().nullable(),
  bytes_acked: z.number().int(),
  channel_index: z.number().int().min(0),
  job_id: z.uuid().nullable(),
  job_status: z.string().nullable(),
  next_sequence: z.number().int(),
  revision: z.number().int(),
  status: z.enum(["awaiting_upload","uploading","processing","ready","failed"]),
  stream_id: z.number().int().min(0),
  transcript: TranscriptSchema.nullable()
}).loose();

export const CreatedRecordingSchema = z.object({
  checksum_sha256: z.string().nullable(),
  chunk_url: z.string(),
  created_at: z.iso.datetime(),
  destination: z.string(),
  draft_mode: z.enum(["server","client"]),
  drafts: z.array(DraftAnnotationSchema),
  event_cursor: z.number().int(),
  events_url: z.string(),
  expected_size_bytes: z.number().int().nullable(),
  finalize_url: z.string(),
  grant: CreatedGrantSchema.optional(),
  id: z.uuid(),
  media_type: z.string(),
  parts: z.array(RecordingPartSchema),
  policy: PolicySchema,
  provisional: TranscriptSchema.nullable(),
  session_id: z.uuid(),
  source: z.enum(["live","upload"]),
  status: z.enum(["recording","uploading","processing","ready","partial","failed"]),
  stream_url: z.string(),
  title: z.string().nullable(),
  track_relationships: z.array(z.object({
    local: TrackRefSchema,
    remote: TrackRefSchema
  }).strict()),
  uploaded_bytes: z.number().int()
}).loose();

export const RegistrationTokenInfoSchema = z.object({
  allowed_client_types: z.array(OAuthClientKindSchema),
  allowed_scopes: z.array(z.string()),
  app_id: z.uuid(),
  created_at: z.string(),
  expired: z.boolean(),
  expires_at: z.string(),
  id: z.uuid(),
  last_used_at: z.string().nullable().optional(),
  max_uses: z.number().int(),
  name: z.string(),
  revoked_at: z.string().nullable().optional(),
  uses_count: z.number().int()
}).loose();

export const CreatedRegistrationTokenSchema = z.object({
  registration_token: z.string(),
  token: RegistrationTokenInfoSchema
}).loose();

export const CreatedSessionSchema = z.object({
  id: z.uuid(),
  recording_id: z.uuid(),
  session_stream_url: z.string(),
  stream_url: z.string(),
  track_relationships: z.array(z.object({
    local: TrackRefSchema,
    remote: TrackRefSchema
  }).strict())
}).loose();

export const CreatedSpeakerSchema = z.object({
  candidate_names: CandidateNamesSchema,
  external_id: z.string(),
  grant: CreatedGrantSchema.optional(),
  id: z.uuid()
}).loose();

export const CreatedTtsResourceSchema = z.object({
  grant: CreatedGrantSchema.optional(),
  id: z.uuid()
}).loose();

export const CreatedTurnSchema = z.object({
  audio_url: z.string(),
  reply: z.string(),
  turn_id: z.uuid()
}).loose();

export const CreatedWebhookEndpointSchema = z.object({
  event_types: z.array(WebhookEventTypeSchema),
  id: z.uuid(),
  secret: z.string(),
  status: z.enum(["pending","active","disabled"]),
  url: z.url()
}).loose();

export const DeleteManagedAppSchema = z.object({
  confirm: z.string()
}).strict();

export const DeletedManagedAppSchema = z.object({
  deleted: z.boolean(),
  impact: AppDeletionImpactSchema
}).loose();

export const DeletedResourceSchema = z.object({
  deleted: z.boolean()
}).loose();

export const EmailAcceptedSchema = z.object({
  accepted: z.boolean(),
  expires_in_seconds: z.number().int().min(0).nullable()
}).loose();

export const EmailContactInfoSchema = z.object({
  address: z.string(),
  created_at: z.string(),
  id: z.uuid(),
  purpose: z.string(),
  updated_at: z.string(),
  verified: z.boolean(),
  verified_at: z.string().nullable()
}).loose();

export const EmailContactListSchema = z.object({
  items: z.array(EmailContactInfoSchema)
}).loose();

export const EmailUnsubscribeRequestSchema = z.object({
  token: z.string()
}).strict();

export const EmailUnsubscribedSchema = z.object({
  unsubscribed: z.boolean()
}).loose();

export const EmailVerificationConfirmRequestSchema = z.object({
  token: z.string()
}).strict();

export const SignupCredentialSchema = z.object({
  id: z.uuid(),
  key: z.string(),
  principal_id: z.uuid(),
  scopes: z.array(z.string()),
  tenant_id: z.uuid()
}).loose();

export const EmailVerificationConfirmedSchema = z.object({
  contact_id: z.uuid().nullable(),
  credential: SignupCredentialSchema.nullable().optional(),
  purpose: z.string(),
  signup_status: z.string().nullable().optional(),
  tenant_id: z.uuid().nullable(),
  verified: z.boolean()
}).loose();

export const FinalizeRecordingSchema = z.object({
  checksum_sha256: z.string().regex(new RegExp("^[0-9a-fA-F]{64}$")).optional()
}).strict();

export const JobSchema = z.object({
  audio_id: z.uuid(),
  error: z.string().nullable(),
  id: z.uuid(),
  result: z.unknown(),
  status: z.enum(["queued","running","succeeded","failed"])
}).loose();

export const JobCreatedEventDataSchema = z.object({
  audio_id: z.string().min(1).nullable(),
  job_id: z.string().min(1)
}).strict();

export const JobEventDataSchema = z.object({
  job_id: z.string().min(1)
}).strict();

export const JobIdsSchema = z.object({
  job_ids: z.array(z.uuid())
}).loose();

export const LimitStatusSchema = z.object({
  dimension: z.string(),
  limit_value: z.number().int().nullable().optional(),
  reserved: z.number().int(),
  scope_id: z.string(),
  scope_kind: z.string(),
  used: z.number().int(),
  window_start: z.string().nullable().optional()
}).loose();

export const LimitUpdatedSchema = z.object({
  dimension: z.string(),
  limit_value: z.number().int(),
  previous_limit_value: z.number().int().nullable().optional(),
  scope_id: z.string(),
  scope_kind: z.string()
}).loose();

export const LimitsViewSchema = z.object({
  app: z.array(LimitStatusSchema).nullable().optional(),
  tenant: z.array(LimitStatusSchema),
  user: z.array(LimitStatusSchema).nullable().optional()
}).loose();

export const LiveTicketSchema = z.object({
  expires_in_seconds: z.number().int(),
  operation: z.string(),
  ticket: z.string(),
  url: z.string()
}).loose();

export const ManagedApiKeyInfoSchema = z.object({
  created_at: z.string(),
  expires_at: z.string().nullable().optional(),
  id: z.uuid(),
  last_used_at: z.string().nullable().optional(),
  principal_id: z.uuid(),
  revoked_at: z.string().nullable().optional(),
  role: z.string(),
  scopes: z.array(z.string())
}).loose();

export const ManagedApiKeyListSchema = z.object({
  items: z.array(ManagedApiKeyInfoSchema),
  next_cursor: z.uuid().nullable().optional()
}).loose();

export const ManagedAppInfoSchema = z.object({
  created_at: z.string(),
  id: z.uuid(),
  name: z.string(),
  principal_id: z.uuid(),
  tenant_id: z.uuid(),
  updated_at: z.string(),
  version: z.number().int()
}).loose();

export const ManagedAppListSchema = z.object({
  items: z.array(ManagedAppInfoSchema),
  next_cursor: z.uuid().nullable().optional()
}).loose();

export const ManagementEventSchema = z.object({
  action: z.string(),
  actor_principal_id: z.uuid().nullable().optional(),
  created_at: z.string(),
  details: z.unknown(),
  id: z.number().int(),
  target_id: z.string(),
  target_type: z.string()
}).loose();

export const ManagementHistoryPageSchema = z.object({
  items: z.array(ManagementEventSchema),
  next_cursor: z.number().int().nullable().optional()
}).loose();

export const ModelAuditRecordSchema = z.object({
  checksum: z.string(),
  compliance: z.object({
    allow_foreign_residency: z.boolean(),
    level: z.enum(["local","private","baa","open"]),
    overridden: z.boolean(),
    override_reason_hash: z.string().nullable(),
    zero_retention: z.boolean()
  }).loose(),
  created_at: z.iso.datetime(),
  event_id: z.uuid(),
  id: z.uuid(),
  job_id: z.uuid().nullable(),
  model_id: z.string(),
  model_version: z.string(),
  parameters: z.record(z.string(), z.unknown()),
  prev_hash: z.string(),
  purpose: z.string(),
  record_hash: z.string(),
  seq: z.number().int(),
  session_id: z.uuid().nullable(),
  subject_hash: z.string().nullable()
}).loose();

export const ModelAuditRecordListSchema = z.object({
  records: z.array(ModelAuditRecordSchema)
}).loose();

export const ModelFileDescriptorSchema = z.object({
  media_type: z.string(),
  name: z.string(),
  sha256: z.string(),
  size_bytes: z.number().int().nullable(),
  url: z.string()
}).loose();

export const ModelDescriptorSchema = z.object({
  attribution: z.string().nullable(),
  detects_language: z.boolean(),
  files: z.array(ModelFileDescriptorSchema),
  id: z.string(),
  languages: z.array(z.string()),
  license: z.string().nullable(),
  memory_bytes: z.number().int().nullable(),
  name: z.string(),
  version: z.string()
}).loose();

export const ModelManifestSchema = z.object({
  models: z.array(ModelDescriptorSchema)
}).loose();

export const OAuthAuthorizationServerMetadataSchema = z.object({
  client_id_metadata_document_supported: z.boolean(),
  grant_types_supported: z.array(z.string()),
  issuer: z.string(),
  registration_endpoint: z.string(),
  response_types_supported: z.array(z.string()),
  scopes_supported: z.array(z.string()),
  token_endpoint: z.string(),
  token_endpoint_auth_methods_supported: z.array(z.string())
}).loose();

export const OAuthClientMetadataRequestSchema = z.object({
  allowed_algorithms: z.array(z.string()).nullable().optional(),
  aws_role_arn: z.string().nullable().optional(),
  client_id: z.string().nullable().optional(),
  client_name: z.string().nullable().optional(),
  client_type: OAuthClientKindSchema.nullable().optional(),
  grant_types: z.array(z.string()).nullable().optional(),
  jwks: z.unknown().optional(),
  jwks_uri: z.string().nullable().optional(),
  redirect_uris: z.array(z.string()).nullable().optional(),
  response_types: z.array(z.string()).nullable().optional(),
  scope: z.string().nullable().optional(),
  token_endpoint_auth_method: z.string().nullable().optional(),
  workload_audience: z.string().nullable().optional(),
  workload_issuer: z.string().nullable().optional(),
  workload_subject_patterns: z.array(z.string()).nullable().optional()
}).loose();

export const OAuthClientPageSchema = z.object({
  items: z.array(OAuthClientInfoSchema),
  next_cursor: z.uuid().nullable().optional()
}).loose();

export const OAuthClientRegistrationResponseSchema = z.object({
  allowed_algorithms: z.array(z.string()),
  aws_role_arn: z.string().nullable().optional(),
  client_id: z.string(),
  client_id_issued_at: z.number().int(),
  client_name: z.string(),
  client_secret: z.string().nullable().optional(),
  client_secret_expires_at: z.number().int().nullable().optional(),
  client_type: OAuthClientKindSchema,
  expires_at: z.string().nullable().optional(),
  grant_types: z.array(z.string()),
  jwks: z.unknown().optional(),
  jwks_uri: z.string().nullable().optional(),
  redirect_uris: z.array(z.string()),
  registration_access_token: z.string().nullable().optional(),
  registration_client_uri: z.string().nullable().optional(),
  response_types: z.array(z.string()),
  scope: z.string(),
  token_endpoint_auth_method: z.string(),
  workload_audience: z.string().nullable().optional(),
  workload_issuer: z.string().nullable().optional(),
  workload_subject_patterns: z.array(z.string()).nullable().optional()
}).loose();

export const OAuthTokenRequestSchema = z.object({
  client_assertion: z.string().nullable().optional(),
  client_assertion_type: z.string().nullable().optional(),
  client_id: z.string().nullable().optional(),
  client_secret: z.string().nullable().optional(),
  grant_type: z.string(),
  scope: z.string().nullable().optional()
}).loose();

export const OAuthTokenResponseSchema = z.object({
  access_token: z.string(),
  expires_in: z.number().int().min(0),
  scope: z.string(),
  token_type: z.string()
}).loose();

export const OpenApiDocumentSchema = z.record(z.string(), z.unknown());

export const PanelEmailMessageRequestSchema = z.object({
  message_type: z.string(),
  recipient: z.string(),
  token: z.string().nullable().optional()
}).strict();

export const PendingSpendPeriodInfoSchema = z.object({
  effective_at: z.string(),
  length: z.number().int().min(0),
  start_date: z.string(),
  unit: z.enum(["day","week","month"])
}).loose();

export const PolicyInputSchema = z.object({
  align_words: z.boolean().optional(),
  channel_index: z.number().int().min(0).max(65535).nullable().optional(),
  channel_speakers: z.array(ChannelSpeakersSchema).max(64).nullable().optional(),
  compliance: CompliancePolicyInputSchema.optional(),
  draft_hints: z.boolean().optional(),
  expected_languages: z.array(z.string().max(32)).min(1).max(100).nullable().optional(),
  filter_filler_words: z.boolean().optional(),
  find_replace: z.array(FindReplaceEntrySchema).max(128).nullable().optional(),
  keyterms: z.array(KeytermEntrySchema).max(128).nullable().optional(),
  language: z.string().nullable().optional(),
  max_speakers: z.number().int().min(0).nullable().optional(),
  min_speakers: z.number().int().min(0).nullable().optional(),
  mode: z.string().nullable().optional(),
  prompt: z.string().max(512).nullable().optional(),
  qa_flag_threshold: z.number().min(0).max(1).nullable().optional(),
  replace_labels_in_transcript: z.boolean().optional(),
  speaker_ids: z.array(z.string().max(512)).max(100).optional(),
  speaker_labels: z.record(z.string().max(512), z.string().max(128)).nullable().optional(),
  speaker_match_threshold: z.number().min(0).max(1).nullable().optional(),
  speaker_source: SpeakerSourceSelectionSchema.optional(),
  stream_id: z.number().int().min(0).max(65535).nullable().optional()
}).loose();

export const PrivacyJobCreatedSchema = z.object({
  id: z.uuid(),
  kind: z.string(),
  status: z.string()
}).loose();

export const PrivacyJobInfoSchema = z.object({
  attempts: z.number().int(),
  completed_at: z.string().nullable(),
  created_at: z.string(),
  download_url: z.string().nullable(),
  error: z.string().nullable(),
  id: z.uuid(),
  kind: z.string(),
  result: z.unknown(),
  status: z.string(),
  updated_at: z.string()
}).loose();

export const RecordingSchema = z.object({
  checksum_sha256: z.string().nullable(),
  chunk_url: z.string(),
  created_at: z.iso.datetime(),
  destination: z.string(),
  draft_mode: z.enum(["server","client"]),
  drafts: z.array(DraftAnnotationSchema),
  event_cursor: z.number().int(),
  events_url: z.string(),
  expected_size_bytes: z.number().int().nullable(),
  finalize_url: z.string(),
  id: z.uuid(),
  media_type: z.string(),
  parts: z.array(RecordingPartSchema),
  policy: PolicySchema,
  provisional: TranscriptSchema.nullable(),
  session_id: z.uuid(),
  source: z.enum(["live","upload"]),
  status: z.enum(["recording","uploading","processing","ready","partial","failed"]),
  stream_url: z.string(),
  title: z.string().nullable(),
  track_relationships: z.array(z.object({
    local: TrackRefSchema,
    remote: TrackRefSchema
  }).strict()),
  uploaded_bytes: z.number().int()
}).loose();

export const RecordingCostAdjustmentSchema = z.object({
  amount_usd: z.string(),
  occurred_at: z.string(),
  reason: z.string(),
  recorded_at: z.string(),
  resource_type: z.string()
}).loose();

export const RecordingCostStatusSchema = z.enum(["provisional","final","adjusted"]);

export const RecordingCostResponseSchema = z.object({
  adjustment_amount_usd: z.string(),
  adjustments: z.array(RecordingCostAdjustmentSchema),
  amount_usd: z.string(),
  currency: z.string(),
  latest_recorded_at: z.string().nullable().optional(),
  original_amount_usd: z.string(),
  recording_id: z.uuid(),
  status: RecordingCostStatusSchema,
  unpriced: z.boolean()
}).loose();

export const RecordingEventSchema = z.object({
  data: z.record(z.string(), z.unknown()),
  id: z.number().int(),
  type: z.string()
}).loose();

export const RecordingEventsSchema = z.object({
  event_cursor: z.number().int(),
  events: z.array(RecordingEventSchema)
}).loose();

export const RecordingSummarySchema = z.object({
  created_at: z.iso.datetime(),
  event_cursor: z.number().int(),
  id: z.uuid(),
  parts: z.array(z.object({
    channel_index: z.number().int().min(0),
    status: z.enum(["awaiting_upload","uploading","processing","ready","failed"]),
    stream_id: z.number().int().min(0)
  }).loose()),
  source: z.enum(["live","upload"]),
  status: z.enum(["recording","uploading","processing","ready","partial","failed"]),
  title: z.string().nullable()
}).loose();

export const RecordingPageSchema = z.object({
  items: z.array(RecordingSummarySchema),
  next_cursor: z.uuid().nullable()
}).loose();

export const RecordingTranscriptPartSchema = z.object({
  channel_index: z.number().int().min(0),
  revision: z.number().int(),
  status: z.enum(["awaiting_upload","uploading","processing","ready","failed"]),
  stream_id: z.number().int().min(0),
  transcript: TranscriptSchema.nullable()
}).loose();

export const RecordingTranscriptSchema = z.object({
  drafts: z.array(DraftAnnotationSchema),
  parts: z.array(RecordingTranscriptPartSchema),
  provisional: TranscriptSchema.nullable(),
  recording_id: z.uuid(),
  settings_version: z.number().int().nullable(),
  status: z.enum(["recording","uploading","processing","ready","partial","failed"])
}).loose();

export const RecoverSignupRequestSchema = z.object({
  email: z.string()
}).strict();

export const RedeliveredWebhookSchema = z.object({
  id: z.uuid()
}).loose();

export const RegistrationTokenPageSchema = z.object({
  items: z.array(RegistrationTokenInfoSchema),
  next_cursor: z.uuid().nullable().optional()
}).loose();

export const ResetUnitSchema = z.enum(["day","week","month"]);

export const RetryRecordingTranscriptionSchema = z.object({
  policy: TranscribePolicySchema.optional()
}).strict();

export const RevokedGrantSchema = z.object({
  revoked: z.boolean()
}).loose();

export const RevokedKeySchema = z.object({
  revoked: z.boolean()
}).loose();

export const RevokedOAuthClientSchema = z.object({
  revoked: z.boolean()
}).loose();

export const RevokedRegistrationTokenSchema = z.object({
  clients_revoked: z.number().int().min(0),
  revoked: z.boolean()
}).loose();

export const RotateKeySchema = z.object({
  overlap_seconds: z.number().int().optional()
}).strict();

export const RotateOAuthClientSchema = z.object({
  jwk: OAuthJwkInputSchema.nullable().optional(),
  overlap_seconds: z.number().int().optional()
}).strict();

export const RotateWebhookSecretResultSchema = z.object({
  previous_secret_expires_in: z.number().int(),
  secret: z.string()
}).loose();

export const RotatedOAuthClientSchema = z.object({
  client: OAuthClientInfoSchema,
  key: OAuthClientKeyInfoSchema.nullable().optional(),
  secret: z.string().nullable().optional()
}).loose();

export const SessionSchema = z.object({
  destination: z.string(),
  draft_mode: z.string(),
  final_job_id: z.uuid().nullable(),
  id: z.uuid(),
  policy: PolicySchema,
  rolling_correction: RollingCorrectionConfigSchema.nullable(),
  status: z.enum(["open","closed"]),
  track_relationships: z.array(z.object({
    local: TrackRefSchema,
    remote: TrackRefSchema
  }).strict())
}).loose();

export const SessionClosedEventDataSchema = z.object({
  session_id: z.string().min(1)
}).strict();

export const SessionTranscriptEntrySchema = z.object({
  channel_index: z.number().int().min(0).nullable(),
  stream_id: z.number().int().min(0).nullable(),
  transcript: TranscriptSchema
}).loose();

export const SessionTranscriptSchema = z.object({
  final_job_id: z.uuid().nullable(),
  provisional: TranscriptSchema.nullable(),
  provisional_transcripts: z.array(SessionTranscriptEntrySchema).optional(),
  session_id: z.uuid(),
  settings_version: z.number().int().nullable(),
  status: z.enum(["open","closed"]),
  transcript: TranscriptSchema.nullable(),
  transcripts: z.array(SessionTranscriptEntrySchema)
}).loose();

export const SetBudgetAlertsRequestSchema = z.object({
  alert_amounts_usd: z.array(z.string()),
  reason: z.string().optional()
}).strict();

export const SetSpendLimitRequestSchema = z.object({
  limit_usd: z.string().nullable(),
  reason: z.string().optional()
}).strict();

export const SignupAcceptedSchema = z.object({
  accepted: z.boolean()
}).loose();

export const SignupOptionsSchema = z.object({
  invite_required: z.boolean(),
  mode: z.string()
}).loose();

export const SignupVerificationOutcomeSchema = z.object({
  status: z.string(),
  tenant_id: z.uuid().nullable()
}).loose();

export const SpeakerSchema = z.object({
  candidate_names: CandidateNamesSchema,
  display_name: z.string().nullable(),
  external_id: z.string(),
  id: z.uuid(),
  samples: z.array(z.object({
    audio_id: z.uuid(),
    id: z.uuid(),
    media_type: z.string(),
    size_bytes: z.number().int()
  }).loose())
}).loose();

export const SpendAlertTriggeredEventDataSchema = z.object({
  batch_id: z.string().min(1),
  current_spend_usd: z.string().min(1),
  effective_limit_usd: z.string().nullable(),
  limit_reached: z.boolean(),
  next_reset_at: z.string().min(1),
  period_start: z.string().min(1),
  tenant_id: z.string().min(1),
  thresholds_usd: z.array(z.string())
}).strict();

export const SpendAlertsUpdatedEventDataSchema = z.object({
  alerts: z.array(BudgetAlertAmountEventDataSchema),
  current_spend_usd: z.string().min(1),
  effective_limit_usd: z.string().nullable(),
  next_reset_at: z.string().min(1),
  tenant_id: z.string().min(1)
}).strict();

export const SpendLimitInfoSchema = z.object({
  admin_limit_usd: z.string().nullable(),
  current_spend_usd: z.string(),
  effective_limit_usd: z.string().nullable(),
  pending_period: PendingSpendPeriodInfoSchema.nullable(),
  period: SpendPeriodInfoSchema,
  reserved_spend_usd: z.string(),
  tenant_id: z.uuid(),
  tenant_limit_usd: z.string().nullable(),
  updated_at: z.string()
}).loose();

export const SpendLimitUpdatedEventDataSchema = z.object({
  admin_limit_usd: z.string().nullable(),
  effective_limit_usd: z.string().nullable(),
  next_reset_at: z.string().min(1),
  tenant_id: z.string().min(1),
  tenant_limit_usd: z.string().nullable()
}).strict();

export const SpendPeriodUpdatedEventDataSchema = z.object({
  next_reset_at: z.string().min(1),
  period_length: z.number().int().min(0),
  period_start: z.string().min(1),
  period_unit: z.enum(["day","week","month"]),
  start_new_period_now: z.boolean(),
  tenant_id: z.string().min(1)
}).strict();

export const TrackRelationshipSchema = z.object({
  local: TrackRefSchema,
  remote: TrackRefSchema
}).strict();

export const TranscriptReadyEventDataSchema = z.object({
  job_id: z.string().min(1),
  transcript_id: z.string().min(1)
}).strict();

export const TranscriptRevisionSchema = z.object({
  channel_index: z.number().int().min(0),
  created_at: z.iso.datetime(),
  revision: z.number().int(),
  status: z.enum(["final","superseded"]),
  stream_id: z.number().int().min(0),
  transcript: TranscriptSchema
}).loose();

export const TranscriptRevisionsSchema = z.object({
  revisions: z.array(TranscriptRevisionSchema),
  settings_version: z.number().int().nullable()
}).loose();

export const TtsRequestSchema = z.object({
  language: z.string().optional(),
  text: z.string().min(1).max(10000),
  voice: z.string().optional()
}).strict();

export const UpdateAppLimitSchema = z.object({
  dimension: z.string(),
  expected_limit_value: z.number().int().nullable().optional(),
  limit_value: z.number().int(),
  user_ref: z.string().nullable().optional()
}).strict();

export const UpdateContactMessagePreferencesSchema = z.object({
  budget_alert: z.boolean().nullable().optional(),
  credential_created: z.boolean().nullable().optional(),
  credential_expiring: z.boolean().nullable().optional()
}).strict();

export const UpdateManagedAppSchema = z.object({
  expected_version: z.number().int(),
  name: z.string()
}).strict();

export const UploadedAudioSchema = z.object({
  id: z.uuid(),
  recording_id: z.uuid(),
  size_bytes: z.number().int()
}).loose();

export const UsageReportRowSchema = z.object({
  adjustment_quantity: z.number(),
  adjustments_count: z.number().int(),
  app_id: z.uuid().nullable().optional(),
  bucket_start: z.string().nullable().optional(),
  estimated: z.boolean(),
  latest_recorded_at: z.string().nullable().optional(),
  quantity: z.number(),
  recording_id: z.uuid().nullable().optional(),
  resource_type: z.string().nullable().optional(),
  user_id: z.uuid().nullable().optional(),
  user_reference: z.string().nullable().optional()
}).loose();

export const UsageReportResponseSchema = z.object({
  dollars_enabled: z.boolean(),
  group_by: z.array(z.string()),
  next_cursor: z.string().nullable().optional(),
  rows: z.array(UsageReportRowSchema),
  step: z.string()
}).loose();

export const VerifiedWebhookEndpointSchema = z.object({
  dns_challenge: z.object({
    name: z.string(),
    required: z.boolean(),
    value: z.string()
  }).loose()
}).loose();

export const WebhookDeliverySchema = z.object({
  attempts: z.number().int(),
  endpoint_id: z.uuid(),
  event_id: z.uuid(),
  event_type: WebhookEventTypeSchema,
  id: z.uuid(),
  last_error: z.string().nullable().optional(),
  last_status: z.number().int().nullable().optional(),
  status: z.enum(["pending","succeeded","failed"])
}).loose();

export const WebhookDeliveryListSchema = z.array(WebhookDeliverySchema);

export const WebhookEndpointSchema = z.object({
  event_types: z.array(WebhookEventTypeSchema),
  id: z.uuid(),
  status: z.enum(["pending","active","disabled"]),
  url: z.url()
}).loose();

export const WebhookEndpointListSchema = z.array(WebhookEndpointSchema);

export const WebhookEndpointVerificationDataSchema = z.object({
  challenge: z.string().min(1)
}).strict();

export const WebhookEventEnvelopeSchema = z.object({
  createdAt: z.string().min(1),
  data: z.unknown(),
  id: z.string().min(1),
  type: z.string().min(1)
}).strict();
