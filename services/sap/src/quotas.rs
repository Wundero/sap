//! API helpers for durable quota accounting.

use rust_decimal::Decimal;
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

/// Estimates LLM tokens from character counts using a four-characters-per-token shortcut.
// shortcut: provider usage counts are unavailable, so tokens are estimated at four characters each; switch when agent responses expose usage.
#[must_use]
pub(crate) fn estimate_llm_tokens(input: &str, output: &str) -> i64 {
    let characters = input.chars().count().saturating_add(output.chars().count());
    i64::try_from(characters.div_ceil(4)).unwrap_or(i64::MAX)
}

/// Reserves an input-based LLM token estimate before calling the provider.
pub(crate) async fn reserve_llm_tokens(
    state: &AppState,
    owner: ResourceOwner,
    user_ref: Option<&str>,
    input: &str,
) -> Result<Reservation, ApiError> {
    let estimate = estimate_llm_tokens(input, "").max(1);
    let expected = crate::spend::expected_chat_cost(state, owner.tenant_id, estimate).await;
    Reservation::create_with_cost(
        state,
        owner,
        user_ref,
        "llm_tokens_month",
        estimate,
        300,
        expected,
    )
    .await
}

/// Reservation guard used by operations that learn their actual amount after work.
pub(crate) struct Reservation {
    state: AppState,
    id: Uuid,
    dimension: String,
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
        let id = Uuid::now_v7();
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
            dimension: dimension.to_owned(),
            settled: false,
        })
    }

    /// Creates a reservation that also reserves expected tenant spend.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_with_cost(
        state: &AppState,
        owner: ResourceOwner,
        user_ref: Option<&str>,
        dimension: &str,
        amount: i64,
        ttl_seconds: i64,
        expected_tenant_price_usd: Decimal,
    ) -> Result<Self, ApiError> {
        let id = Uuid::now_v7();
        state
            .store
            .reserve_quota_with_spend(
                id,
                owner,
                user_ref,
                &[QuotaRequest {
                    dimension: dimension.to_owned(),
                    amount,
                }],
                ttl_seconds.max(1),
                expected_tenant_price_usd,
            )
            .await?;
        Ok(Self {
            state: state.clone(),
            id,
            dimension: dimension.to_owned(),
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

    /// Converts the reservation to actual consumption.
    pub(crate) async fn settle(mut self, amount: i64) -> Result<(), ApiError> {
        self.settled = true;
        self.state
            .store
            .settle_quota(
                self.id,
                &[QuotaRequest {
                    dimension: self.dimension.clone(),
                    amount: amount.max(0),
                }],
            )
            .await?;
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
