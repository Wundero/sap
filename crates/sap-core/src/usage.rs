//! Usage-metrics domain types and flatten/sanitize helpers.
//!
//! Foundation for the OpenTelemetry usage-recording feature: the accumulator
//! gathers token/audio/duration/call counts per job, and the flatten/sanitize
//! helpers normalize caller-supplied metadata + external identifiers so they
//! are bounded and safe to emit as OTel attributes or persist.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Caller-supplied grouping context carried alongside a usage record.
///
/// `external_id` groups records by an arbitrary caller identifier;
/// `metadata` is arbitrary JSON that gets flattened into OTel attributes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageContext {
    /// Arbitrary caller-supplied identifier used only for grouping usage records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_id: Option<String>,
    /// Arbitrary caller-supplied JSON metadata (flattened into OTel attributes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
}

/// Per-model usage aggregation: call count, audio/bytes, wall-clock time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ModelUsage {
    /// Number of times this model was invoked.
    #[serde(default)]
    pub calls: u64,
    /// Total audio seconds processed (STT/TTS/diarization models).
    #[serde(default)]
    pub audio_seconds: f64,
    /// Total audio bytes processed (STT/TTS/diarization models).
    #[serde(default)]
    pub audio_bytes: u64,
    /// Cumulative wall-clock time spent in this model.
    #[serde(default)]
    pub duration: Duration,
    /// Model version string, captured on first recorded call.
    #[serde(default)]
    pub version: String,
}

/// Terminal status of the pipeline run a [`UsageAccumulator`] describes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageStatus {
    /// Run finished successfully.
    #[default]
    Completed,
    /// Run terminated with an error.
    Failed,
    /// Run was cancelled before completion.
    Cancelled,
}

/// Aggregate usage counters for a single pipeline run, fan-in friendly.
///
/// Multiple stages produce partial accumulators that are merged with
/// [`UsageAccumulator::merge`] into one final record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageAccumulator {
    /// Total LLM input (prompt) tokens.
    #[serde(default)]
    pub input_tokens: u64,
    /// Total cached LLM input tokens (not billed as fresh prompt).
    #[serde(default)]
    pub input_cached_tokens: u64,
    /// Total LLM output (completion) tokens.
    #[serde(default)]
    pub output_tokens: u64,
    /// Total audio seconds across STT/TTS/diarization calls.
    #[serde(default)]
    pub audio_seconds: f64,
    /// Total audio bytes across STT/TTS/diarization calls.
    #[serde(default)]
    pub audio_bytes: u64,
    /// Per-model usage, keyed by model name.
    #[serde(default)]
    pub model_calls: BTreeMap<String, ModelUsage>,
    /// Per-stage wall-clock durations, keyed by stage name.
    #[serde(default)]
    pub stage_durations: BTreeMap<String, Duration>,
    /// Time spent waiting in the queue before processing began.
    #[serde(default)]
    pub queue_wait: Duration,
    /// Number of escalation events triggered.
    #[serde(default)]
    pub escalations: u64,
    /// Number of conversational turns handled.
    #[serde(default)]
    pub turns: u64,
    /// Terminal status of the run.
    #[serde(default)]
    pub status: UsageStatus,
    /// Error message when the run failed; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

