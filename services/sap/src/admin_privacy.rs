//! Admin privacy allowlist and audit sanitisers.

use serde_json::{Map, Value};

/// Response schema fields approved for admin API responses.
///
/// Any new admin response schema or field must be added here after checking it
/// cannot expose tenant content or personal data.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const ADMIN_RESPONSE_FIELDS: &[(&str, &[&str])] = &[
    (
        "AdminAuditItem",
        &[
            "id",
            "action",
            "target_type",
            "target_id",
            "tenant_id",
            "actor_principal_id",
            "actor_key_id",
            "reported_actor",
            "before",
            "after",
            "created_at",
        ],
    ),
    ("AdminAuditList", &["items", "next_cursor"]),
    ("AdminCredentialList", &["credentials", "next_cursor"]),
    (
        "AdminModelAuditCompliance",
        &[
            "level",
            "zero_retention",
            "allow_foreign_residency",
            "overridden",
        ],
    ),
    (
        "AdminModelAuditItem",
        &[
            "seq",
            "id",
            "event_id",
            "tenant_id",
            "app_id",
            "session_id",
            "job_id",
            "model_id",
            "model_version",
            "checksum",
            "purpose",
            "compliance",
            "parameters",
            "prev_hash",
            "record_hash",
            "created_at",
        ],
    ),
    ("AdminModelAuditList", &["items", "next_cursor"]),
    (
        "ApiKeyInfo",
        &[
            "id",
            "principal_id",
            "principal_kind",
            "tenant_id",
            "app_id",
            "role",
            "scopes",
            "expires_at",
            "revoked_at",
            "created_at",
            "last_used_at",
        ],
    ),
    ("ApiKeyList", &["keys", "next_cursor"]),
    ("AllowedDestination", &["allowed"]),
    ("AllowedSpeakerSource", &["allowed"]),
    (
        "AppInfo",
        &["id", "tenant_id", "principal_id", "created_at"],
    ),
    ("AppList", &["apps", "next_cursor"]),
    ("BoundOidcIdentity", &["id", "principal_id"]),
    ("CreatedApp", &["id", "principal_id"]),
    ("CreatedKey", &["id", "key"]),
    ("CreatedTenant", &["id", "state"]),
    ("CreatedTenantInvite", &["invite", "token"]),
    (
        "TenantInviteInfo",
        &[
            "id",
            "status",
            "preset_limits",
            "preset_spend_limit_usd",
            "preset_markup_bps",
            "preset_compliance_level",
            "expires_at",
            "revoked_at",
            "consumed_at",
            "consumed_tenant_id",
            "created_at",
        ],
    ),
    ("TenantInviteList", &["invites", "next_cursor"]),
    ("DeletedResource", &["deleted"]),
    ("DestinationInfo", &["name"]),
    ("DestinationList", &["destinations", "next_cursor"]),
    (
        "OidcIdentityInfo",
        &[
            "id",
            "principal_id",
            "tenant_id",
            "app_id",
            "issuer",
            "role",
            "scopes",
            "disabled_at",
            "created_at",
        ],
    ),
    ("OidcIdentityList", &["identities", "next_cursor"]),
    (
        "QuotaPolicyInfo",
        &[
            "id",
            "tenant_id",
            "scope_kind",
            "app_id",
            "dimension",
            "limit_value",
            "created_at",
        ],
    ),
    ("QuotaPolicyList", &["policies", "next_cursor"]),
    ("QuotaUpdated", &["updated", "id"]),
    ("RevokedKey", &["revoked"]),
    ("SpeakerSourceInfo", &["name"]),
    ("SpeakerSourceList", &["sources", "next_cursor"]),
    (
        "TenantApiKeyInfo",
        &[
            "id",
            "principal_id",
            "role",
            "scopes",
            "expires_at",
            "revoked_at",
            "created_at",
            "last_used_at",
        ],
    ),
    (
        "OAuthClientKeyInfo",
        &[
            "id",
            "kid",
            "alg",
            "jwk",
            "expires_at",
            "revoked_at",
            "created_at",
        ],
    ),
    (
        "OAuthClientInfo",
        &[
            "id",
            "tenant_id",
            "app_id",
            "name",
            "client_type",
            "allowed_scopes",
            "allowed_algorithms",
            "jwks_url",
            "workload_issuer",
            "workload_audience",
            "workload_subject_patterns",
            "aws_role_arn",
            "keys",
            "registration_source",
            "registration_token_id",
            "metadata_document_url",
            "expires_at",
            "last_used_at",
            "created_at",
            "revoked_at",
        ],
    ),
    ("CreatedOAuthClient", &["client", "secret"]),
    ("OAuthClientList", &["clients"]),
    ("RotatedOAuthClient", &["client", "secret", "key"]),
    ("RevokedOAuthClient", &["revoked"]),
    (
        "AdminSettingsAlert",
        &[
            "id",
            "node_id",
            "attempted_version",
            "last_good_version",
            "error",
            "created_at",
        ],
    ),
    ("AdminSettingsCurrent", &["version", "settings", "locked"]),
    ("AdminSettingsExport", &["version", "toml"]),
    ("AdminSettingsHistory", &["versions", "next_cursor"]),
    (
        "AdminSettingsNodeStatus",
        &[
            "node_id",
            "role",
            "applied_version",
            "last_good_version",
            "last_error",
            "reported_at",
        ],
    ),
    (
        "AdminSettingsSaved",
        &[
            "version",
            "settings",
            "validation",
            "applied",
            "apply_error",
        ],
    ),
    (
        "AdminSettingsStatus",
        &["applied_version", "nodes", "alerts"],
    ),
    (
        "AdminSettingsVersion",
        &[
            "version",
            "after",
            "before",
            "author",
            "reason",
            "validation",
            "restored_from",
            "created_at",
        ],
    ),
    (
        "AdminTenantSettings",
        &[
            "tenant_id",
            "limits",
            "spend_reset_period",
            "markup_bps",
            "compliance_level",
            "allowed_models",
            "retention",
            "reason",
            "updated_by",
            "updated_at",
        ],
    ),
    (
        "DangerousChange",
        &["loosens_compliance", "shortens_audit_retention"],
    ),
    ("SettingChange", &["key", "before", "after", "locked"]),
    (
        "ValidationOutcome",
        &["valid", "errors", "warnings", "changes", "dangerous"],
    ),
    (
        "TenantApiKeyInfo",
        &[
            "id",
            "principal_id",
            "role",
            "scopes",
            "expires_at",
            "revoked_at",
            "created_at",
            "last_used_at",
        ],
    ),
    ("TenantApiKeyList", &["keys", "next_cursor"]),
    (
        "TenantInfo",
        &["id", "name", "state", "created_at", "updated_at"],
    ),
    ("TenantList", &["tenants", "next_cursor"]),
    (
        "AdminJobModel",
        &["model_id", "model_version", "checksum", "purpose"],
    ),
    (
        "AdminJobInfo",
        &[
            "id",
            "tenant_id",
            "app_id",
            "session_id",
            "audio_id",
            "status",
            "queue",
            "priority",
            "error_code",
            "created_at",
            "updated_at",
        ],
    ),
    (
        "AdminJobDetail",
        &[
            "id",
            "tenant_id",
            "app_id",
            "session_id",
            "audio_id",
            "status",
            "queue",
            "priority",
            "error_code",
            "created_at",
            "updated_at",
            "models",
        ],
    ),
    ("AdminJobList", &["jobs", "next_cursor"]),
    (
        "AdminWorkQueue",
        &[
            "queue",
            "pending",
            "leased",
            "succeeded",
            "failed",
            "oldest_pending_at",
        ],
    ),
    ("AdminWorkQueueList", &["queues"]),
    (
        "AdminWorkerInfo",
        &[
            "worker_id",
            "active_leases",
            "queues",
            "kinds",
            "oldest_lease_expires_at",
        ],
    ),
    ("AdminWorkerList", &["workers"]),
    (
        "AdminModelInfo",
        &[
            "model_id",
            "active_version",
            "active_checksum",
            "spdx",
            "commercial_use",
            "backend",
            "compliance_level",
            "versions",
        ],
    ),
    ("AdminModelList", &["models", "next_cursor"]),
    (
        "AdminModelVersionInfo",
        &[
            "model_id",
            "model_version",
            "checksum",
            "active",
            "activated_at",
            "retired_at",
        ],
    ),
    ("AdminModelVersionList", &["versions"]),
    (
        "AdminModelLifecycleResult",
        &[
            "model_id",
            "active_version",
            "active_checksum",
            "retired_version",
            "retired_checksum",
        ],
    ),
    (
        "AdminModelEvaluationMetric",
        &["slot", "candidate", "current", "passed"],
    ),
    (
        "AdminModelEvaluationInfo",
        &[
            "id",
            "model_id",
            "model_version",
            "checksum",
            "golden_version",
            "golden_commit",
            "split",
            "candidate_system",
            "current_system",
            "passed",
            "missing_items",
            "failed_metrics",
            "metrics",
            "created_at",
        ],
    ),
    ("AdminModelEvaluationList", &["evaluations", "next_cursor"]),
    ("CreatedModelEvaluation", &["id"]),
    (
        "AdminModelShadowResult",
        &[
            "id",
            "model_id",
            "model_version",
            "checksum",
            "session_id",
            "job_id",
            "outcome",
            "error_code",
            "latency_ms",
            "utterances",
            "created_at",
        ],
    ),
    ("AdminModelShadowResultList", &["results", "next_cursor"]),
    ("AdminClusterGpu", &["name", "memory_mb"]),
    ("AdminClusterModelKey", &["model_id", "model_version"]),
    (
        "AdminClusterNode",
        &[
            "node_id",
            "healthy",
            "draining",
            "zone",
            "cpu_cores",
            "memory_mb",
            "gpus",
            "active_requests",
            "queued_requests",
            "loaded_models",
        ],
    ),
    ("AdminClusterFreeSlots", &["kind", "free"]),
    (
        "AdminClusterModelMetrics",
        &[
            "model_id",
            "model_version",
            "copies",
            "loaded_copies",
            "refused_work",
            "moves",
            "free_slots",
        ],
    ),
    ("AdminEmailStats", &["configured", "backend", "rows"]),
    (
        "AdminEmailStatsRow",
        &[
            "message_type",
            "tenant_id",
            "total",
            "pending",
            "sent",
            "failed",
            "blocked",
            "attempts",
            "bounced",
            "complained",
            "cost_usd",
        ],
    ),
    (
        "AdminEmailSuppression",
        &[
            "address_hash",
            "reason",
            "provider_message_id",
            "created_at",
            "updated_at",
            "cleared_at",
        ],
    ),
    ("AdminEmailSuppressionList", &["suppressions"]),
    (
        "AdminClusterState",
        &[
            "enabled",
            "local_node",
            "nodes",
            "unplaced_models",
            "models",
        ],
    ),
    (
        "AdminReportIndicators",
        &[
            "estimated",
            "unpriced",
            "settling",
            "unpriced_records",
            "provisional_records",
            "estimated_records",
        ],
    ),
    (
        "AdminUsageRow",
        &[
            "bucket_start",
            "tenant_id",
            "app_id",
            "user_id",
            "recording_id",
            "model",
            "machine",
            "resource_type",
            "operation",
            "dimension",
            "billable",
            "overhead_cause",
            "amount",
            "measured_amount",
            "estimated_amount",
            "record_count",
            "estimated",
        ],
    ),
    (
        "AdminUsageReport",
        &[
            "from",
            "to",
            "step",
            "group_by",
            "rows",
            "next_cursor",
            "indicators",
        ],
    ),
    (
        "AdminCostRow",
        &[
            "bucket_start",
            "tenant_id",
            "app_id",
            "user_id",
            "recording_id",
            "model",
            "machine",
            "resource_type",
            "category",
            "billing_class",
            "overhead_cause",
            "operation",
            "dimension",
            "raw_cost_usd",
            "markup_usd",
            "tenant_price_usd",
            "attributed_raw_cost_usd",
            "overhead_raw_cost_usd",
            "idle_raw_cost_usd",
            "record_count",
            "unpriced_records",
            "provisional_records",
            "estimated_records",
            "estimated",
            "unpriced",
            "settling",
        ],
    ),
    (
        "AdminCostTotals",
        &[
            "raw_cost_usd",
            "markup_usd",
            "tenant_price_usd",
            "attributed_raw_cost_usd",
            "overhead_raw_cost_usd",
            "idle_raw_cost_usd",
            "record_count",
            "unpriced_records",
            "provisional_records",
            "estimated_records",
        ],
    ),
    (
        "AdminCostReport",
        &[
            "from",
            "to",
            "step",
            "group_by",
            "rows",
            "next_cursor",
            "totals",
            "indicators",
        ],
    ),
    (
        "AdminMachineCostRow",
        &[
            "machine",
            "attributed_seconds",
            "idle_seconds",
            "uptime_seconds",
            "utilization",
            "raw_cost_usd",
            "markup_usd",
            "tenant_price_usd",
            "attributed_raw_cost_usd",
            "overhead_raw_cost_usd",
            "idle_raw_cost_usd",
            "record_count",
            "unpriced_records",
            "provisional_records",
            "estimated_records",
            "estimated",
            "unpriced",
            "settling",
        ],
    ),
    (
        "AdminMachineCostReport",
        &["from", "to", "rows", "next_cursor", "totals", "indicators"],
    ),
    (
        "AdminOverheadRow",
        &[
            "cause",
            "tenant_id",
            "raw_cost_usd",
            "markup_usd",
            "tenant_price_usd",
            "record_count",
            "unpriced_records",
            "provisional_records",
            "estimated_records",
            "estimated",
            "unpriced",
            "settling",
        ],
    ),
    (
        "AdminOverheadReport",
        &["from", "to", "rows", "next_cursor", "totals", "indicators"],
    ),
    (
        "AdminPerformanceThroughputRow",
        &[
            "bucket_start",
            "metric",
            "service_name",
            "service_role",
            "operation",
            "model",
            "queue",
            "work_kind",
            "route",
            "count",
            "total",
            "average",
        ],
    ),
    (
        "AdminPerformanceLatencyRow",
        &[
            "bucket_start",
            "metric",
            "service_name",
            "service_role",
            "operation",
            "model",
            "queue",
            "work_kind",
            "route",
            "stage",
            "status",
            "count",
            "average_seconds",
            "p50_seconds",
            "p90_seconds",
            "p95_seconds",
            "p99_seconds",
            "max_seconds",
        ],
    ),
    (
        "AdminPerformanceErrorRow",
        &[
            "bucket_start",
            "metric",
            "service_name",
            "service_role",
            "operation",
            "model",
            "queue",
            "work_kind",
            "route",
            "method",
            "status_code",
            "error_type",
            "count",
        ],
    ),
    (
        "AdminPerformanceQueueDepth",
        &[
            "queue",
            "work_kind",
            "pending",
            "leased",
            "oldest_pending_seconds",
        ],
    ),
    (
        "AdminPerformanceMachine",
        &[
            "machine_id",
            "service_name",
            "service_role",
            "instance_type",
            "uptime_seconds",
            "gpu_device_share",
            "cpu_count",
            "memory_bytes",
            "gpu_count",
            "gpu_memory_mb",
        ],
    ),
    (
        "AdminPerformanceCapacity",
        &["queues", "machines", "active_workers", "active_leases"],
    ),
    (
        "AdminPerformanceReport",
        &[
            "from",
            "to",
            "step",
            "throughput",
            "latency",
            "queue_delay",
            "errors",
            "capacity",
            "indicators",
        ],
    ),
    (
        "SpendPeriodInfo",
        &[
            "length",
            "unit",
            "start_date",
            "period_start",
            "next_reset_at",
        ],
    ),
    (
        "PendingSpendPeriodInfo",
        &["length", "unit", "start_date", "effective_at"],
    ),
    (
        "SpendLimitInfo",
        &[
            "tenant_id",
            "admin_limit_usd",
            "tenant_limit_usd",
            "effective_limit_usd",
            "current_spend_usd",
            "reserved_spend_usd",
            "period",
            "pending_period",
            "updated_at",
        ],
    ),
    (
        "SpendDefaultsInfo",
        &[
            "admin_limit_usd",
            "tenant_limit_usd",
            "period_unit",
            "period_length",
            "period_start_date",
            "alert_amounts_usd",
            "updated_at",
        ],
    ),
    ("BudgetAlertAmountInfo", &["amount_usd", "active"]),
    (
        "BudgetAlertsInfo",
        &[
            "tenant_id",
            "admin_limit_usd",
            "tenant_limit_usd",
            "effective_limit_usd",
            "current_spend_usd",
            "reserved_spend_usd",
            "period",
            "alerts",
            "updated_at",
        ],
    ),
    (
        "BudgetAlertHistoryItem",
        &[
            "id",
            "batch_id",
            "tenant_id",
            "kind",
            "threshold_usd",
            "current_spend_usd",
            "limit_usd",
            "period_start",
            "triggered_at",
        ],
    ),
    ("BudgetAlertHistory", &["items"]),
];

