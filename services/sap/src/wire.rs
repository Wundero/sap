//! API wire types documented by utoipa.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;

use sap_domain::{
    ConversationState, DraftAnnotation, DraftMode, JobStatus, RecordingPartStatus, RecordingSource,
    RecordingStatus, SessionStatus, TenantState, TrackRelationship, Transcript,
};

/// Removes echo-marked utterances from a serialized transcript unless review is requested.
pub(crate) fn filter_echo_json(transcript: &mut Value, include_echo: bool) {
    if include_echo {
        return;
    }
    if let Some(utterances) = transcript
        .get_mut("utterances")
        .and_then(Value::as_array_mut)
    {
        utterances.retain(|utterance| utterance.get("echo").is_none_or(Value::is_null));
    }
}

pub(crate) fn free_form_object() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    use utoipa::openapi::schema::AdditionalProperties;
    utoipa::openapi::ObjectBuilder::new()
        .additional_properties(Some(AdditionalProperties::FreeForm(true)))
        .into()
}

fn compliance_level_schema() -> utoipa::openapi::schema::Object {
    use utoipa::openapi::schema::{ObjectBuilder, Type};
    ObjectBuilder::new()
        .schema_type(Type::String)
        .enum_values(Some(["local", "private", "baa", "open"]))
        .build()
}

#[derive(Serialize)]
#[allow(dead_code)]
pub(crate) struct CompliancePolicyInput;

impl utoipa::PartialSchema for CompliancePolicyInput {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{
            AdditionalProperties, ObjectBuilder, OneOfBuilder, Schema, Type,
        };
        let request = ObjectBuilder::new()
            .schema_type(Type::Object)
            .additional_properties(Some(AdditionalProperties::FreeForm(false)))
            .property("level", compliance_level_schema())
            .property(
                "zero_retention",
                ObjectBuilder::new().schema_type(Type::Boolean),
            )
            .property(
                "allow_foreign_residency",
                ObjectBuilder::new().schema_type(Type::Boolean),
            )
            .property("reason", ObjectBuilder::new().schema_type(Type::String))
            .build();
        utoipa::openapi::RefOr::T(Schema::OneOf(
            OneOfBuilder::new()
                .item(Schema::Object(compliance_level_schema()))
                .item(Schema::Object(request))
                .build(),
        ))
    }
}

impl ToSchema for CompliancePolicyInput {}

#[derive(Serialize)]
#[allow(dead_code)]
pub(crate) struct CompliancePolicy;

impl utoipa::PartialSchema for CompliancePolicy {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ObjectBuilder, Schema, Type};
        let object = ObjectBuilder::new()
            .schema_type(Type::Object)
            .property("level", compliance_level_schema())
            .property(
                "zero_retention",
                ObjectBuilder::new().schema_type(Type::Boolean),
            )
            .property(
                "allow_foreign_residency",
                ObjectBuilder::new().schema_type(Type::Boolean),
            )
            .property(
                "overridden",
                ObjectBuilder::new().schema_type(Type::Boolean),
            )
            .property("reason", ObjectBuilder::new().schema_type(Type::String))
            .required("level")
            .required("zero_retention")
            .required("allow_foreign_residency")
            .required("overridden")
            .build();
        utoipa::openapi::RefOr::T(Schema::Object(object))
    }
}

impl ToSchema for CompliancePolicy {}

fn speaker_labels_schema() -> utoipa::openapi::schema::Object {
    use utoipa::openapi::schema::{AdditionalProperties, ObjectBuilder, SchemaType, Type};
    let nullable = |kind: Type| -> SchemaType { [kind, Type::Null].into_iter().collect() };
    ObjectBuilder::new()
        .schema_type(nullable(Type::Object))
        .max_properties(Some(128))
        .property_names(Some(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .max_length(Some(512))
                .build(),
        ))
        .additional_properties(Some(AdditionalProperties::from(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .max_length(Some(128)),
        )))
        .build()
}

fn channel_speakers_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    use utoipa::openapi::schema::{
        AdditionalProperties, ArrayBuilder, ObjectBuilder, Schema, SchemaType, Type,
    };
    let nullable = |kind: Type| -> SchemaType { [kind, Type::Null].into_iter().collect() };
    let speaker_ids = ArrayBuilder::new()
        .schema_type(nullable(Type::Array))
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .max_length(Some(512)),
        )
        .max_items(Some(100))
        .build();
    let object = ObjectBuilder::new()
        .schema_type(Type::Object)
        .description(Some("Per-channel speaker settings overriding top-level policy fields for that channel; absent fields fall back to request settings."))
        .additional_properties(Some(AdditionalProperties::FreeForm(true)))
        .property(
            "min_speakers",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Integer))
                .minimum(Some(0i32)),
        )
        .property(
            "max_speakers",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Integer))
                .minimum(Some(0i32)),
        )
        .property("speaker_ids", Schema::Array(speaker_ids))
        .property(
            "speaker_match_threshold",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Number))
                .minimum(Some(0.0f64))
                .maximum(Some(1.0f64)),
        )
        .property("speaker_labels", Schema::Object(speaker_labels_schema()))
        .property(
            "replace_labels_in_transcript",
            ObjectBuilder::new().schema_type(nullable(Type::Boolean)),
        )
        .build();
    utoipa::openapi::RefOr::T(Schema::Object(object))
}

#[derive(Serialize)]
#[allow(dead_code)]
pub(crate) struct ChannelSpeakers;

impl utoipa::PartialSchema for ChannelSpeakers {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        channel_speakers_schema()
    }
}

impl ToSchema for ChannelSpeakers {}

#[derive(Serialize)]
#[allow(dead_code)]
pub(crate) struct CandidateNames;

impl utoipa::PartialSchema for CandidateNames {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, Schema, Type};
        let array = ArrayBuilder::new()
            .schema_type(Type::Array)
            .items(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .max_length(Some(128)),
            )
            .max_items(Some(128))
            .build();
        utoipa::openapi::RefOr::T(Schema::Array(array))
    }
}

impl ToSchema for CandidateNames {}

