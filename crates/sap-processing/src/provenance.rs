//! Model identity and provenance merging helpers.

use sap_domain::{ModelProvenance, ModelPurpose, ModelStatus, Transcript};

/// Identity of a model invoked by a processing stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    /// Stable model identifier, such as the service or model family name.
    pub model: String,
    /// Model version or revision.
    pub version: String,
    /// Optional model registry manifest identifier.
    pub manifest_id: Option<String>,
}

impl ModelInfo {
    /// Creates a model identity with no manifest reference.
    #[must_use]
    pub fn new(model: impl Into<String>, version: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            version: version.into(),
            manifest_id: None,
        }
    }

    /// Placeholder identity for transcribers that do not declare a model.
    #[must_use]
    pub fn unknown() -> Self {
        Self::new("unknown", "unknown")
    }

    /// Attaches an optional model manifest identifier.
    #[must_use]
    pub fn with_manifest_id(mut self, manifest_id: impl Into<String>) -> Self {
        self.manifest_id = Some(manifest_id.into());
        self
    }

    pub(crate) fn provenance(
        &self,
        purpose: ModelPurpose,
        status: ModelStatus,
        error: Option<String>,
    ) -> ModelProvenance {
        ModelProvenance {
            model: self.model.clone(),
            version: self.version.clone(),
            purpose,
            status,
            error,
            manifest_id: self.manifest_id.clone(),
        }
    }
}

/// Merges provenance entries, combining repeated models across pipeline windows.
///
/// A model that failed or succeeded in any window keeps that outcome over a skip; failure
/// dominates success so degraded results remain visible.
pub fn merge_model_provenance(
    target: &mut Vec<ModelProvenance>,
    incoming: impl IntoIterator<Item = ModelProvenance>,
) {
    for entry in incoming {
        if let Some(existing) = target.iter_mut().find(|current| {
            current.model == entry.model
                && current.version == entry.version
                && current.purpose == entry.purpose
                && current.manifest_id == entry.manifest_id
        }) {
            let status =
                if existing.status == ModelStatus::Failed || entry.status == ModelStatus::Failed {
                    ModelStatus::Failed
                } else if existing.status == ModelStatus::Succeeded
                    || entry.status == ModelStatus::Succeeded
                {
                    ModelStatus::Succeeded
                } else {
                    ModelStatus::Skipped
                };
            existing.status = status;
            existing.error = if status == ModelStatus::Succeeded {
                None
            } else {
                merge_errors(existing.error.take(), entry.error)
            };
        } else {
            target.push(entry);
        }
    }
}

fn merge_errors(existing: Option<String>, incoming: Option<String>) -> Option<String> {
    match (existing, incoming) {
        (Some(left), Some(right)) => {
            if right.is_empty() || left == right {
                Some(left)
            } else if left.is_empty() {
                Some(right)
            } else if left.split("; ").any(|part| part == right) {
                Some(left)
            } else {
                Some(format!("{left}; {right}"))
            }
        }
        (Some(left), None) => Some(left),
        (None, Some(right)) => Some(right),
        (None, None) => None,
    }
}

/// Ensures a transcript lists each declared model as succeeded unless it already has an entry.
pub fn ensure_model_provenance(
    transcript: &mut Transcript,
    models: &[ModelInfo],
    purpose: ModelPurpose,
) {
    let missing: Vec<ModelProvenance> = models
        .iter()
        .filter(|info| {
            !transcript.model_provenance.iter().any(|entry| {
                entry.purpose == purpose
                    && entry.model == info.model
                    && entry.version == info.version
            })
        })
        .map(|info| info.provenance(purpose, ModelStatus::Succeeded, None))
        .collect();
    merge_model_provenance(&mut transcript.model_provenance, missing);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(status: ModelStatus, error: Option<&str>) -> ModelProvenance {
        ModelProvenance {
            model: "m".into(),
            version: "1".into(),
            purpose: ModelPurpose::Asr,
            status,
            error: error.map(str::to_owned),
            manifest_id: None,
        }
    }

    #[test]
    fn merge_keeps_failure_over_success_and_dedupes_errors() {
        let mut merged = vec![entry(ModelStatus::Succeeded, None)];
        merge_model_provenance(
            &mut merged,
            [
                entry(ModelStatus::Skipped, Some("empty window")),
                entry(ModelStatus::Failed, Some("timeout")),
            ],
        );
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].status, ModelStatus::Failed);
        assert_eq!(merged[0].error.as_deref(), Some("timeout"));

        merge_model_provenance(&mut merged, [entry(ModelStatus::Failed, Some("timeout"))]);
        assert_eq!(merged[0].error.as_deref(), Some("timeout"));
    }

    #[test]
    fn merge_combines_distinct_errors_and_success_clears_skip_reason() {
        let mut merged = vec![entry(ModelStatus::Failed, Some("first"))];
        merge_model_provenance(&mut merged, [entry(ModelStatus::Failed, Some("second"))]);
        assert_eq!(merged[0].error.as_deref(), Some("first; second"));

        let mut skipped = vec![entry(ModelStatus::Skipped, Some("no speakers"))];
        merge_model_provenance(&mut skipped, [entry(ModelStatus::Succeeded, None)]);
        assert_eq!(skipped[0].status, ModelStatus::Succeeded);
        assert_eq!(skipped[0].error, None);
    }
}
