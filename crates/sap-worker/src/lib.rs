//! Worker execution with lease renewal for claimed work.

use std::time::Duration;

use async_trait::async_trait;
use sap_domain::WorkKind;
use sap_store::{Claim, Store, StoreError};
use serde_json::Value;

/// A failure reported by a work handler.
#[derive(Debug, Clone, thiserror::Error)]
#[error("{message}")]
pub struct HandlerError {
    /// Text recorded on the failed attempt.
    pub message: String,
}

impl HandlerError {
    /// Creates a handler failure from a displayable message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// How a handler finished a claimed work item.
#[derive(Debug, Clone)]
pub enum HandlerOutcome {
    /// Return a result for the worker runtime to record as completion.
    Complete(Value),
    /// The handler atomically recorded completion and any successor work itself.
    Committed,
}

/// Executes claimed work. Implementations must make repeated attempts safe.
#[async_trait]
#[allow(clippy::double_must_use)]
pub trait WorkHandler: Send + Sync {
    /// Runs one claimed operation and reports whether completion is already recorded.
    async fn handle(&self, claim: &Claim) -> Result<HandlerOutcome, HandlerError>;
}

/// Errors that stop a worker before it can record an outcome.
#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    /// A store operation failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The worker no longer owns the active lease.
    #[error("work lease was lost during execution")]
    LeaseLost,
}

/// Configuration for one worker execution loop.
#[derive(Debug, Clone)]
pub struct WorkerOptions {
    /// Stable worker identifier recorded on leases.
    pub worker_id: String,
    /// Work kinds this worker is willing to claim.
    pub kinds: Vec<WorkKind>,
    /// Duration of each lease.
    pub lease: Duration,
    /// Queue partitions this worker is willing to claim.
    pub queues: Vec<String>,
    /// Delay before retrying a handler failure.
    pub retry_delay: Duration,
}

impl WorkerOptions {
    fn renewal_interval(&self) -> Duration {
        (self.lease / 3).max(Duration::from_millis(1))
    }
}

/// Claims and executes one available work item, if any.
///
/// Returns `true` when an item was claimed and an outcome was recorded, including a
/// handler failure scheduled for retry. Returns `false` when no work was available.
#[tracing::instrument(skip_all, level = "debug", fields(worker_id = %options.worker_id, kinds = options.kinds.len(), queues = options.queues.len()))]
pub async fn run_once<H: WorkHandler>(
    store: &Store,
    handler: &H,
    options: &WorkerOptions,
) -> Result<bool, WorkerError> {
    let queues = if options.queues.is_empty() {
        vec!["default".to_owned()]
    } else {
        options.queues.clone()
    };
    let Some(claim) = store
        .claim_from(&options.worker_id, &options.kinds, &queues, options.lease)
        .await?
    else {
        tracing::trace!(worker_id = %options.worker_id, "no work available");
        return Ok(false);
    };
    tracing::debug!(worker_id = %options.worker_id, job_id = %claim.job_id, kind = ?claim.kind, "claimed work");
    let outcome = execute_with_renewal(store, handler, &claim, options).await;
    match outcome {
        Ok(HandlerOutcome::Complete(result)) => {
            store.complete(&claim, result).await?;
            Ok(true)
        }
        Ok(HandlerOutcome::Committed) => Ok(true),
        Err(ExecutionError::Store(error)) => Err(WorkerError::Store(error)),
        Err(ExecutionError::LeaseLost) => {
            tracing::warn!(worker_id = %options.worker_id, job_id = %claim.job_id, "work lease lost");
            Err(WorkerError::LeaseLost)
        }
        Err(ExecutionError::Handler(error)) => {
            tracing::warn!(worker_id = %options.worker_id, job_id = %claim.job_id, %error, "work handler failed");
            store
                .fail(&claim, &error.message, options.retry_delay)
                .await?;
            Ok(true)
        }
    }
}

enum ExecutionError {
    Store(StoreError),
    LeaseLost,
    Handler(HandlerError),
}

