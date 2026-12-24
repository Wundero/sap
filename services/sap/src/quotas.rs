//! API helpers for durable quota accounting.

use sap_domain::ResourceOwner;
use sap_store::QuotaRequest;
use uuid::Uuid;

use crate::api::{ApiError, AppState};

/// Fixed-minute request rate dimension.
pub const REQUESTS_PER_MINUTE: &str = "requests_per_minute";

/// Supported quota dimensions and their accounting windows.
pub const DIMENSIONS: &[&str] = &[
    REQUESTS_PER_MINUTE,
    "uploaded_bytes_month",
    "processed_audio_seconds_month",
    "llm_tokens_month",
    "tts_characters_month",
    "concurrent_jobs",
    "concurrent_live_sessions",
    "stored_bytes",
    "ws_connections",
];

/// Returns whether a dimension is known.
#[must_use]
pub fn valid_dimension(dimension: &str) -> bool {
    DIMENSIONS.contains(&dimension)
}

/// Estimates and charges LLM tokens for a completed reply.
// shortcut: provider usage counts are unavailable, so tokens are estimated at four characters each; switch when agent responses expose usage.
pub(crate) async fn account_llm_estimate(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    input: &str,
    output: &str,
) -> Result<(), ApiError> {
    let characters = input.chars().count().saturating_add(output.chars().count());
    let tokens = i64::try_from(characters.div_ceil(4)).unwrap_or(i64::MAX);
    if tokens == 0 {
        return Ok(());
    }
    let reservation =
        Reservation::create(state, owner, user_ref, "llm_tokens_month", tokens, 300).await?;
    reservation.commit().await
}

/// Reservation guard used by operations that learn their actual amount after work.
pub(crate) struct Reservation {
    state: AppState,
    id: Uuid,
    settled: bool,
}

impl Reservation {
    /// Creates a reservation with a bounded lifetime.
    pub(crate) async fn create(
        state: &AppState,
        owner: ResourceOwner,
        user_ref: Option<&str>,
        dimension: &str,
        amount: i64,
        ttl_seconds: i64,
    ) -> Result<Self, ApiError> {
        let id = Uuid::new_v4();
        state
            .store
            .reserve_quota(
                id,
                owner,
                user_ref,
                &[QuotaRequest {
                    dimension: dimension.to_owned(),
                    amount,
                }],
                ttl_seconds.max(1),
            )
            .await?;
        Ok(Self {
            state: state.clone(),
            id,
            settled: false,
        })
    }

    /// Returns the reservation identifier.
    pub(crate) fn id(&self) -> Uuid {
        self.id
    }

    /// Prevents automatic release when ownership moves to a durable resource.
    pub(crate) fn disarm(mut self) -> Uuid {
        self.settled = true;
        self.id
    }

    /// Commits the reservation.
    pub(crate) async fn commit(mut self) -> Result<(), ApiError> {
        self.settled = true;
        self.state.store.commit_quota(self.id).await?;
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let state = self.state.clone();
        let id = self.id;
        tokio::spawn(async move {
            let _ = state.store.release_quota(id).await;
        });
    }
}