fn policy_schema(
    compliance_schema: &str,
) -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    use utoipa::openapi::schema::{
        AdditionalProperties, ArrayBuilder, ObjectBuilder, Schema, SchemaType, Type,
    };
    let nullable = |kind: Type| -> SchemaType { [kind, Type::Null].into_iter().collect() };
    let keyterms = ArrayBuilder::new()
        .schema_type(nullable(Type::Array))
        .items(utoipa::openapi::Ref::from_schema_name("KeytermEntry"))
        .max_items(Some(128))
        .build();
    let find_replace = ArrayBuilder::new()
        .schema_type(nullable(Type::Array))
        .items(utoipa::openapi::Ref::from_schema_name("FindReplaceEntry"))
        .max_items(Some(128))
        .build();
    let speaker_ids = ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .max_length(Some(512)),
        )
        .max_items(Some(100))
        .build();
    let channel_speakers = ArrayBuilder::new()
        .schema_type(nullable(Type::Array))
        .items(utoipa::openapi::Ref::from_schema_name("ChannelSpeakers"))
        .max_items(Some(64))
        .build();
    let expected_languages = ArrayBuilder::new()
        .schema_type(nullable(Type::Array))
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .max_length(Some(32)),
        )
        .min_items(Some(1))
        .max_items(Some(100))
        .build();
    let object = ObjectBuilder::new()
        .schema_type(Type::Object)
        .description(Some("Processing policy. Keyterms are limited to 128 entries, 128 characters per spelling, and 2048 characters total (the total limit is enforced by the server); prompt is limited to 512 characters. Find/replace rules run on final transcript text and support alternate spellings; find_replace is limited to 128 entries, 128 characters per key or alternate spelling, 512 characters per value, and 2048 characters total (the total limit is enforced by the server). Modes bundle a prompt, keyterms, and find/replace rules; a request prompt replaces the mode prompt, keyterms are merged, and same-key find/replace rules override the mode entry. Speaker labels override matched speakers' display names, and per-channel speaker settings fall back to top-level speaker settings. Speaker settings are limited to 64 channels, 128 label entries per map, 100 speaker ids per list, 512 bytes per speaker id or label key, and 128 characters per label value. Filler-word filtering removes standalone disfluencies from final text after find/replace and is off by default; unlisted languages are unchanged. expected_languages limits automatic language detection to known ISO 639-1/BCP 47 codes; codes are canonicalized to primary subtags and deduplicated, a single language hint takes precedence, unknown or malformed codes are rejected, and unsupported models or streaming paths report that they ignore the list."))
        .additional_properties(Some(AdditionalProperties::FreeForm(true)))
        .property(
            "language",
            ObjectBuilder::new().schema_type(nullable(Type::String)),
        )
        .property("expected_languages", Schema::Array(expected_languages))
        .property(
            "min_speakers",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Integer))
                .minimum(Some(0i32)),
        )
        .property(
            "max_speakers",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Integer))
                .minimum(Some(0i32)),
        )
        .property(
            "stream_id",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Integer))
                .minimum(Some(0i32))
                .maximum(Some(65535i32)),
        )
        .property(
            "channel_index",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Integer))
                .minimum(Some(0i32))
                .maximum(Some(65535i32)),
        )
        .property("speaker_ids", Schema::Array(speaker_ids))
        .property(
            "speaker_source",
            utoipa::openapi::Ref::from_schema_name("SpeakerSourceSelection"),
        )
        .property(
            "speaker_match_threshold",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Number))
                .minimum(Some(0.0f64))
                .maximum(Some(1.0f64)),
        )
        .property("speaker_labels", Schema::Object(speaker_labels_schema()))
        .property(
            "replace_labels_in_transcript",
            ObjectBuilder::new()
                .schema_type(Type::Boolean)
                .default(Some(Value::Bool(true))),
        )
        .property("channel_speakers", Schema::Array(channel_speakers))
        .property(
            "draft_hints",
            ObjectBuilder::new()
                .schema_type(Type::Boolean)
                .default(Some(Value::Bool(false))),
        )
        .property("keyterms", Schema::Array(keyterms))
        .property(
            "prompt",
            ObjectBuilder::new()
                .schema_type(nullable(Type::String))
                .max_length(Some(512)),
        )
        .property(
            "filter_filler_words",
            ObjectBuilder::new()
                .schema_type(Type::Boolean)
                .default(Some(Value::Bool(false))),
        )
        .property(
            "align_words",
            ObjectBuilder::new()
                .schema_type(Type::Boolean)
                .default(Some(Value::Bool(true)))
                .description(Some(
                    "Run optional forced word alignment for estimated word timings; default true.",
                )),
        )
        .property("find_replace", Schema::Array(find_replace))
        .property(
            "mode",
            ObjectBuilder::new()
                .schema_type(nullable(Type::String))
                .description(Some("Premade mode name: pharmaceutical or legal.")),
        )
        .property(
            "qa_flag_threshold",
            ObjectBuilder::new()
                .schema_type(nullable(Type::Number))
                .minimum(Some(0.0f64))
                .maximum(Some(1.0f64)),
        )
        .property(
            "compliance",
            utoipa::openapi::Ref::from_schema_name(compliance_schema),
        )
        .build();
    utoipa::openapi::RefOr::T(Schema::Object(object))
}

#[derive(Serialize)]
#[allow(dead_code)]
pub(crate) struct TranscribePolicy;

impl utoipa::PartialSchema for TranscribePolicy {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        policy_schema("CompliancePolicyInput")
    }
}

impl ToSchema for TranscribePolicy {}

#[derive(Serialize)]
#[allow(dead_code)]
pub(crate) struct PolicyInput;

impl utoipa::PartialSchema for PolicyInput {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        policy_schema("CompliancePolicyInput")
    }
}

impl ToSchema for PolicyInput {}

#[derive(Serialize)]
#[allow(dead_code)]
pub(crate) struct Policy;

impl utoipa::PartialSchema for Policy {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        policy_schema("CompliancePolicy")
    }
}

impl ToSchema for Policy {}