/// Returns whether an audit detail key is safe to return to admins.
fn audit_key_allowed(key: &str, target_type: &str) -> bool {
    matches!(
        key,
        "id" | "tenant_id"
            | "app_id"
            | "principal_id"
            | "key_id"
            | "new_key_id"
            | "role"
            | "client_type"
            | "scopes"
            | "state"
            | "dimension"
            | "limit_value"
            | "scope_kind"
            | "destination"
            | "source"
            | "issuer"
            | "deleted"
            | "cleared"
            | "revoked"
            | "updated"
            | "allowed"
            | "overlap_seconds"
            | "expires_at"
            | "disabled"
            | "audio_objects"
            | "before"
            | "after"
            | "language"
            | "min_speakers"
            | "max_speakers"
            | "speaker_match_threshold"
            | "draft_hints"
            | "stream_id"
            | "channel_index"
            | "filter_invented_text"
            | "weight"
            | "window_ms"
            | "invented_text_removed"
            | "prompt_echo"
            | "subtitle_credit"
            | "reasons"
            | "zero_retention"
            | "allow_foreign_residency"
            | "overridden"
            | "level"
            | "purpose"
            | "model_id"
            | "model_version"
            | "checksum"
            | "active"
            | "passed"
            | "version"
            | "settings_version"
            | "restored_from"
            | "changed_keys"
            | "dangerous"
            | "loosens_compliance"
            | "shortens_audit_retention"
            | "applied"
            | "apply_error"
            | "limits"
            | "spend_reset_period"
            | "markup_bps"
            | "compliance_level"
            | "allowed_models"
            | "retention"
            | "reason"
            | "updated_by"
            | "concurrent_jobs"
            | "concurrent_live_sessions"
            | "uploaded_bytes_month"
            | "processed_audio_seconds_month"
            | "llm_tokens_month"
            | "tts_characters_month"
            | "stored_bytes"
            | "ws_connections"
            | "requests_per_minute"
            | "admin_limit_usd"
            | "tenant_limit_usd"
            | "effective_limit_usd"
            | "current_spend_usd"
            | "reserved_spend_usd"
            | "period"
            | "pending_period"
            | "period_unit"
            | "period_length"
            | "period_start"
            | "period_start_date"
            | "next_reset_at"
            | "start_date"
            | "effective_at"
            | "unit"
            | "length"
            | "updated_at"
            | "apply_to_existing"
            | "start_new_period_now"
            | "alerts"
            | "amount_usd"
            | "alert_amounts_usd"
            | "threshold_usd"
            | "limit_usd"
            | "triggered_at"
            | "batch_id"
            | "mode"
            | "invite_id"
            | "recovered"
            | "preset_limits"
            | "preset_spend_limit_usd"
            | "preset_markup_bps"
            | "preset_compliance_level"
    ) || (key == "name" && target_type == "tenant")
}