impl UsageAccumulator {
    /// Merge `other` into `self` (fan-in).
    ///
    /// Token/audio/count/duration fields are summed, per-model calls summed,
    /// per-stage durations summed, `queue_wait` takes the maximum, and a
    /// non-`Completed` status in `other` overrides `self`.
    pub fn merge(&mut self, other: &Self) {
        self.input_tokens += other.input_tokens;
        self.input_cached_tokens += other.input_cached_tokens;
        self.output_tokens += other.output_tokens;
        self.audio_seconds += other.audio_seconds;
        self.audio_bytes += other.audio_bytes;

        for (model, usage) in &other.model_calls {
            let entry = self.model_calls.entry(model.clone()).or_default();
            entry.calls += usage.calls;
            entry.audio_seconds += usage.audio_seconds;
            entry.audio_bytes += usage.audio_bytes;
            entry.duration += usage.duration;
            if entry.version.is_empty() {
                entry.version.clone_from(&usage.version);
            }
        }

        for (stage, duration) in &other.stage_durations {
            *self.stage_durations.entry(stage.clone()).or_default() += *duration;
        }

        self.queue_wait = self.queue_wait.max(other.queue_wait);
        self.escalations += other.escalations;
        self.turns += other.turns;

        if other.status != UsageStatus::Completed {
            self.status = other.status.clone();
        }
        if other.error_message.is_some() {
            self.error_message.clone_from(&other.error_message);
        }
    }

    /// Record one LLM call: adds tokens + a model call entry.
    pub fn record_llm(
        &mut self,
        model: &str,
        version: &str,
        input: u64,
        input_cached: u64,
        output: u64,
        duration: Duration,
    ) {
        self.input_tokens += input;
        self.input_cached_tokens += input_cached;
        self.output_tokens += output;

        let entry = self.model_calls.entry(model.to_string()).or_default();
        entry.calls += 1;
        if entry.version.is_empty() {
            entry.version = version.to_string();
        }
        entry.duration += duration;
    }

    /// Record one non-token model call (STT/TTS/diarization) with audio + wall time.
    pub fn record_model(
        &mut self,
        model: &str,
        version: &str,
        audio_seconds: f64,
        audio_bytes: u64,
        duration: Duration,
    ) {
        self.audio_seconds += audio_seconds;
        self.audio_bytes += audio_bytes;

        let entry = self.model_calls.entry(model.to_string()).or_default();
        entry.calls += 1;
        if entry.version.is_empty() {
            entry.version = version.to_string();
        }
        entry.audio_seconds += audio_seconds;
        entry.audio_bytes += audio_bytes;
        entry.duration += duration;
    }

    /// Record one pipeline stage duration.
    pub fn record_stage(&mut self, stage: &str, duration: Duration) {
        *self.stage_durations.entry(stage.to_string()).or_default() += duration;
    }

    /// Model with the most calls, if any: (name, version).
    #[must_use]
    pub fn dominant_model(&self) -> Option<(&str, &str)> {
        self.model_calls
            .iter()
            .max_by_key(|(_, usage)| usage.calls)
            .map(|(name, usage)| (name.as_str(), usage.version.as_str()))
    }
}

/// Limits controlling metadata flattening/sanitization.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct UsageLimits {
    /// Limits applied to caller-supplied metadata JSON.
    #[serde(default)]
    pub metadata: MetadataLimits,
    /// Limits applied to the caller-supplied external identifier.
    #[serde(default)]
    pub external_id: ExternalIdLimits,
}

/// Limits applied to caller-supplied metadata JSON.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MetadataLimits {
    /// Maximum nesting depth before remaining values are pruned/encoded.
    #[serde(default = "default_metadata_max_depth")]
    pub max_depth: usize,
    /// Maximum number of flattened attribute keys.
    #[serde(default = "default_metadata_max_keys")]
    pub max_keys: usize,
    /// Maximum character length of a flattened attribute value.
    #[serde(default = "default_metadata_max_value_length")]
    pub max_value_length: usize,
}

impl Default for MetadataLimits {
    fn default() -> Self {
        Self {
            max_depth: default_metadata_max_depth(),
            max_keys: default_metadata_max_keys(),
            max_value_length: default_metadata_max_value_length(),
        }
    }
}

/// Default maximum metadata nesting depth (8).
#[must_use]
fn default_metadata_max_depth() -> usize {
    8
}

/// Default maximum metadata key count (64).
#[must_use]
fn default_metadata_max_keys() -> usize {
    64
}

/// Default maximum metadata value length in characters (1024).
#[must_use]
fn default_metadata_max_value_length() -> usize {
    1024
}