#[derive(Serialize, ToSchema)]
pub(crate) struct AddedSpeakerSample {
    pub id: Uuid,
    pub audio_id: Uuid,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ChunkAckType {
    ChunkAck,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ChunkAck {
    #[serde(rename = "type")]
    #[schema(inline)]
    pub kind: ChunkAckType,
    pub stream_id: u16,
    pub channel_index: u16,
    pub sequence_index: u64,
    pub watermark: u64,
    pub bytes_acked: u64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Conversation {
    #[schema(schema_with = crate::wire::free_form_object)]
    pub config: Value,
    pub id: Uuid,
    pub session_id: Uuid,
    #[schema(inline)]
    pub state: ConversationState,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedGrant {
    pub id: Uuid,
    pub token: String,
    pub user_ref: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedConversation {
    pub id: Uuid,
    pub session_id: Uuid,
    pub stream_url: String,
    pub session_stream_url: String,
    pub stop_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grant: Option<CreatedGrant>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedJob {
    pub id: Uuid,
    pub queue: String,
    pub priority: i16,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedSession {
    pub id: Uuid,
    pub recording_id: Uuid,
    pub stream_url: String,
    pub session_stream_url: String,
    #[schema(inline)]
    pub track_relationships: Vec<TrackRelationship>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedSpeaker {
    pub id: Uuid,
    pub external_id: String,
    #[schema(value_type = CandidateNames)]
    pub candidate_names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grant: Option<CreatedGrant>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedTtsResource {
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grant: Option<CreatedGrant>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedTurn {
    pub turn_id: Uuid,
    pub reply: String,
    pub audio_url: String,
}

#[derive(Serialize, Deserialize, ToSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WebhookEventType {
    #[serde(rename = "job.created")]
    JobCreated,
    #[serde(rename = "job.started")]
    JobStarted,
    #[serde(rename = "job.succeeded")]
    JobSucceeded,
    #[serde(rename = "job.failed")]
    JobFailed,
    #[serde(rename = "session.closed")]
    SessionClosed,
    #[serde(rename = "transcript.ready")]
    TranscriptReady,
    #[serde(rename = "spend.limit.updated")]
    SpendLimitUpdated,
    #[serde(rename = "spend.period.updated")]
    SpendPeriodUpdated,
    #[serde(rename = "spend.alerts.updated")]
    SpendAlertsUpdated,
    #[serde(rename = "spend.alert.triggered")]
    SpendAlertTriggered,
}

impl WebhookEventType {
    #[must_use]
    pub(crate) const fn as_str(&self) -> &'static str {
        match self {
            Self::JobCreated => "job.created",
            Self::JobStarted => "job.started",
            Self::JobSucceeded => "job.succeeded",
            Self::JobFailed => "job.failed",
            Self::SessionClosed => "session.closed",
            Self::TranscriptReady => "transcript.ready",
            Self::SpendLimitUpdated => "spend.limit.updated",
            Self::SpendPeriodUpdated => "spend.period.updated",
            Self::SpendAlertsUpdated => "spend.alerts.updated",
            Self::SpendAlertTriggered => "spend.alert.triggered",
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateWebhookEndpoint {
    #[schema(format = "uri")]
    pub url: String,
    #[schema(min_items = 1)]
    pub event_types: Vec<WebhookEventType>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WebhookEndpointStatus {
    Pending,
    Active,
    Disabled,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedWebhookEndpoint {
    pub id: Uuid,
    #[schema(format = "uri")]
    pub url: String,
    pub event_types: Vec<WebhookEventType>,
    #[schema(inline)]
    pub status: WebhookEndpointStatus,
    pub secret: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Job {
    pub id: Uuid,
    pub audio_id: Uuid,
    #[schema(inline)]
    pub status: JobStatus,
    #[schema(value_type = Value)]
    pub result: Value,
    #[schema(required = true)]
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobCreatedEventData {
    #[schema(min_length = 1)]
    pub job_id: String,
    #[schema(required = true, min_length = 1)]
    pub audio_id: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct JobEventData {
    #[schema(min_length = 1)]
    pub job_id: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionClosedEventData {
    #[schema(min_length = 1)]
    pub session_id: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranscriptReadyEventData {
    #[schema(min_length = 1)]
    pub transcript_id: String,
    #[schema(min_length = 1)]
    pub job_id: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WebhookEndpointVerificationData {
    #[schema(min_length = 1)]
    pub challenge: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpendLimitUpdatedEventData {
    #[schema(min_length = 1)]
    pub tenant_id: String,
    #[schema(required = true)]
    pub admin_limit_usd: Option<String>,
    #[schema(required = true)]
    pub tenant_limit_usd: Option<String>,
    #[schema(required = true)]
    pub effective_limit_usd: Option<String>,
    #[schema(min_length = 1)]
    pub next_reset_at: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpendPeriodUpdatedEventData {
    #[schema(min_length = 1)]
    pub tenant_id: String,
    #[schema(inline)]
    pub period_unit: sap_domain::ResetUnit,
    pub period_length: u32,
    #[schema(min_length = 1)]
    pub period_start: String,
    #[schema(min_length = 1)]
    pub next_reset_at: String,
    pub start_new_period_now: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BudgetAlertAmountEventData {
    #[schema(min_length = 1)]
    pub amount_usd: String,
    pub active: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpendAlertsUpdatedEventData {
    #[schema(min_length = 1)]
    pub tenant_id: String,
    #[schema(required = true)]
    pub effective_limit_usd: Option<String>,
    #[schema(min_length = 1)]
    pub current_spend_usd: String,
    #[schema(min_length = 1)]
    pub next_reset_at: String,
    pub alerts: Vec<BudgetAlertAmountEventData>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpendAlertTriggeredEventData {
    #[schema(min_length = 1)]
    pub tenant_id: String,
    #[schema(min_length = 1)]
    pub batch_id: String,
    #[schema(min_length = 1)]
    pub period_start: String,
    #[schema(min_length = 1)]
    pub next_reset_at: String,
    #[schema(min_length = 1)]
    pub current_spend_usd: String,
    #[schema(required = true)]
    pub effective_limit_usd: Option<String>,
    pub thresholds_usd: Vec<String>,
    pub limit_reached: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WebhookEventEnvelope {
    #[schema(min_length = 1)]
    pub id: String,
    #[schema(min_length = 1)]
    pub r#type: String,
    #[serde(rename = "createdAt")]
    #[schema(min_length = 1)]
    pub created_at: String,
    #[schema(value_type = Value)]
    pub data: Value,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct JobIds {
    pub job_ids: Vec<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct LiveTicket {
    pub ticket: String,
    pub url: String,
    pub operation: String,
    pub expires_in_seconds: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ModelFileDescriptor {
    pub name: String,
    pub url: String,
    pub sha256: String,
    pub media_type: String,
    #[schema(required = true)]
    pub size_bytes: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ModelDescriptor {
    pub id: String,
    pub name: String,
    pub version: String,
    pub languages: Vec<String>,
    pub detects_language: bool,
    #[schema(required = true)]
    pub memory_bytes: Option<i64>,
    #[schema(required = true)]
    pub license: Option<String>,
    #[schema(required = true)]
    pub attribution: Option<String>,
    pub files: Vec<ModelFileDescriptor>,
}

#[derive(Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
#[allow(dead_code)]
pub(crate) enum RollingCorrectionMode {
    WindowLifetime,
    TurnCount,
}

#[derive(Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RollingCorrectionConfig {
    pub enabled: bool,
    #[schema(nullable = false)]
    pub mode: Option<RollingCorrectionMode>,
    #[schema(minimum = 15, maximum = 900, default = 30)]
    pub window_lifetime_seconds: Option<i64>,
    #[schema(minimum = 5, maximum = 50)]
    pub turn_count: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ModelManifest {
    pub models: Vec<ModelDescriptor>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RecordingSummaryPart {
    pub stream_id: u16,
    pub channel_index: u16,
    #[schema(inline)]
    pub status: RecordingPartStatus,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RecordingSummary {
    pub id: Uuid,
    #[schema(inline)]
    pub source: RecordingSource,
    #[schema(required = true)]
    pub title: Option<String>,
    #[schema(inline)]
    pub status: RecordingStatus,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(inline)]
    pub parts: Vec<RecordingSummaryPart>,
    pub event_cursor: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RecordingPage {
    pub items: Vec<RecordingSummary>,
    #[schema(required = true)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RecordingPart {
    pub stream_id: u16,
    pub channel_index: u16,
    #[schema(inline)]
    pub status: RecordingPartStatus,
    #[schema(required = true)]
    pub audio_id: Option<Uuid>,
    #[schema(required = true)]
    pub job_id: Option<Uuid>,
    #[schema(required = true)]
    pub job_status: Option<String>,
    pub acked_chunks: i64,
    pub next_sequence: i64,
    pub bytes_acked: i64,
    pub revision: i64,
    #[schema(required = true)]
    pub transcript: Option<Transcript>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Recording {
    pub id: Uuid,
    #[schema(inline)]
    pub source: RecordingSource,
    #[schema(required = true)]
    pub title: Option<String>,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(inline)]
    pub status: RecordingStatus,
    pub session_id: Uuid,
    pub destination: String,
    pub media_type: String,
    #[schema(value_type = crate::wire::Policy)]
    pub policy: Value,
    #[schema(inline)]
    pub track_relationships: Vec<TrackRelationship>,
    #[schema(inline)]
    pub draft_mode: DraftMode,
    #[schema(required = true)]
    pub expected_size_bytes: Option<i64>,
    #[schema(required = true)]
    pub checksum_sha256: Option<String>,
    pub uploaded_bytes: i64,
    pub parts: Vec<RecordingPart>,
    #[schema(required = true)]
    pub provisional: Option<Transcript>,
    pub drafts: Vec<DraftAnnotation>,
    pub event_cursor: i64,
    pub stream_url: String,
    pub events_url: String,
    pub chunk_url: String,
    pub finalize_url: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedRecording {
    pub id: Uuid,
    #[schema(inline)]
    pub source: RecordingSource,
    #[schema(required = true)]
    pub title: Option<String>,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(inline)]
    pub status: RecordingStatus,
    pub session_id: Uuid,
    pub destination: String,
    pub media_type: String,
    #[schema(value_type = crate::wire::Policy)]
    pub policy: Value,
    #[schema(inline)]
    pub track_relationships: Vec<TrackRelationship>,
    #[schema(inline)]
    pub draft_mode: DraftMode,
    #[schema(required = true)]
    pub expected_size_bytes: Option<i64>,
    #[schema(required = true)]
    pub checksum_sha256: Option<String>,
    pub uploaded_bytes: i64,
    pub parts: Vec<RecordingPart>,
    #[schema(required = true)]
    pub provisional: Option<Transcript>,
    pub drafts: Vec<DraftAnnotation>,
    pub event_cursor: i64,
    pub stream_url: String,
    pub events_url: String,
    pub chunk_url: String,
    pub finalize_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub grant: Option<CreatedGrant>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RecordingEvent {
    pub id: i64,
    pub r#type: String,
    #[schema(schema_with = crate::wire::free_form_object)]
    pub data: Value,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RecordingEvents {
    pub event_cursor: i64,
    pub events: Vec<RecordingEvent>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RecordingTranscriptPart {
    pub stream_id: u16,
    pub channel_index: u16,
    #[schema(inline)]
    pub status: RecordingPartStatus,
    pub revision: i64,
    #[schema(required = true)]
    pub transcript: Option<Transcript>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RecordingTranscript {
    pub recording_id: Uuid,
    #[schema(inline)]
    pub status: RecordingStatus,
    pub parts: Vec<RecordingTranscriptPart>,
    #[schema(required = true)]
    pub provisional: Option<Transcript>,
    pub drafts: Vec<DraftAnnotation>,
    #[schema(required = true)]
    pub settings_version: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RedeliveredWebhook {
    pub id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RevokedGrant {
    pub revoked: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RotateWebhookSecretResult {
    pub secret: String,
    pub previous_secret_expires_in: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct Session {
    pub id: Uuid,
    pub destination: String,
    pub draft_mode: String,
    #[schema(inline)]
    pub status: SessionStatus,
    #[schema(required = true)]
    pub final_job_id: Option<Uuid>,
    #[schema(value_type = crate::wire::Policy, required = true)]
    pub policy: Value,
    #[schema(value_type = Option<crate::wire::RollingCorrectionConfig>, required = true)]
    pub rolling_correction: Option<Value>,
    #[schema(inline)]
    pub track_relationships: Vec<TrackRelationship>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SessionTranscriptEntry {
    #[schema(required = true)]
    pub stream_id: Option<u16>,
    #[schema(required = true)]
    pub channel_index: Option<u16>,
    pub transcript: Transcript,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SessionTranscript {
    pub session_id: Uuid,
    #[schema(inline)]
    pub status: SessionStatus,
    #[schema(required = true)]
    pub final_job_id: Option<Uuid>,
    #[schema(required = true)]
    pub transcript: Option<Transcript>,
    pub transcripts: Vec<SessionTranscriptEntry>,
    #[schema(required = true)]
    pub provisional: Option<Transcript>,
    #[schema(required = false)]
    pub provisional_transcripts: Vec<SessionTranscriptEntry>,
    #[schema(required = true)]
    pub settings_version: Option<i64>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TranscriptRevisionStatus {
    Final,
    Superseded,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct TranscriptRevision {
    pub stream_id: u16,
    pub channel_index: u16,
    pub revision: i64,
    #[schema(inline)]
    pub status: TranscriptRevisionStatus,
    pub transcript: Transcript,
    #[schema(format = "date-time")]
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct TranscriptRevisions {
    pub revisions: Vec<TranscriptRevision>,
    #[schema(required = true)]
    pub settings_version: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SpeakerSample {
    pub id: Uuid,
    pub audio_id: Uuid,
    pub media_type: String,
    pub size_bytes: i64,
}

#[derive(Serialize, ToSchema)]
#[schema(as = Speaker)]
pub(crate) struct SpeakerRecord {
    pub id: Uuid,
    pub external_id: String,
    #[schema(required = true)]
    pub display_name: Option<String>,
    #[schema(value_type = CandidateNames)]
    pub candidate_names: Vec<String>,
    #[schema(inline)]
    pub samples: Vec<SpeakerSample>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct UploadedAudio {
    pub id: Uuid,
    pub size_bytes: i64,
    pub recording_id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DnsChallenge {
    pub name: String,
    pub value: String,
    pub required: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct VerifiedWebhookEndpoint {
    #[schema(inline)]
    pub dns_challenge: DnsChallenge,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WebhookDeliveryStatus {
    Pending,
    Succeeded,
    Failed,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct WebhookDelivery {
    pub id: Uuid,
    pub event_id: Uuid,
    pub event_type: WebhookEventType,
    pub endpoint_id: Uuid,
    #[schema(inline)]
    pub status: WebhookDeliveryStatus,
    pub attempts: i64,
    #[schema(required = false)]
    pub last_status: Option<i64>,
    #[schema(required = false)]
    pub last_error: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct WebhookEndpoint {
    pub id: Uuid,
    #[schema(format = "uri")]
    pub url: String,
    pub event_types: Vec<WebhookEventType>,
    #[schema(inline)]
    pub status: WebhookEndpointStatus,
}

#[derive(Serialize, ToSchema)]
#[serde(transparent)]
pub(crate) struct WebhookEndpointList(pub Vec<WebhookEndpoint>);

#[derive(Serialize, ToSchema)]
#[serde(transparent)]
pub(crate) struct WebhookDeliveryList(pub Vec<WebhookDelivery>);

pub(crate) struct OpenApiDocument;

impl utoipa::PartialSchema for OpenApiDocument {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::AdditionalProperties;
        utoipa::openapi::ObjectBuilder::new()
            .additional_properties(Some(AdditionalProperties::FreeForm(true)))
            .into()
    }
}

impl ToSchema for OpenApiDocument {}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ModelAuditComplianceLevel {
    Local,
    Private,
    Baa,
    Open,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(crate) struct ModelAuditCompliance {
    #[schema(inline)]
    pub level: ModelAuditComplianceLevel,
    pub zero_retention: bool,
    pub allow_foreign_residency: bool,
    pub overridden: bool,
    #[schema(required = true)]
    pub override_reason_hash: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(crate) struct ModelAuditRecord {
    pub seq: i64,
    pub id: Uuid,
    pub event_id: Uuid,
    #[schema(required = true)]
    pub session_id: Option<Uuid>,
    #[schema(required = true)]
    pub job_id: Option<Uuid>,
    pub model_id: String,
    pub model_version: String,
    pub checksum: String,
    pub purpose: String,
    #[schema(inline)]
    pub compliance: ModelAuditCompliance,
    #[schema(required = true)]
    pub subject_hash: Option<String>,
    #[schema(schema_with = crate::wire::free_form_object)]
    pub parameters: Value,
    pub prev_hash: String,
    pub record_hash: String,
    #[schema(format = "date-time")]
    pub created_at: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(crate) struct ModelAuditRecordList {
    pub records: Vec<ModelAuditRecord>,
}

// Admin API types.

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTenant {
    pub name: String,
    #[serde(default)]
    #[schema(inline, nullable = false)]
    pub state: Option<TenantState>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedTenant {
    pub id: Uuid,
    pub state: TenantState,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct TenantInfo {
    pub id: Uuid,
    pub name: String,
    pub state: TenantState,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct TenantList {
    pub tenants: Vec<TenantInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateTenant {
    #[serde(default)]
    #[schema(inline, nullable = false)]
    pub state: Option<TenantState>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateTenantKey {
    #[serde(default)]
    #[schema(nullable = false)]
    pub role: Option<String>,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RotateKey {
    #[serde(default = "default_rotation_overlap")]
    pub overlap_seconds: i64,
}

fn default_rotation_overlap() -> i64 {
    3600
}

#[derive(Serialize, ToSchema)]
pub(crate) struct TenantApiKeyInfo {
    pub id: Uuid,
    pub principal_id: Uuid,
    pub role: String,
    pub scopes: Vec<String>,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct TenantApiKeyList {
    pub keys: Vec<TenantApiKeyInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ApiKeyInfo {
    pub id: Uuid,
    pub principal_id: Uuid,
    pub principal_kind: String,
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
    #[schema(required = true)]
    pub app_id: Option<Uuid>,
    pub role: String,
    pub scopes: Vec<String>,
    #[schema(required = true)]
    pub expires_at: Option<String>,
    #[schema(required = true)]
    pub revoked_at: Option<String>,
    pub created_at: String,
    #[schema(required = true)]
    pub last_used_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ApiKeyList {
    pub keys: Vec<ApiKeyInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateKey {
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminCredentialList {
    pub credentials: Vec<ApiKeyInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateAdminCredential {
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateAdminCredential {
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateApp {
    pub tenant_id: Uuid,
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedApp {
    pub id: Uuid,
    pub principal_id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AppInfo {
    pub id: Uuid,
    pub tenant_id: Uuid,
    #[schema(required = true)]
    pub principal_id: Option<Uuid>,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AppList {
    pub apps: Vec<AppInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateApp {
    pub name: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AdminKeyRole {
    Member,
    Viewer,
}

impl AdminKeyRole {
    #[must_use]
    pub(crate) const fn as_str(&self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateAppKey {
    pub role: AdminKeyRole,
    #[serde(default)]
    pub scopes: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AllowDestination {
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DestinationInfo {
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DestinationList {
    pub destinations: Vec<DestinationInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AllowSpeakerSource {
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SpeakerSourceInfo {
    pub name: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SpeakerSourceList {
    pub sources: Vec<SpeakerSourceInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
pub(crate) struct SpeakerSourceSelection {
    pub name: String,
    #[serde(default)]
    pub user_ids: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BindOidcIdentity {
    pub app_id: Uuid,
    pub issuer: String,
    pub subject: String,
    #[schema(inline)]
    pub role: AdminKeyRole,
    #[serde(default)]
    pub scopes: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BoundOidcIdentity {
    pub id: Uuid,
    pub principal_id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct OidcIdentityInfo {
    pub id: Uuid,
    pub principal_id: Uuid,
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
    #[schema(required = true)]
    pub app_id: Option<Uuid>,
    pub issuer: String,
    pub role: String,
    pub scopes: Vec<String>,
    #[schema(required = true)]
    pub disabled_at: Option<String>,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct OidcIdentityList {
    pub identities: Vec<OidcIdentityInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateOidcIdentity {
    #[serde(default)]
    #[schema(inline, nullable = false)]
    pub role: Option<AdminKeyRole>,
    #[serde(default)]
    pub scopes: Option<Vec<String>>,
    #[serde(default)]
    pub disabled: Option<bool>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetQuota {
    pub tenant_id: Uuid,
    #[serde(default)]
    pub app_id: Option<Uuid>,
    #[serde(default)]
    pub user_ref: Option<String>,
    pub dimension: String,
    pub limit_value: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct QuotaPolicyInfo {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub scope_kind: String,
    #[schema(required = true)]
    pub app_id: Option<Uuid>,
    pub dimension: String,
    pub limit_value: i64,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct QuotaPolicyList {
    pub policies: Vec<QuotaPolicyInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(required = false)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateQuota {
    pub limit_value: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedKey {
    pub id: Uuid,
    pub key: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct RevokedKey {
    pub revoked: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct DeletedResource {
    pub deleted: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AllowedDestination {
    pub allowed: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AllowedSpeakerSource {
    pub allowed: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct QuotaUpdated {
    pub updated: bool,
    pub id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminAuditItem {
    pub id: i64,
    pub action: String,
    pub target_type: String,
    pub target_id: String,
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
    #[schema(required = true)]
    pub actor_principal_id: Option<Uuid>,
    #[schema(required = true)]
    pub actor_key_id: Option<Uuid>,
    #[schema(required = true)]
    pub reported_actor: Option<String>,
    #[schema(value_type = Value)]
    pub before: Value,
    #[schema(value_type = Value)]
    pub after: Value,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminAuditList {
    pub items: Vec<AdminAuditItem>,
    #[schema(required = true)]
    pub next_cursor: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelAuditCompliance {
    pub level: String,
    pub zero_retention: bool,
    pub allow_foreign_residency: bool,
    pub overridden: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelAuditItem {
    pub seq: i64,
    pub id: Uuid,
    pub event_id: Uuid,
    pub tenant_id: Uuid,
    pub app_id: Uuid,
    #[schema(required = true)]
    pub session_id: Option<Uuid>,
    #[schema(required = true)]
    pub job_id: Option<Uuid>,
    pub model_id: String,
    pub model_version: String,
    pub checksum: String,
    pub purpose: String,
    pub compliance: AdminModelAuditCompliance,
    #[schema(value_type = Value)]
    pub parameters: Value,
    pub prev_hash: String,
    pub record_hash: String,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelAuditList {
    pub items: Vec<AdminModelAuditItem>,
    #[schema(required = true)]
    pub next_cursor: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminSettingsCurrent {
    pub version: i64,
    #[schema(value_type = Value)]
    pub settings: Value,
    pub locked: Vec<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdminSettingsPreviewRequest {
    #[schema(value_type = Value)]
    pub settings: Value,
    #[serde(default)]
    #[schema(nullable = false)]
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdminSettingsSaveRequest {
    pub expected_version: i64,
    pub reason: String,
    #[schema(value_type = Value)]
    pub settings: Value,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdminSettingsRestoreRequest {
    pub expected_version: i64,
    pub reason: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminSettingsVersion {
    pub version: i64,
    #[schema(value_type = Value)]
    pub after: Value,
    #[schema(value_type = Value)]
    pub before: Value,
    pub author: String,
    pub reason: String,
    #[schema(value_type = Value)]
    pub validation: Value,
    #[schema(required = true)]
    pub restored_from: Option<i64>,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminSettingsHistory {
    pub versions: Vec<AdminSettingsVersion>,
    #[schema(required = true)]
    pub next_cursor: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminSettingsSaved {
    pub version: i64,
    #[schema(value_type = Value)]
    pub settings: Value,
    #[schema(value_type = Value)]
    pub validation: Value,
    pub applied: bool,
    #[schema(required = true)]
    pub apply_error: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminSettingsExport {
    pub version: i64,
    pub toml: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminSettingsNodeStatus {
    pub node_id: String,
    pub role: String,
    pub applied_version: i64,
    pub last_good_version: i64,
    #[schema(required = true)]
    pub last_error: Option<String>,
    pub reported_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminSettingsAlert {
    pub id: i64,
    pub node_id: String,
    pub attempted_version: i64,
    pub last_good_version: i64,
    pub error: String,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminSettingsStatus {
    pub applied_version: i64,
    pub nodes: Vec<AdminSettingsNodeStatus>,
    pub alerts: Vec<AdminSettingsAlert>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdminTenantSettingsRequest {
    #[serde(default)]
    pub limits: Option<BTreeMap<String, i64>>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub spend_reset_period: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub markup_bps: Option<i32>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub compliance_level: Option<String>,
    #[serde(default)]
    pub allowed_models: Option<Vec<String>>,
    #[serde(default)]
    pub retention: Option<BTreeMap<String, u64>>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub reason: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminTenantSettings {
    pub tenant_id: Uuid,
    pub limits: BTreeMap<String, i64>,
    #[schema(required = true)]
    pub spend_reset_period: Option<String>,
    #[schema(required = true)]
    pub markup_bps: Option<i32>,
    #[schema(required = true)]
    pub compliance_level: Option<String>,
    pub allowed_models: Vec<String>,
    pub retention: BTreeMap<String, u64>,
    #[schema(required = true)]
    pub reason: Option<String>,
    #[schema(required = true)]
    pub updated_by: Option<String>,
    pub updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminEmailStats {
    pub configured: bool,
    #[schema(required = true)]
    pub backend: Option<String>,
    pub rows: Vec<AdminEmailStatsRow>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminEmailStatsRow {
    pub message_type: String,
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
    pub total: i64,
    pub pending: i64,
    pub sent: i64,
    pub failed: i64,
    pub blocked: i64,
    pub attempts: i64,
    pub bounced: i64,
    pub complained: i64,
    pub cost_usd: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminEmailSuppression {
    pub address_hash: String,
    pub reason: String,
    #[schema(required = true)]
    pub provider_message_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    #[schema(required = true)]
    pub cleared_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminEmailSuppressionList {
    pub suppressions: Vec<AdminEmailSuppression>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SpendPeriodInfo {
    pub length: u32,
    #[schema(inline)]
    pub unit: sap_domain::ResetUnit,
    pub start_date: String,
    pub period_start: String,
    pub next_reset_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct PendingSpendPeriodInfo {
    pub length: u32,
    #[schema(inline)]
    pub unit: sap_domain::ResetUnit,
    pub start_date: String,
    pub effective_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SpendLimitInfo {
    pub tenant_id: Uuid,
    #[schema(required = true)]
    pub admin_limit_usd: Option<String>,
    #[schema(required = true)]
    pub tenant_limit_usd: Option<String>,
    #[schema(required = true)]
    pub effective_limit_usd: Option<String>,
    pub current_spend_usd: String,
    pub reserved_spend_usd: String,
    pub period: SpendPeriodInfo,
    #[schema(required = true)]
    pub pending_period: Option<PendingSpendPeriodInfo>,
    pub updated_at: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetSpendLimitRequest {
    #[serde(default)]
    #[schema(required = true)]
    pub limit_usd: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub reason: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetSpendPeriodRequest {
    #[schema(inline)]
    pub unit: sap_domain::ResetUnit,
    #[schema(minimum = 1, maximum = 10000)]
    pub length: u32,
    #[serde(default)]
    #[schema(nullable = false)]
    pub start_date: Option<String>,
    #[serde(default)]
    pub start_new_period_now: bool,
    #[serde(default)]
    #[schema(nullable = false)]
    pub reason: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct SpendDefaultsInfo {
    #[schema(required = true)]
    pub admin_limit_usd: Option<String>,
    #[schema(required = true)]
    pub tenant_limit_usd: Option<String>,
    #[schema(inline)]
    pub period_unit: sap_domain::ResetUnit,
    pub period_length: u32,
    pub period_start_date: String,
    pub alert_amounts_usd: Vec<String>,
    pub updated_at: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct UpdateSpendDefaultsRequest {
    #[serde(default)]
    #[schema(required = true)]
    pub admin_limit_usd: Option<String>,
    #[serde(default)]
    #[schema(required = true)]
    pub tenant_limit_usd: Option<String>,
    #[schema(inline)]
    pub period_unit: sap_domain::ResetUnit,
    #[schema(minimum = 1, maximum = 10000)]
    pub period_length: u32,
    #[serde(default)]
    #[schema(nullable = false)]
    pub period_start_date: Option<String>,
    #[serde(default)]
    pub alert_amounts_usd: Option<Vec<String>>,
    #[serde(default)]
    pub apply_to_existing: bool,
    #[serde(default)]
    #[schema(nullable = false)]
    pub reason: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BudgetAlertAmountInfo {
    pub amount_usd: String,
    pub active: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BudgetAlertsInfo {
    pub tenant_id: Uuid,
    #[schema(required = true)]
    pub admin_limit_usd: Option<String>,
    #[schema(required = true)]
    pub tenant_limit_usd: Option<String>,
    #[schema(required = true)]
    pub effective_limit_usd: Option<String>,
    pub current_spend_usd: String,
    pub reserved_spend_usd: String,
    pub period: SpendPeriodInfo,
    pub alerts: Vec<BudgetAlertAmountInfo>,
    pub updated_at: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetBudgetAlertsRequest {
    pub alert_amounts_usd: Vec<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub reason: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BudgetAlertHistoryItem {
    pub id: Uuid,
    pub batch_id: Uuid,
    pub tenant_id: Uuid,
    pub kind: String,
    #[schema(required = true)]
    pub threshold_usd: Option<String>,
    pub current_spend_usd: String,
    #[schema(required = true)]
    pub limit_usd: Option<String>,
    pub period_start: String,
    pub triggered_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct BudgetAlertHistory {
    pub items: Vec<BudgetAlertHistoryItem>,
}

pub(crate) struct BinaryBody;

impl utoipa::PartialSchema for BinaryBody {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        utoipa::openapi::schema::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::Type::String)
            .format(Some(utoipa::openapi::schema::SchemaFormat::KnownFormat(
                utoipa::openapi::schema::KnownFormat::Binary,
            )))
            .into()
    }
}

impl ToSchema for BinaryBody {}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum GrantRole {
    Member,
    Viewer,
}

impl GrantRole {
    #[must_use]
    pub(crate) const fn as_str(&self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RecordingTicketOperation {
    Stream,
    Events,
    Upload,
    Download,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ConversationTicketOperation {
    Stream,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "resource_kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CreateLiveTicket {
    Recording {
        resource_id: Uuid,
        operation: RecordingTicketOperation,
        #[serde(default)]
        user_ref: Option<String>,
    },
    Conversation {
        resource_id: Uuid,
        operation: ConversationTicketOperation,
        #[serde(default)]
        user_ref: Option<String>,
    },
}

impl utoipa::PartialSchema for CreateLiveTicket {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{
            AdditionalProperties, ObjectBuilder, OneOfBuilder, Schema, SchemaType, Type,
        };
        let nullable_string = [Type::String, Type::Null]
            .into_iter()
            .collect::<SchemaType>();
        let recording = ObjectBuilder::new()
            .schema_type(Type::Object)
            .additional_properties(Some(AdditionalProperties::FreeForm(false)))
            .property(
                "resource_kind",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .enum_values(Some(["recording"])),
            )
            .property(
                "resource_id",
                ObjectBuilder::new().schema_type(Type::String).format(Some(
                    utoipa::openapi::schema::SchemaFormat::KnownFormat(
                        utoipa::openapi::schema::KnownFormat::Uuid,
                    ),
                )),
            )
            .property(
                "operation",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .enum_values(Some(["stream", "events", "upload", "download"])),
            )
            .property(
                "user_ref",
                ObjectBuilder::new()
                    .schema_type(nullable_string.clone())
                    .min_length(Some(1))
                    .max_length(Some(512)),
            )
            .required("resource_kind")
            .required("resource_id")
            .required("operation")
            .build();
        let conversation = ObjectBuilder::new()
            .schema_type(Type::Object)
            .additional_properties(Some(AdditionalProperties::FreeForm(false)))
            .property(
                "resource_kind",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .enum_values(Some(["conversation"])),
            )
            .property(
                "resource_id",
                ObjectBuilder::new().schema_type(Type::String).format(Some(
                    utoipa::openapi::schema::SchemaFormat::KnownFormat(
                        utoipa::openapi::schema::KnownFormat::Uuid,
                    ),
                )),
            )
            .property(
                "operation",
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .enum_values(Some(["stream"])),
            )
            .property(
                "user_ref",
                ObjectBuilder::new()
                    .schema_type(nullable_string.clone())
                    .min_length(Some(1))
                    .max_length(Some(512)),
            )
            .required("resource_kind")
            .required("resource_id")
            .required("operation")
            .build();
        utoipa::openapi::RefOr::T(Schema::OneOf(
            OneOfBuilder::new()
                .item(Schema::Object(recording))
                .item(Schema::Object(conversation))
                .build(),
        ))
    }
}

impl ToSchema for CreateLiveTicket {}

#[derive(utoipa::IntoParams)]
#[into_params(parameter_in = Header)]
pub(crate) struct IdempotencyKeyHeader {
    #[allow(dead_code)]
    #[param(rename = "Idempotency-Key", max_length = 255, nullable = false)]
    pub idempotency_key: Option<String>,
}

// Admin operations API types.

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdminModelLifecycleRequest {
    pub manifest: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelLifecycleResult {
    pub model_id: String,
    pub active_version: String,
    pub active_checksum: String,
    #[schema(required = true)]
    pub retired_version: Option<String>,
    #[schema(required = true)]
    pub retired_checksum: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminJobModel {
    pub model_id: String,
    pub model_version: String,
    pub checksum: String,
    pub purpose: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminJobInfo {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub app_id: Uuid,
    #[schema(required = true)]
    pub session_id: Option<Uuid>,
    #[schema(required = true)]
    pub audio_id: Option<Uuid>,
    pub status: String,
    pub queue: String,
    pub priority: i32,
    #[schema(required = true)]
    pub error_code: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminJobDetail {
    pub id: Uuid,
    pub tenant_id: Uuid,
    pub app_id: Uuid,
    #[schema(required = true)]
    pub session_id: Option<Uuid>,
    #[schema(required = true)]
    pub audio_id: Option<Uuid>,
    pub status: String,
    pub queue: String,
    pub priority: i32,
    #[schema(required = true)]
    pub error_code: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub models: Vec<AdminJobModel>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminJobList {
    pub jobs: Vec<AdminJobInfo>,
    #[schema(required = true)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminWorkQueue {
    pub queue: String,
    pub pending: i64,
    pub leased: i64,
    pub succeeded: i64,
    pub failed: i64,
    #[schema(required = true)]
    pub oldest_pending_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminWorkQueueList {
    pub queues: Vec<AdminWorkQueue>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminWorkerInfo {
    pub worker_id: String,
    pub active_leases: i64,
    pub queues: Vec<String>,
    pub kinds: Vec<String>,
    #[schema(required = true)]
    pub oldest_lease_expires_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminWorkerList {
    pub workers: Vec<AdminWorkerInfo>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelInfo {
    pub model_id: String,
    #[schema(required = true)]
    pub active_version: Option<String>,
    #[schema(required = true)]
    pub active_checksum: Option<String>,
    #[schema(required = true)]
    pub spdx: Option<String>,
    #[schema(required = true)]
    pub commercial_use: Option<String>,
    #[schema(required = true)]
    pub backend: Option<String>,
    #[schema(required = true)]
    pub compliance_level: Option<String>,
    pub versions: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelList {
    pub models: Vec<AdminModelInfo>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelVersionInfo {
    pub model_id: String,
    pub model_version: String,
    pub checksum: String,
    pub active: bool,
    pub activated_at: String,
    #[schema(required = true)]
    pub retired_at: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelVersionList {
    pub versions: Vec<AdminModelVersionInfo>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdminModelEvaluationMetric {
    pub slot: String,
    #[schema(required = true)]
    #[serde(default)]
    pub candidate: Option<f64>,
    #[schema(required = true)]
    #[serde(default)]
    pub current: Option<f64>,
    pub passed: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelEvaluationInfo {
    pub id: Uuid,
    pub model_id: String,
    pub model_version: String,
    pub checksum: String,
    pub golden_version: String,
    pub golden_commit: String,
    pub split: String,
    pub candidate_system: String,
    pub current_system: String,
    pub passed: bool,
    pub missing_items: i64,
    pub failed_metrics: i64,
    pub metrics: Vec<AdminModelEvaluationMetric>,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelEvaluationList {
    pub evaluations: Vec<AdminModelEvaluationInfo>,
    #[schema(required = true)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateModelEvaluation {
    pub model_id: String,
    pub model_version: String,
    pub checksum: String,
    pub golden_version: String,
    pub golden_commit: String,
    pub split: String,
    pub candidate_system: String,
    pub current_system: String,
    pub passed: bool,
    #[serde(default)]
    pub missing_items: i64,
    pub metrics: Vec<AdminModelEvaluationMetric>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct CreatedModelEvaluation {
    pub id: Uuid,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelShadowResult {
    pub id: Uuid,
    pub model_id: String,
    pub model_version: String,
    pub checksum: String,
    #[schema(required = true)]
    pub session_id: Option<Uuid>,
    #[schema(required = true)]
    pub job_id: Option<Uuid>,
    pub outcome: String,
    #[schema(required = true)]
    pub error_code: Option<String>,
    pub latency_ms: i64,
    #[schema(required = true)]
    pub utterances: Option<i32>,
    pub created_at: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminModelShadowResultList {
    pub results: Vec<AdminModelShadowResult>,
    #[schema(required = true)]
    pub next_cursor: Option<Uuid>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminClusterGpu {
    pub name: String,
    pub memory_mb: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminClusterModelKey {
    pub model_id: String,
    pub model_version: String,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminClusterNode {
    pub node_id: String,
    pub healthy: bool,
    pub draining: bool,
    #[schema(required = true)]
    pub zone: Option<String>,
    pub cpu_cores: i64,
    pub memory_mb: i64,
    pub gpus: Vec<AdminClusterGpu>,
    pub active_requests: i64,
    pub queued_requests: i64,
    pub loaded_models: Vec<AdminClusterModelKey>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminClusterFreeSlots {
    pub kind: String,
    pub free: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminClusterModelMetrics {
    pub model_id: String,
    pub model_version: String,
    pub copies: i64,
    pub loaded_copies: i64,
    pub refused_work: i64,
    pub moves: i64,
    pub free_slots: Vec<AdminClusterFreeSlots>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminClusterState {
    pub enabled: bool,
    #[schema(required = true)]
    pub local_node: Option<String>,
    pub nodes: Vec<AdminClusterNode>,
    pub unplaced_models: Vec<AdminClusterModelKey>,
    pub models: Vec<AdminClusterModelMetrics>,
}

// Admin reporting API types.

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminReportIndicators {
    pub estimated: bool,
    pub unpriced: bool,
    pub settling: bool,
    pub unpriced_records: i64,
    pub provisional_records: i64,
    pub estimated_records: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminUsageRow {
    pub bucket_start: String,
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
    #[schema(required = true)]
    pub app_id: Option<Uuid>,
    #[schema(required = true)]
    pub user_id: Option<Uuid>,
    #[schema(required = true)]
    pub recording_id: Option<Uuid>,
    #[schema(required = true)]
    pub model: Option<String>,
    #[schema(required = true)]
    pub machine: Option<String>,
    #[schema(required = true)]
    pub resource_type: Option<String>,
    pub operation: String,
    pub dimension: String,
    pub billable: bool,
    #[schema(required = true)]
    pub overhead_cause: Option<String>,
    pub amount: f64,
    pub measured_amount: f64,
    pub estimated_amount: f64,
    pub record_count: i64,
    pub estimated: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminUsageReport {
    #[schema(required = true)]
    pub from: Option<String>,
    #[schema(required = true)]
    pub to: Option<String>,
    pub step: String,
    pub group_by: Vec<String>,
    pub rows: Vec<AdminUsageRow>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
    pub indicators: AdminReportIndicators,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminCostRow {
    pub bucket_start: String,
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
    #[schema(required = true)]
    pub app_id: Option<Uuid>,
    #[schema(required = true)]
    pub user_id: Option<Uuid>,
    #[schema(required = true)]
    pub recording_id: Option<Uuid>,
    #[schema(required = true)]
    pub model: Option<String>,
    #[schema(required = true)]
    pub machine: Option<String>,
    #[schema(required = true)]
    pub resource_type: Option<String>,
    #[schema(required = true)]
    pub category: Option<String>,
    #[schema(required = true)]
    pub billing_class: Option<String>,
    #[schema(required = true)]
    pub overhead_cause: Option<String>,
    #[schema(required = true)]
    pub operation: Option<String>,
    #[schema(required = true)]
    pub dimension: Option<String>,
    pub raw_cost_usd: String,
    pub markup_usd: String,
    pub tenant_price_usd: String,
    pub attributed_raw_cost_usd: String,
    pub overhead_raw_cost_usd: String,
    pub idle_raw_cost_usd: String,
    pub record_count: i64,
    pub unpriced_records: i64,
    pub provisional_records: i64,
    pub estimated_records: i64,
    pub estimated: bool,
    pub unpriced: bool,
    pub settling: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminCostTotals {
    pub raw_cost_usd: String,
    pub markup_usd: String,
    pub tenant_price_usd: String,
    pub attributed_raw_cost_usd: String,
    pub overhead_raw_cost_usd: String,
    pub idle_raw_cost_usd: String,
    pub record_count: i64,
    pub unpriced_records: i64,
    pub provisional_records: i64,
    pub estimated_records: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminCostReport {
    #[schema(required = true)]
    pub from: Option<String>,
    #[schema(required = true)]
    pub to: Option<String>,
    pub step: String,
    pub group_by: Vec<String>,
    pub rows: Vec<AdminCostRow>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
    pub totals: AdminCostTotals,
    pub indicators: AdminReportIndicators,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminMachineCostRow {
    pub machine: String,
    pub attributed_seconds: f64,
    pub idle_seconds: f64,
    pub uptime_seconds: f64,
    pub utilization: f64,
    pub raw_cost_usd: String,
    pub markup_usd: String,
    pub tenant_price_usd: String,
    pub attributed_raw_cost_usd: String,
    pub overhead_raw_cost_usd: String,
    pub idle_raw_cost_usd: String,
    pub record_count: i64,
    pub unpriced_records: i64,
    pub provisional_records: i64,
    pub estimated_records: i64,
    pub estimated: bool,
    pub unpriced: bool,
    pub settling: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminMachineCostReport {
    #[schema(required = true)]
    pub from: Option<String>,
    #[schema(required = true)]
    pub to: Option<String>,
    pub rows: Vec<AdminMachineCostRow>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
    pub totals: AdminCostTotals,
    pub indicators: AdminReportIndicators,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminOverheadRow {
    pub cause: String,
    #[schema(required = true)]
    pub tenant_id: Option<Uuid>,
    pub raw_cost_usd: String,
    pub markup_usd: String,
    pub tenant_price_usd: String,
    pub record_count: i64,
    pub unpriced_records: i64,
    pub provisional_records: i64,
    pub estimated_records: i64,
    pub estimated: bool,
    pub unpriced: bool,
    pub settling: bool,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminOverheadReport {
    #[schema(required = true)]
    pub from: Option<String>,
    #[schema(required = true)]
    pub to: Option<String>,
    pub rows: Vec<AdminOverheadRow>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
    pub totals: AdminCostTotals,
    pub indicators: AdminReportIndicators,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminPerformanceThroughputRow {
    #[schema(required = true)]
    pub bucket_start: Option<String>,
    pub metric: String,
    pub service_name: String,
    pub service_role: String,
    #[schema(required = true)]
    pub operation: Option<String>,
    #[schema(required = true)]
    pub model: Option<String>,
    #[schema(required = true)]
    pub queue: Option<String>,
    #[schema(required = true)]
    pub work_kind: Option<String>,
    #[schema(required = true)]
    pub route: Option<String>,
    pub count: i64,
    pub total: f64,
    #[schema(required = true)]
    pub average: Option<f64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminPerformanceLatencyRow {
    #[schema(required = true)]
    pub bucket_start: Option<String>,
    pub metric: String,
    pub service_name: String,
    pub service_role: String,
    #[schema(required = true)]
    pub operation: Option<String>,
    #[schema(required = true)]
    pub model: Option<String>,
    #[schema(required = true)]
    pub queue: Option<String>,
    #[schema(required = true)]
    pub work_kind: Option<String>,
    #[schema(required = true)]
    pub route: Option<String>,
    #[schema(required = true)]
    pub stage: Option<String>,
    #[schema(required = true)]
    pub status: Option<String>,
    pub count: i64,
    pub average_seconds: f64,
    pub p50_seconds: f64,
    pub p90_seconds: f64,
    pub p95_seconds: f64,
    pub p99_seconds: f64,
    pub max_seconds: f64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminPerformanceErrorRow {
    #[schema(required = true)]
    pub bucket_start: Option<String>,
    pub metric: String,
    pub service_name: String,
    pub service_role: String,
    #[schema(required = true)]
    pub operation: Option<String>,
    #[schema(required = true)]
    pub model: Option<String>,
    #[schema(required = true)]
    pub queue: Option<String>,
    #[schema(required = true)]
    pub work_kind: Option<String>,
    #[schema(required = true)]
    pub route: Option<String>,
    #[schema(required = true)]
    pub method: Option<String>,
    #[schema(required = true)]
    pub status_code: Option<String>,
    #[schema(required = true)]
    pub error_type: Option<String>,
    pub count: f64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminPerformanceQueueDepth {
    pub queue: String,
    pub work_kind: String,
    pub pending: i64,
    pub leased: i64,
    #[schema(required = true)]
    pub oldest_pending_seconds: Option<f64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminPerformanceMachine {
    pub machine_id: String,
    pub service_name: String,
    pub service_role: String,
    pub instance_type: String,
    pub uptime_seconds: f64,
    pub gpu_device_share: f64,
    pub cpu_count: i64,
    pub memory_bytes: i64,
    pub gpu_count: i64,
    pub gpu_memory_mb: f64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminPerformanceCapacity {
    pub queues: Vec<AdminPerformanceQueueDepth>,
    pub machines: Vec<AdminPerformanceMachine>,
    pub active_workers: i64,
    pub active_leases: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AdminPerformanceReport {
    #[schema(required = true)]
    pub from: Option<String>,
    #[schema(required = true)]
    pub to: Option<String>,
    #[schema(required = true)]
    pub step: Option<String>,
    pub throughput: Vec<AdminPerformanceThroughputRow>,
    pub latency: Vec<AdminPerformanceLatencyRow>,
    pub queue_delay: Vec<AdminPerformanceLatencyRow>,
    pub errors: Vec<AdminPerformanceErrorRow>,
    pub capacity: AdminPerformanceCapacity,
    pub indicators: AdminReportIndicators,
}