#[tracing::instrument(skip_all, level = "debug", fields(worker_id = %options.worker_id, work_id = %claim.work_id, job_id = %claim.job_id))]
async fn execute_with_renewal<H: WorkHandler>(
    store: &Store,
    handler: &H,
    claim: &Claim,
    options: &WorkerOptions,
) -> Result<HandlerOutcome, ExecutionError> {
    let work = handler.handle(claim);
    tokio::pin!(work);
    let renew_every = options.renewal_interval();
    loop {
        tokio::select! {
            result = &mut work => return result.map_err(ExecutionError::Handler),
            () = tokio::time::sleep(renew_every) => {
                let renewed = store.renew(claim, options.lease).await
                    .map_err(ExecutionError::Store)?;
                if !renewed {
                    return Err(ExecutionError::LeaseLost);
                }
                if let Some(id) = store
                    .job_quota_reservation(claim.job_id)
                    .await
                    .map_err(ExecutionError::Store)?
                {
                    let ttl = i64::try_from(options.lease.as_secs())
                        .unwrap_or(300)
                        .saturating_add(300);
                    if !store
                        .renew_quota(id, ttl)
                        .await
                        .map_err(ExecutionError::Store)?
                    {
                        return Err(ExecutionError::Store(sap_store::StoreError::Validation(
                            "quota reservation expired".into(),
                        )));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use sap_domain::{AudioObject, AudioObjectId, WorkKind};
    use sap_store::Store;
    use serde_json::json;

    use super::*;

    struct SlowHandler {
        ran: Arc<AtomicBool>,
    }

    #[async_trait]
    impl WorkHandler for SlowHandler {
        async fn handle(&self, _claim: &Claim) -> Result<HandlerOutcome, HandlerError> {
            tokio::time::sleep(Duration::from_millis(2_500)).await;
            self.ran.store(true, Ordering::SeqCst);
            Ok(HandlerOutcome::Complete(json!({"text": "done"})))
        }
    }

    #[tokio::test]
    async fn long_handler_keeps_its_lease_renewed() {
        let url = std::env::var("TEST_DATABASE_URL")
            .unwrap_or_else(|_| "postgres://sap:sap@localhost:5432/sap_test".into());
        let store = Store::connect(&url).await.unwrap();
        let mut db_lock = store.pool().acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(424242)")
            .execute(&mut *db_lock)
            .await
            .unwrap();
        sqlx::query("TRUNCATE audio_objects, jobs, work_items CASCADE")
            .execute(store.pool())
            .await
            .unwrap();

        let tenant = sap_domain::TenantId::new();
        store
            .create_tenant(tenant, &format!("worker-{}", uuid::Uuid::new_v4()))
            .await
            .unwrap();
        let app = sap_domain::AppId::new();
        store
            .create_app(app, tenant, &format!("worker-{}", uuid::Uuid::new_v4()))
            .await
            .unwrap();
        let owner = sap_domain::ResourceOwner {
            tenant_id: tenant,
            app_id: app,
        };
        let audio = AudioObject {
            id: AudioObjectId::new(),
            destination: "local".into(),
            object_key: format!("{}.wav", uuid::Uuid::new_v4()),
            media_type: "audio/wav".into(),
            size_bytes: 1,
        };
        store.create_audio(owner, &audio).await.unwrap();
        let job = store.create_job(owner, audio.id, json!({})).await.unwrap();

        let ran = Arc::new(AtomicBool::new(false));
        let handler = SlowHandler { ran: ran.clone() };
        let options = WorkerOptions {
            worker_id: "worker-a".into(),
            kinds: vec![WorkKind::Transcribe],
            lease: Duration::from_secs(1),
            queues: vec!["default".into()],
            retry_delay: Duration::ZERO,
        };

        let worker_store = store.clone();
        let worker = tokio::spawn(async move { run_once(&worker_store, &handler, &options).await });
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert!(
            store
                .claim("worker-b", &[WorkKind::Transcribe], Duration::from_secs(1))
                .await
                .unwrap()
                .is_none(),
            "renewed lease must remain exclusive"
        );
        assert!(worker.await.unwrap().unwrap());
        assert!(ran.load(Ordering::SeqCst));

        let result: Value = sqlx::query_scalar("SELECT result FROM work_items WHERE job_id = $1")
            .bind(job.0)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(result, json!({"text": "done"}));
    }
}