fn sanitize_value(value: &Value, target_type: &str) -> Value {
    match value {
        Value::Object(map) => {
            let mut out = Map::new();
            for (key, child) in map {
                if audit_key_allowed(key, target_type) {
                    out.insert(key.clone(), sanitize_value(child, target_type));
                }
            }
            Value::Object(out)
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| sanitize_value(item, target_type))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Splits an audit detail payload into sanitized before and after values.
pub(crate) fn sanitize_audit_details(details: &Value, target_type: &str) -> (Value, Value) {
    let Some(object) = details.as_object() else {
        return (Value::Null, sanitize_value(details, target_type));
    };
    if object.contains_key("before") || object.contains_key("after") {
        let before = object
            .get("before")
            .map_or(Value::Null, |value| sanitize_value(value, target_type));
        let after = object
            .get("after")
            .map_or(Value::Null, |value| sanitize_value(value, target_type));
        (before, after)
    } else {
        (Value::Null, sanitize_value(details, target_type))
    }
}

/// Keeps only approved inference parameters in admin model audit responses.
pub(crate) fn sanitize_model_audit_parameters(parameters: &Value) -> Value {
    const ALLOWED: &[&str] = &[
        "language",
        "min_speakers",
        "max_speakers",
        "speaker_match_threshold",
        "draft_hints",
        "stream_id",
        "channel_index",
        "filter_invented_text",
        "weight",
        "window_ms",
        "invented_text_removed",
        "align_words",
        "settings_version",
    ];
    let Some(object) = parameters.as_object() else {
        return Value::Object(Map::new());
    };
    let mut out = Map::new();
    for (key, value) in object {
        if !ALLOWED.contains(&key.as_str()) {
            continue;
        }
        if key == "invented_text_removed" {
            if let Some(removed) = value.as_object() {
                let mut kept = Map::new();
                for (inner_key, inner_value) in removed {
                    if matches!(
                        inner_key.as_str(),
                        "prompt_echo" | "subtitle_credit" | "reasons"
                    ) {
                        kept.insert(inner_key.clone(), inner_value.clone());
                    }
                }
                out.insert(key.clone(), Value::Object(kept));
            }
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::{BTreeMap, BTreeSet};

    fn collect_refs(value: &Value, refs: &mut BTreeSet<String>) {
        match value {
            Value::Object(map) => {
                if let Some(reference) = map.get("$ref").and_then(Value::as_str)
                    && let Some(name) = reference.strip_prefix("#/components/schemas/")
                {
                    refs.insert(name.to_owned());
                }
                for child in map.values() {
                    collect_refs(child, refs);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_refs(item, refs);
                }
            }
            _ => {}
        }
    }

    #[test]
    fn admin_response_schemas_match_privacy_allowlist() {
        let document = crate::openapi::admin_document();
        let schemas = document["components"]["schemas"].as_object().unwrap();
        let mut reachable = BTreeSet::new();
        for item in document["paths"].as_object().unwrap().values() {
            for operation in item.as_object().unwrap().values() {
                if let Some(responses) = operation.get("responses") {
                    for (status, response) in responses.as_object().unwrap() {
                        let Some(schema) = response
                            .pointer("/content/application~1json/schema")
                            .filter(|_| status.starts_with('2'))
                        else {
                            continue;
                        };
                        assert!(
                            schema.get("$ref").is_some() || schema.get("properties").is_none(),
                            "inline admin response schema at {status} must use an approved component"
                        );
                    }
                    collect_refs(responses, &mut reachable);
                }
            }
        }
        let mut pending: Vec<String> = reachable.iter().cloned().collect();
        while let Some(name) = pending.pop() {
            if let Some(schema) = schemas.get(&name) {
                let mut nested = BTreeSet::new();
                collect_refs(schema, &mut nested);
                for child in nested {
                    if reachable.insert(child.clone()) {
                        pending.push(child);
                    }
                }
            }
        }
        let approved: BTreeMap<&str, &[&str]> = ADMIN_RESPONSE_FIELDS.iter().copied().collect();
        for name in &reachable {
            let Some(schema) = schemas.get(name) else {
                panic!("admin response schema {name} is missing from the document");
            };
            let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
                continue;
            };
            let Some(allowed) = approved.get(name.as_str()) else {
                panic!("admin response schema {name} is not in the privacy allowlist");
            };
            let actual: BTreeSet<&str> = properties.keys().map(String::as_str).collect();
            let expected: BTreeSet<&str> = allowed.iter().copied().collect();
            assert_eq!(
                actual, expected,
                "admin response schema {name} fields must be explicitly approved"
            );
        }
        for name in approved.keys() {
            assert!(
                reachable.contains(*name),
                "allowlisted schema {name} is no longer referenced by an admin response"
            );
        }
    }

    #[test]
    fn audit_sanitiser_strips_names_subjects_urls_and_secrets() {
        let (before, after) = sanitize_audit_details(
            &json!({
                "before": {
                    "id": "app-1",
                    "name": "Secret App",
                    "subject": "person@example.com",
                    "url": "https://hooks.example/secret",
                    "key": "sapk_secret",
                    "user_ref": "patient-1",
                    "scopes": ["jobs:read"]
                },
                "after": {
                    "id": "app-1",
                    "state": "active",
                    "prompt": "secret prompt",
                    "keyterms": ["secret"]
                }
            }),
            "app",
        );
        assert_eq!(before, json!({"id": "app-1", "scopes": ["jobs:read"]}));
        assert_eq!(after, json!({"id": "app-1", "state": "active"}));
        let serialized = format!("{before} {after}");
        for secret in [
            "Secret App",
            "person@example.com",
            "hooks.example",
            "sapk_secret",
            "patient-1",
            "secret prompt",
        ] {
            assert!(!serialized.contains(secret), "leaked {secret}");
        }
        let (_, tenant_after) = sanitize_audit_details(
            &json!({"name": "Acme", "subject": "person@example.com"}),
            "tenant",
        );
        assert_eq!(tenant_after, json!({"name": "Acme"}));
    }

    #[test]
    fn model_audit_parameters_keep_only_approved_fields() {
        let sanitized = sanitize_model_audit_parameters(&json!({
            "language": "en",
            "prompt": "secret prompt",
            "hints": ["secret hint"],
            "speaker_ids": ["patient-1"],
            "min_speakers": 1,
            "invented_text_removed": {
                "prompt_echo": 2,
                "subtitle_credit": 0,
                "reasons": ["prompt_echo"],
                "raw_text": "hidden"
            },
            "unknown": "hidden"
        }));
        assert_eq!(
            sanitized,
            json!({
                "language": "en",
                "min_speakers": 1,
                "invented_text_removed": {
                    "prompt_echo": 2,
                    "subtitle_credit": 0,
                    "reasons": ["prompt_echo"]
                }
            })
        );
    }
}