/// Limits applied to the caller-supplied external identifier.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ExternalIdLimits {
    /// Maximum character length of the external identifier.
    #[serde(default = "default_external_id_max_length")]
    pub max_length: usize,
}

impl Default for ExternalIdLimits {
    fn default() -> Self {
        Self {
            max_length: default_external_id_max_length(),
        }
    }
}

/// Default maximum external identifier length (256).
#[must_use]
fn default_external_id_max_length() -> usize {
    256
}

/// Recursively flatten JSON into `.`-joined key/value string pairs.
///
/// Objects become `key.subkey`, arrays become `key.0`, `key.1`, scalars are
/// stringified as-is (numbers/bools via `to_string`, `null` is skipped). Values
/// past `max_depth` are JSON-encoded into a single attribute value. Output stops
/// after `max_keys` pairs; each value is truncated to `max_value_length` chars
/// (char-boundary safe).
#[must_use]
pub fn flatten_metadata(value: &serde_json::Value, limits: &UsageLimits) -> Vec<(String, String)> {
    let mut out = Vec::new();
    flatten_into(value, "", 0, limits, &mut out);
    out
}

fn flatten_into(
    value: &serde_json::Value,
    prefix: &str,
    depth: usize,
    limits: &UsageLimits,
    out: &mut Vec<(String, String)>,
) {
    let md = &limits.metadata;
    if out.len() >= md.max_keys {
        return;
    }

    match value {
        serde_json::Value::Object(map) if depth < md.max_depth => {
            for (key, child) in map {
                let joined = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_into(child, &joined, depth + 1, limits, out);
                if out.len() >= md.max_keys {
                    return;
                }
            }
        }
        serde_json::Value::Array(arr) if depth < md.max_depth => {
            for (idx, child) in arr.iter().enumerate() {
                let joined = if prefix.is_empty() {
                    idx.to_string()
                } else {
                    format!("{prefix}.{idx}")
                };
                flatten_into(child, &joined, depth + 1, limits, out);
                if out.len() >= md.max_keys {
                    return;
                }
            }
        }
        serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
            let encoded = serde_json::to_string(value).unwrap_or_default();
            push_flat(out, prefix, &encoded, md.max_value_length);
        }
        serde_json::Value::String(s) => push_flat(out, prefix, s, md.max_value_length),
        serde_json::Value::Number(n) => push_flat(out, prefix, &n.to_string(), md.max_value_length),
        serde_json::Value::Bool(b) => push_flat(out, prefix, &b.to_string(), md.max_value_length),
        serde_json::Value::Null => {}
    }
}

fn push_flat(out: &mut Vec<(String, String)>, key: &str, value: &str, max_len: usize) {
    out.push((
        key.to_string(),
        truncate_to_chars(value, max_len).to_string(),
    ));
}

/// Truncate `s` to at most `max` Unicode scalar values, on a char boundary.
fn truncate_to_chars(s: &str, max: usize) -> &str {
    if s.chars().count() <= max {
        return s;
    }
    let end = s.char_indices().nth(max).map_or(s.len(), |(idx, _)| idx);
    &s[..end]
}

/// Return metadata with limits applied for storage.
///
/// Recursively truncates strings to `max_value_length`, prunes nested objects/
/// arrays beyond `max_depth`, and caps total object keys at `max_keys`.
/// `None` input yields `None`. Never panics.
#[must_use]
pub fn sanitize_metadata(
    value: Option<serde_json::Value>,
    limits: &UsageLimits,
) -> Option<serde_json::Value> {
    value.map(|v| sanitize_value(v, 0, limits, &mut 0))
}

fn sanitize_value(
    value: serde_json::Value,
    depth: usize,
    limits: &UsageLimits,
    keys_used: &mut usize,
) -> serde_json::Value {
    let md = &limits.metadata;
    match value {
        serde_json::Value::Object(map) => {
            if depth >= md.max_depth {
                return serde_json::Value::Object(serde_json::Map::new());
            }
            let mut out = serde_json::Map::new();
            for (key, child) in map {
                if *keys_used >= md.max_keys {
                    break;
                }
                *keys_used += 1;
                out.insert(key, sanitize_value(child, depth + 1, limits, keys_used));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            if depth >= md.max_depth {
                return serde_json::Value::Array(Vec::new());
            }
            serde_json::Value::Array(
                arr.into_iter()
                    .map(|child| sanitize_value(child, depth + 1, limits, keys_used))
                    .collect(),
            )
        }
        serde_json::Value::String(s) => {
            serde_json::Value::String(truncate_to_chars(&s, md.max_value_length).to_string())
        }
        other => other,
    }
}

/// Truncate external_id (char-boundary safe) to `max_length`; empty string -> `None`.
#[must_use]
pub fn sanitize_external_id(id: Option<String>, limits: &UsageLimits) -> Option<String> {
    id.and_then(|raw| {
        let trimmed = truncate_to_chars(&raw, limits.external_id.max_length);
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn limits(max_depth: usize, max_keys: usize, max_value_length: usize) -> UsageLimits {
        UsageLimits {
            metadata: MetadataLimits {
                max_depth,
                max_keys,
                max_value_length,
            },
            external_id: ExternalIdLimits { max_length: 256 },
        }
    }

    #[test]
    fn flatten_nested_objects() {
        let value = json!({ "a": { "b": "c", "d": 1 }, "e": "f" });
        let out = flatten_metadata(&value, &limits(8, 64, 1024));
        assert_eq!(
            out,
            vec![
                ("a.b".to_string(), "c".to_string()),
                ("a.d".to_string(), "1".to_string()),
                ("e".to_string(), "f".to_string()),
            ]
        );
    }

    #[test]
    fn flatten_arrays_use_index_keys() {
        let value = json!({ "list": ["x", "y"] });
        let out = flatten_metadata(&value, &limits(8, 64, 1024));
        assert_eq!(
            out,
            vec![
                ("list.0".to_string(), "x".to_string()),
                ("list.1".to_string(), "y".to_string()),
            ]
        );
    }

    #[test]
    fn flatten_over_depth_json_encodes() {
        let value = json!({ "a": { "b": { "c": "deep" } } });
        let out = flatten_metadata(&value, &limits(1, 64, 1024));
        assert_eq!(
            out,
            vec![("a".to_string(), "{\"b\":{\"c\":\"deep\"}}".to_string())]
        );
    }

    #[test]
    fn flatten_respects_max_keys() {
        let value = json!({ "a": 1, "b": 2, "c": 3, "d": 4 });
        let out = flatten_metadata(&value, &limits(8, 2, 1024));
        assert_eq!(
            out,
            vec![
                ("a".to_string(), "1".to_string()),
                ("b".to_string(), "2".to_string()),
            ]
        );
    }

    #[test]
    fn flatten_truncates_multibyte_safely() {
        let value = json!({ "k": "héllo wörld" });
        let out = flatten_metadata(&value, &limits(8, 64, 5));
        assert_eq!(out, vec![("k".to_string(), "héllo".to_string())]);
    }

    #[test]
    fn flatten_empty_and_null_yield_nothing() {
        assert!(flatten_metadata(&json!({}), &limits(8, 64, 1024)).is_empty());
        assert!(flatten_metadata(&serde_json::Value::Null, &limits(8, 64, 1024)).is_empty());
    }

    #[test]
    fn sanitize_metadata_truncates_and_prunes() {
        let value =
            json!({ "long": "a".repeat(2000), "deep": { "x": { "y": { "z": "q" } } }, "n": 1 });
        let out = sanitize_metadata(Some(value), &limits(2, 64, 10));
        assert_eq!(
            out,
            Some(json!({ "deep": { "x": {} }, "long": "a".repeat(10), "n": 1 }))
        );
    }

    #[test]
    fn sanitize_metadata_caps_keys() {
        let value = json!({ "a": 1, "b": 2, "c": 3, "d": 4 });
        let out = sanitize_metadata(Some(value), &limits(8, 2, 1024));
        assert_eq!(out, Some(json!({ "a": 1, "b": 2 })));
    }

    #[test]
    fn sanitize_metadata_none_is_none() {
        assert_eq!(sanitize_metadata(None, &limits(8, 64, 1024)), None);
    }

    #[test]
    fn sanitize_external_id_truncates_and_nulls_empty() {
        let defaults = limits(8, 64, 1024);
        assert_eq!(
            sanitize_external_id(Some("abc".to_string()), &defaults),
            Some("abc".to_string())
        );
        assert_eq!(sanitize_external_id(Some(String::new()), &defaults), None);
        assert_eq!(sanitize_external_id(None, &defaults), None);

        let short = UsageLimits {
            metadata: MetadataLimits::default(),
            external_id: ExternalIdLimits { max_length: 3 },
        };
        assert_eq!(
            sanitize_external_id(Some("abcdef".to_string()), &short),
            Some("abc".to_string())
        );
    }

    #[test]
    fn merge_sums_and_overrides_status() {
        let mut a = UsageAccumulator {
            input_tokens: 10,
            output_tokens: 5,
            model_calls: BTreeMap::from([(
                "m1".to_string(),
                ModelUsage {
                    calls: 2,
                    ..ModelUsage::default()
                },
            )]),
            ..UsageAccumulator::default()
        };

        let b = UsageAccumulator {
            input_tokens: 5,
            output_tokens: 3,
            model_calls: BTreeMap::from([(
                "m1".to_string(),
                ModelUsage {
                    calls: 3,
                    ..ModelUsage::default()
                },
            )]),
            status: UsageStatus::Failed,
            ..UsageAccumulator::default()
        };

        a.merge(&b);
        assert_eq!(a.input_tokens, 15);
        assert_eq!(a.output_tokens, 8);
        assert_eq!(a.model_calls["m1"].calls, 5);
        assert_eq!(a.status, UsageStatus::Failed);
    }

    #[test]
    fn record_llm_model_and_stage() {
        let mut acc = UsageAccumulator::default();
        acc.record_llm("gpt", "v1", 100, 10, 50, Duration::from_millis(200));
        acc.record_llm("gpt", "v1", 10, 0, 5, Duration::from_millis(50));
        assert_eq!(acc.input_tokens, 110);
        assert_eq!(acc.input_cached_tokens, 10);
        assert_eq!(acc.output_tokens, 55);
        assert_eq!(acc.model_calls["gpt"].calls, 2);
        assert_eq!(acc.model_calls["gpt"].version, "v1");
        assert_eq!(acc.model_calls["gpt"].duration, Duration::from_millis(250));

        acc.record_model("whisper", "v2", 1.5, 8000, Duration::from_secs(1));
        assert_eq!(acc.audio_seconds, 1.5);
        assert_eq!(acc.audio_bytes, 8000);
        assert_eq!(acc.model_calls["whisper"].calls, 1);
        assert_eq!(acc.model_calls["whisper"].audio_seconds, 1.5);
        assert_eq!(acc.model_calls["whisper"].audio_bytes, 8000);

        acc.record_stage("align", Duration::from_millis(10));
        acc.record_stage("align", Duration::from_millis(20));
        assert_eq!(acc.stage_durations["align"], Duration::from_millis(30));
    }

    #[test]
    fn dominant_model_returns_most_calls() {
        let mut acc = UsageAccumulator::default();
        acc.record_llm("a", "1", 0, 0, 0, Duration::ZERO);
        acc.record_llm("a", "1", 0, 0, 0, Duration::ZERO);
        acc.record_llm("b", "2", 0, 0, 0, Duration::ZERO);
        assert_eq!(acc.dominant_model(), Some(("a", "1")));

        let empty = UsageAccumulator::default();
        assert_eq!(empty.dominant_model(), None);
    }
}
