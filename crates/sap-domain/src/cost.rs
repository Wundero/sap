//! Exact-decimal USD pricing, machine price splitting, and operation cost estimators.
//!
//! All monetary values are [`Decimal`] USD amounts. Rounding happens only in
//! display helpers; stored cost facts and markups keep full decimal precision.
//!
//! Usage ledger amounts are recorded as `f64`. They are converted to decimal
//! once at the costing boundary with [`usage_decimal`], which rounds to
//! [`USAGE_DECIMAL_PLACES`] fractional digits (half-even). Reconciliation uses
//! the same conversion for every component, and idle cost is derived from the
//! full machine cost minus the quantized attributed and overhead components, so
//! attributed plus idle still reconciles exactly to the full machine cost.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};

use crate::network::{NetworkClass, NetworkDirection, ObjectRequestKind};
use crate::usage::{
    METERED_OPERATIONS, MeteredOperationSpec, OverheadCause, USAGE_DIMENSIONS, UsageBilling,
};

pub use rust_decimal::Decimal as UsdDecimal;

/// Fractional decimal digits kept when converting measured `f64` usage amounts.
pub const USAGE_DECIMAL_PLACES: u32 = 9;
/// Seconds in one hour.
pub const SECONDS_PER_HOUR: i64 = 3_600;
/// Bytes in one GiB/GB used for storage and network rate conversion.
pub const BYTES_PER_GB: i64 = 1024 * 1024 * 1024;
/// Average hours in a month used to convert byte-hours to GB-months.
pub const HOURS_PER_MONTH: i64 = 730;
/// Default share of a comparable non-GPU machine price assigned to CPU; the rest
/// is assigned to RAM. Operators can override the resulting component rates.
pub const DEFAULT_CPU_SHARE: Decimal = Decimal::from_parts(5, 0, 0, false, 1);
/// Documented Fargate Spot discount when no explicit value is configured.
pub const DEFAULT_FARGATE_SPOT_DISCOUNT_PERCENT: Decimal = Decimal::from_parts(700, 0, 0, false, 1);

/// Errors produced by the cost engine.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CostError {
    /// No estimator is registered for a metered operation.
    #[error("no cost estimator registered for operation '{0}'")]
    MissingEstimator(String),
    /// A usage amount was not a finite number.
    #[error("invalid usage amount: {0}")]
    InvalidAmount(String),
    /// Cost configuration was invalid.
    #[error("invalid cost configuration: {0}")]
    InvalidConfiguration(String),
    /// A cost request was invalid.
    #[error("invalid cost request: {0}")]
    InvalidRequest(String),
}

/// Converts a measured `f64` ledger amount to a quantized decimal amount.
///
/// This is the single conversion boundary from the usage ledger's `f64` values
/// to exact-decimal costing. Signed correction amounts are accepted.
pub fn usage_decimal(amount: f64) -> Result<Decimal, CostError> {
    if !amount.is_finite() {
        return Err(CostError::InvalidAmount(amount.to_string()));
    }
    let decimal = Decimal::from_f64_retain(amount)
        .ok_or_else(|| CostError::InvalidAmount(amount.to_string()))?;
    Ok(decimal.round_dp_with_strategy(USAGE_DECIMAL_PLACES, RoundingStrategy::MidpointNearestEven))
}

/// Parses a decimal cost value.
pub fn parse_decimal(value: &str) -> Result<Decimal, CostError> {
    Decimal::from_str(value.trim())
        .map_err(|error| CostError::InvalidConfiguration(format!("invalid decimal: {error}")))
}

/// Formats a USD amount for display with the requested fractional digits.
///
/// Stored values are never rounded; call this only at a display boundary.
#[must_use]
pub fn format_usd_display(amount: Decimal, decimals: u32) -> String {
    let rounded = amount.round_dp_with_strategy(decimals, RoundingStrategy::MidpointAwayFromZero);
    let decimals = usize::try_from(decimals).unwrap_or(0);
    format!("{rounded:.decimals$}")
}

/// Formats a USD amount as a `$`-prefixed display string.
#[must_use]
pub fn format_usd(amount: Decimal) -> String {
    let rounded = amount.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero);
    let sign = if rounded.is_sign_negative() && !rounded.is_zero() {
        "-"
    } else {
        ""
    };
    format!("{sign}${:.2}", rounded.abs())
}

/// Price source selected for a cost line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriceSource {
    /// Explicit operator configuration or database override.
    OperatorOverride,
    /// Live or cached AWS on-demand price.
    AwsOnDemand,
    /// Live or cached AWS spot price.
    AwsSpot,
    /// Documented AWS fixture rate used when live pricing is unavailable.
    AwsDocumented,
    /// No price is configured or known; the amount is `$0` and marked unpriced.
    Unpriced,
}

impl PriceSource {
    /// Stable database and wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OperatorOverride => "operator_override",
            Self::AwsOnDemand => "aws_on_demand",
            Self::AwsSpot => "aws_spot",
            Self::AwsDocumented => "aws_documented",
            Self::Unpriced => "unpriced",
        }
    }

    /// Parses a stored price source.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "operator_override" => Some(Self::OperatorOverride),
            "aws_on_demand" => Some(Self::AwsOnDemand),
            "aws_spot" => Some(Self::AwsSpot),
            "aws_documented" => Some(Self::AwsDocumented),
            "unpriced" => Some(Self::Unpriced),
            _ => None,
        }
    }
}

/// Cost category used for breakdowns and reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostCategory {
    /// GPU time.
    Gpu,
    /// CPU time.
    Cpu,
    /// Memory.
    Ram,
    /// Temporary or shared local disk.
    Disk,
    /// Object-storage byte-hours and requests.
    ObjectStorage,
    /// Network transfer.
    Network,
    /// Hosted/external service usage.
    ExternalService,
    /// Outbound email delivery.
    Email,
}

impl CostCategory {
    /// Stable database and wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Cpu => "cpu",
            Self::Ram => "ram",
            Self::Disk => "disk",
            Self::ObjectStorage => "object_storage",
            Self::Network => "network",
            Self::ExternalService => "external_service",
            Self::Email => "email",
        }
    }

    /// Parses a stored category.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "gpu" => Some(Self::Gpu),
            "cpu" => Some(Self::Cpu),
            "ram" => Some(Self::Ram),
            "disk" => Some(Self::Disk),
            "object_storage" => Some(Self::ObjectStorage),
            "network" => Some(Self::Network),
            "external_service" => Some(Self::ExternalService),
            "email" => Some(Self::Email),
            _ => None,
        }
    }
}

/// Cost unit stored alongside a quantity and unit price.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostUnit {
    /// GPU-hours.
    GpuHour,
    /// vCPU-hours.
    VcpuHour,
    /// GB-hours.
    GbHour,
    /// GB-months.
    GbMonth,
    /// Object-storage requests.
    Request,
    /// Network GB.
    Gb,
    /// Messages/items.
    Message,
    /// Generic external provider units.
    Unit,
    /// Provider tokens.
    Token,
    /// Usage seconds (used for operation unit rates without time conversion).
    Second,
    /// Generic usage item.
    Item,
}

impl CostUnit {
    /// Stable database and wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GpuHour => "gpu_hour",
            Self::VcpuHour => "vcpu_hour",
            Self::GbHour => "gb_hour",
            Self::GbMonth => "gb_month",
            Self::Request => "request",
            Self::Gb => "gb",
            Self::Message => "message",
            Self::Unit => "unit",
            Self::Token => "token",
            Self::Second => "second",
            Self::Item => "item",
        }
    }
}

/// Billing class for an admin-only idle or overhead cost line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum CostBillingClass {
    /// Tenant-attributed usage that is billable.
    #[default]
    Attributed,
    /// Machine idle time; admin-only.
    Idle,
    /// Deployment overhead; admin-only, broken down by cause.
    Overhead(OverheadCause),
}

impl CostBillingClass {
    /// Stable database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Attributed => "attributed",
            Self::Idle => "idle",
            Self::Overhead(_) => "overhead",
        }
    }

    /// Overhead cause, if this is overhead.
    #[must_use]
    pub const fn overhead_cause(self) -> Option<OverheadCause> {
        match self {
            Self::Overhead(cause) => Some(cause),
            Self::Attributed | Self::Idle => None,
        }
    }

    /// Whether this billing class is admin-only and never tenant-billed.
    #[must_use]
    pub const fn admin_only(self) -> bool {
        !matches!(self, Self::Attributed)
    }

    /// Converts a ledger billing class to a cost billing class.
    #[must_use]
    pub const fn from_usage_billing(billing: UsageBilling) -> Self {
        match billing {
            UsageBilling::Billable => Self::Attributed,
            UsageBilling::Overhead(cause) => Self::Overhead(cause),
        }
    }

    /// Parses a stored billing class and overhead cause.
    #[must_use]
    pub fn parse(billing_class: &str, overhead_cause: Option<&str>) -> Option<Self> {
        match billing_class {
            "attributed" => Some(Self::Attributed),
            "idle" => Some(Self::Idle),
            "overhead" => parse_overhead_cause(overhead_cause?).map(Self::Overhead),
            _ => None,
        }
    }
}

fn parse_overhead_cause(value: &str) -> Option<OverheadCause> {
    match value {
        "failed_attempt" => Some(OverheadCause::FailedAttempt),
        "shadow_model" => Some(OverheadCause::ShadowModel),
        "reembedding" => Some(OverheadCause::Reembedding),
        "evaluation" => Some(OverheadCause::Evaluation),
        "email" => Some(OverheadCause::Email),
        "shared_service" => Some(OverheadCause::SharedService),
        _ => None,
    }
}

/// Cloud provider responsible for a machine or service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineProvider {
    /// Amazon Web Services; AWS list/spot prices may be used.
    Aws,
    /// Any other or unknown provider; only operator prices apply.
    #[default]
    Other,
}

/// AWS purchase type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PurchaseType {
    /// On-demand list price.
    #[default]
    OnDemand,
    /// EC2/Fargate Spot price.
    Spot,
}

impl PurchaseType {
    /// Stable database and wire string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OnDemand => "on_demand",
            Self::Spot => "spot",
        }
    }

    /// Parses a stored purchase type.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "on_demand" | "ondemand" | "on-demand" => Some(Self::OnDemand),
            "spot" => Some(Self::Spot),
            _ => None,
        }
    }
}

/// Origin of an AWS instance price.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AwsRateOrigin {
    /// Fetched live from the AWS pricing API.
    Live,
    /// Loaded from the durable price cache.
    Cached,
    /// Built-in documented fixture rate.
    #[default]
    Documented,
}

/// AWS cost configuration and discount setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AwsCostConfig {
    /// Whether AWS pricing may be used for AWS machines.
    pub enabled: bool,
    /// Provider selection: `aws`, `other`, or `auto` (detect from instance type).
    pub provider: Option<String>,
    /// Default AWS region (also accepts `SAP_NETWORK_REGION`).
    pub region: Option<String>,
    /// Purchase type for machines that do not specify one.
    pub purchase_type: PurchaseType,
    /// Discount applied to AWS list/spot prices (for example Savings Plans/EDP).
    pub discount_percent: Decimal,
    /// Fargate Spot discount; defaults to 70% when omitted.
    pub fargate_spot_discount_percent: Option<Decimal>,
    /// Cache lifetime for fetched AWS prices in seconds.
    pub cache_ttl_seconds: u64,
    /// Optional Price List API endpoint override.
    pub price_list_endpoint: Option<String>,
    /// Optional EC2 Spot Price History endpoint override.
    pub spot_endpoint: Option<String>,
}

impl Default for AwsCostConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            provider: None,
            region: None,
            purchase_type: PurchaseType::OnDemand,
            discount_percent: Decimal::ZERO,
            fargate_spot_discount_percent: None,
            cache_ttl_seconds: 6 * 60 * 60,
            price_list_endpoint: None,
            spot_endpoint: None,
        }
    }
}

/// An AWS instance price record from a live API, cache, or documented fixture.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AwsInstanceRate {
    /// Instance type (for example `g6.xlarge`).
    pub instance_type: String,
    /// AWS region (for example `us-east-1`).
    pub region: String,
    /// vCPU count.
    pub vcpus: u32,
    /// RAM in GB.
    pub ram_gb: Decimal,
    /// GPU count.
    pub gpu_count: u32,
    /// On-demand hourly USD price.
    pub on_demand_hourly: Decimal,
    /// Optional spot hourly USD price.
    pub spot_hourly: Option<Decimal>,
    /// Comparable non-GPU instance type used for the CPU/RAM split.
    pub compute_comparable: Option<String>,
    /// Where this rate came from.
    #[serde(default)]
    pub origin: AwsRateOrigin,
}

/// Fargate vCPU/GB hourly documented fixture rates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FargateRate {
    /// Hourly USD per vCPU.
    pub usd_per_vcpu_hour: Decimal,
    /// Hourly USD per GB RAM.
    pub usd_per_gb_hour: Decimal,
}

/// Returns the documented AWS fixture rates.
///
/// These are illustrative documented fixtures for tests and offline outage
/// fallback, not a live bill. See `docs/costs.md` for the comparison plan.
#[must_use]
pub fn documented_aws_rates() -> Vec<AwsInstanceRate> {
    let rate = |instance_type: &str,
                vcpus: u32,
                ram_gb: &str,
                gpu_count: u32,
                on_demand: &str,
                spot: Option<&str>,
                comparable: Option<&str>| AwsInstanceRate {
        instance_type: instance_type.to_owned(),
        region: "us-east-1".to_owned(),
        vcpus,
        ram_gb: parse_decimal(ram_gb).expect("fixture decimal"),
        gpu_count,
        on_demand_hourly: parse_decimal(on_demand).expect("fixture decimal"),
        spot_hourly: spot.map(|value| parse_decimal(value).expect("fixture decimal")),
        compute_comparable: comparable.map(str::to_owned),
        origin: AwsRateOrigin::Documented,
    };
    vec![
        rate("m5.xlarge", 4, "16", 0, "0.192", Some("0.0576"), None),
        rate("m5.2xlarge", 8, "32", 0, "0.384", Some("0.1152"), None),
        rate("m6i.xlarge", 4, "16", 0, "0.192", Some("0.0576"), None),
        rate("c5.xlarge", 4, "8", 0, "0.17", Some("0.051"), None),
        rate(
            "g4dn.xlarge",
            4,
            "16",
            1,
            "0.526",
            Some("0.1578"),
            Some("m5.xlarge"),
        ),
        rate(
            "g5.xlarge",
            4,
            "16",
            1,
            "1.006",
            Some("0.3018"),
            Some("m5.xlarge"),
        ),
        rate(
            "g6.xlarge",
            4,
            "16",
            1,
            "0.8048",
            Some("0.2414"),
            Some("m5.xlarge"),
        ),
        rate(
            "p3.2xlarge",
            8,
            "61",
            1,
            "3.06",
            Some("0.918"),
            Some("m5.2xlarge"),
        ),
    ]
}

/// Returns documented Fargate Linux x86_64 fixture rates.
#[must_use]
pub fn documented_fargate_rates() -> FargateRate {
    FargateRate {
        usd_per_vcpu_hour: parse_decimal("0.04048").expect("fixture decimal"),
        usd_per_gb_hour: parse_decimal("0.004445").expect("fixture decimal"),
    }
}

/// Explicit operator machine/group price override.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachinePriceOverride {
    /// Machine id, machine group name, `group:<name>`, or simple `*` glob.
    #[serde(rename = "match")]
    pub match_pattern: String,
    /// USD per vCPU-hour.
    pub usd_per_vcpu_hour: Option<Decimal>,
    /// USD per GB-hour.
    pub usd_per_gb_hour: Option<Decimal>,
    /// USD per GPU-hour.
    pub usd_per_gpu_hour: Option<Decimal>,
    /// Optional explicit whole-machine hourly price.
    pub whole_usd_per_hour: Option<Decimal>,
    /// Optional override for the comparable non-GPU hourly price used to split
    /// CPU/RAM from GPU for a whole-instance price.
    pub usd_per_compute_hour: Option<Decimal>,
    /// Optional GPU share of a whole-machine price (`0..=1`).
    pub gpu_share: Option<Decimal>,
}

impl MachinePriceOverride {
    /// Returns whether this override matches a machine id or one of its groups.
    #[must_use]
    pub fn matches(&self, machine: &MachineContext) -> bool {
        let pattern = self.match_pattern.trim();
        if pattern.is_empty() {
            return false;
        }
        if let Some(group) = pattern.strip_prefix("group:") {
            return machine.groups.iter().any(|item| item == group.trim());
        }
        if pattern == "*" {
            return true;
        }
        if pattern.contains('*') || pattern.contains('?') {
            return glob_match(pattern, &machine.machine_id)
                || machine
                    .groups
                    .iter()
                    .any(|group| glob_match(pattern, group));
        }
        pattern == machine.machine_id
            || pattern.eq_ignore_ascii_case(&machine.instance_type)
            || machine.groups.iter().any(|group| group == pattern)
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern.as_bytes();
    let text = text.as_bytes();
    let mut pattern_index = 0_usize;
    let mut text_index = 0_usize;
    let mut star = None;
    let mut star_text = 0_usize;
    while text_index < text.len() {
        if pattern_index < pattern.len()
            && (pattern[pattern_index] == b'?' || pattern[pattern_index] == text[text_index])
        {
            pattern_index += 1;
            text_index += 1;
        } else if pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
            star = Some(pattern_index);
            pattern_index += 1;
            star_text = text_index;
        } else if let Some(star_index) = star {
            pattern_index = star_index + 1;
            star_text += 1;
            text_index = star_text;
        } else {
            return false;
        }
    }
    while pattern_index < pattern.len() && pattern[pattern_index] == b'*' {
        pattern_index += 1;
    }
    pattern_index == pattern.len()
}

/// Storage price override for a destination.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StoragePrice {
    /// USD per GB-month.
    pub usd_per_gb_month: Option<Decimal>,
    /// USD per write request for this destination.
    pub usd_per_request_write: Option<Decimal>,
    /// USD per read request for this destination.
    pub usd_per_request_read: Option<Decimal>,
    /// USD per list request for this destination.
    pub usd_per_request_list: Option<Decimal>,
}

/// Custom prices for object-storage requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RequestPrices {
    /// USD per write request.
    pub usd_per_write: Option<Decimal>,
    /// USD per read request.
    pub usd_per_read: Option<Decimal>,
    /// USD per list request.
    pub usd_per_list: Option<Decimal>,
}

impl RequestPrices {
    /// Returns the configured rate for one request kind.
    #[must_use]
    pub fn rate(&self, kind: ObjectRequestKind) -> Option<Decimal> {
        match kind {
            ObjectRequestKind::Write => self.usd_per_write,
            ObjectRequestKind::Read => self.usd_per_read,
            ObjectRequestKind::List => self.usd_per_list,
        }
    }
}

/// Custom network transfer prices by destination class and direction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkPrices {
    /// USD per GB internet inbound.
    pub usd_per_gb_internet_in: Option<Decimal>,
    /// USD per GB internet outbound.
    pub usd_per_gb_internet_out: Option<Decimal>,
    /// USD per GB same-region inbound.
    pub usd_per_gb_same_region_in: Option<Decimal>,
    /// USD per GB same-region outbound.
    pub usd_per_gb_same_region_out: Option<Decimal>,
    /// USD per GB other-region inbound.
    pub usd_per_gb_other_region_in: Option<Decimal>,
    /// USD per GB other-region outbound.
    pub usd_per_gb_other_region_out: Option<Decimal>,
}

impl NetworkPrices {
    /// Returns the configured rate for a network class and direction.
    #[must_use]
    pub fn rate(&self, class: NetworkClass, direction: NetworkDirection) -> Option<Decimal> {
        match (class, direction) {
            (NetworkClass::Internet, NetworkDirection::In) => self.usd_per_gb_internet_in,
            (NetworkClass::Internet, NetworkDirection::Out) => self.usd_per_gb_internet_out,
            (NetworkClass::SameRegion, NetworkDirection::In) => self.usd_per_gb_same_region_in,
            (NetworkClass::SameRegion, NetworkDirection::Out) => self.usd_per_gb_same_region_out,
            (NetworkClass::OtherRegion, NetworkDirection::In) => self.usd_per_gb_other_region_in,
            (NetworkClass::OtherRegion, NetworkDirection::Out) => self.usd_per_gb_other_region_out,
        }
    }
}

/// Custom email price.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EmailPrice {
    /// USD per outbound message.
    pub usd_per_message: Option<Decimal>,
}

/// Custom price for one external service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExternalServicePrice {
    /// USD per generic external unit.
    pub usd_per_unit: Option<Decimal>,
    /// USD per token.
    pub usd_per_token: Option<Decimal>,
}

/// Complete price book loaded from operator configuration plus overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PriceBook {
    /// Operator machine/group price overrides.
    pub machines: Vec<MachinePriceOverride>,
    /// Per-destination storage and request price overrides.
    pub storage: BTreeMap<String, StoragePrice>,
    /// Global object-storage request prices.
    pub requests: RequestPrices,
    /// Network transfer prices.
    pub network: NetworkPrices,
    /// Email prices.
    pub email: EmailPrice,
    /// External-service prices keyed by service/model/destination/stage name.
    pub external_services: BTreeMap<String, ExternalServicePrice>,
    /// Optional per-operation expected rates keyed by operation then dimension.
    #[serde(alias = "operations")]
    pub operation_prices: BTreeMap<String, BTreeMap<String, Decimal>>,
    /// AWS pricing and discount settings.
    pub aws: AwsCostConfig,
    /// Live/cached AWS rates loaded from the cache or API; not read from TOML.
    #[serde(skip)]
    pub aws_rates: Vec<AwsInstanceRate>,
}

impl PriceBook {
    /// Builds the documented AWS fixture price book.
    #[must_use]
    pub fn with_documented_aws() -> Self {
        Self {
            aws_rates: documented_aws_rates(),
            ..Self::default()
        }
    }

    /// Validates configuration values.
    pub fn validate(&self) -> Result<(), CostError> {
        if self.aws.discount_percent < Decimal::ZERO
            || self.aws.discount_percent > Decimal::from(100)
        {
            return Err(CostError::InvalidConfiguration(
                "costs.aws.discount_percent must be between 0 and 100".into(),
            ));
        }
        if let Some(discount) = self.aws.fargate_spot_discount_percent
            && (discount < Decimal::ZERO || discount > Decimal::from(100))
        {
            return Err(CostError::InvalidConfiguration(
                "costs.aws.fargate_spot_discount_percent must be between 0 and 100".into(),
            ));
        }
        if self.aws.cache_ttl_seconds == 0 {
            return Err(CostError::InvalidConfiguration(
                "costs.aws.cache_ttl_seconds must be positive".into(),
            ));
        }
        if let Some(provider) = &self.aws.provider {
            let normalized = provider.trim().to_ascii_lowercase();
            if !matches!(normalized.as_str(), "aws" | "other" | "none" | "auto") {
                return Err(CostError::InvalidConfiguration(format!(
                    "costs.aws.provider must be aws, other, none, or auto, got '{provider}'"
                )));
            }
        }
        for machine in &self.machines {
            if machine.match_pattern.trim().is_empty() {
                return Err(CostError::InvalidConfiguration(
                    "costs.machines[].match must not be empty".into(),
                ));
            }
            for (name, value) in [
                ("usd_per_vcpu_hour", machine.usd_per_vcpu_hour),
                ("usd_per_gb_hour", machine.usd_per_gb_hour),
                ("usd_per_gpu_hour", machine.usd_per_gpu_hour),
                ("whole_usd_per_hour", machine.whole_usd_per_hour),
                ("usd_per_compute_hour", machine.usd_per_compute_hour),
                ("gpu_share", machine.gpu_share),
            ] {
                if let Some(value) = value
                    && value < Decimal::ZERO
                {
                    return Err(CostError::InvalidConfiguration(format!(
                        "costs.machines[{}].{name} must not be negative",
                        machine.match_pattern
                    )));
                }
            }
            if let Some(share) = machine.gpu_share
                && share > Decimal::ONE
            {
                return Err(CostError::InvalidConfiguration(format!(
                    "costs.machines[{}].gpu_share must be between 0 and 1",
                    machine.match_pattern
                )));
            }
        }
        for (destination, price) in &self.storage {
            for (name, value) in [
                ("usd_per_gb_month", price.usd_per_gb_month),
                ("usd_per_request_write", price.usd_per_request_write),
                ("usd_per_request_read", price.usd_per_request_read),
                ("usd_per_request_list", price.usd_per_request_list),
            ] {
                if let Some(value) = value
                    && value < Decimal::ZERO
                {
                    return Err(CostError::InvalidConfiguration(format!(
                        "costs.storage.{destination}.{name} must not be negative"
                    )));
                }
            }
        }
        for (name, value) in [
            ("usd_per_write", self.requests.usd_per_write),
            ("usd_per_read", self.requests.usd_per_read),
            ("usd_per_list", self.requests.usd_per_list),
        ] {
            if let Some(value) = value
                && value < Decimal::ZERO
            {
                return Err(CostError::InvalidConfiguration(format!(
                    "costs.requests.{name} must not be negative"
                )));
            }
        }
        for (name, value) in [
            (
                "usd_per_gb_internet_in",
                self.network.usd_per_gb_internet_in,
            ),
            (
                "usd_per_gb_internet_out",
                self.network.usd_per_gb_internet_out,
            ),
            (
                "usd_per_gb_same_region_in",
                self.network.usd_per_gb_same_region_in,
            ),
            (
                "usd_per_gb_same_region_out",
                self.network.usd_per_gb_same_region_out,
            ),
            (
                "usd_per_gb_other_region_in",
                self.network.usd_per_gb_other_region_in,
            ),
            (
                "usd_per_gb_other_region_out",
                self.network.usd_per_gb_other_region_out,
            ),
            ("usd_per_message", self.email.usd_per_message),
        ] {
            if let Some(value) = value
                && value < Decimal::ZERO
            {
                return Err(CostError::InvalidConfiguration(format!(
                    "costs price {name} must not be negative"
                )));
            }
        }
        for (service, price) in &self.external_services {
            for (name, value) in [
                ("usd_per_unit", price.usd_per_unit),
                ("usd_per_token", price.usd_per_token),
            ] {
                if let Some(value) = value
                    && value < Decimal::ZERO
                {
                    return Err(CostError::InvalidConfiguration(format!(
                        "costs.external_services.{service}.{name} must not be negative"
                    )));
                }
            }
        }
        for (operation, rates) in &self.operation_prices {
            for (dimension, rate) in rates {
                if !USAGE_DIMENSIONS.contains(&dimension.as_str()) {
                    return Err(CostError::InvalidConfiguration(format!(
                        "costs.operations.{operation} uses unknown usage dimension '{dimension}'"
                    )));
                }
                if *rate < Decimal::ZERO {
                    return Err(CostError::InvalidConfiguration(format!(
                        "costs.operations.{operation}.{dimension} must not be negative"
                    )));
                }
            }
        }
        for rate in &self.aws_rates {
            if rate.on_demand_hourly < Decimal::ZERO
                || rate.spot_hourly.is_some_and(|price| price < Decimal::ZERO)
            {
                return Err(CostError::InvalidConfiguration(
                    "AWS instance rates must not be negative".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Cloud context for category pricing (for example AWS network rates).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudContext {
    /// Cloud provider.
    pub provider: MachineProvider,
    /// Cloud region.
    pub region: Option<String>,
}

/// Machine identity and capacity used for pricing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineContext {
    /// Stable machine id.
    pub machine_id: String,
    /// Machine groups for matching operator overrides.
    pub groups: Vec<String>,
    /// Cloud provider.
    pub provider: MachineProvider,
    /// Instance type label (`g6.xlarge`, `Fargate`, or unknown).
    pub instance_type: String,
    /// Cloud region.
    pub region: Option<String>,
    /// Purchase type for AWS pricing.
    pub purchase_type: PurchaseType,
    /// vCPU count.
    pub vcpus: Decimal,
    /// RAM in GB.
    pub ram_gb: Decimal,
    /// GPU count.
    pub gpu_count: Decimal,
    /// Optional platform label (for example `fargate`).
    pub platform: Option<String>,
}

impl MachineContext {
    /// Builds a machine context from heartbeat fields and hardware JSON.
    #[must_use]
    pub fn from_heartbeat(
        machine_id: &str,
        instance_type: &str,
        hardware: &serde_json::Value,
        aws: &AwsCostConfig,
    ) -> Self {
        let vcpus = hardware
            .get("cpu_count")
            .and_then(serde_json::Value::as_u64)
            .map_or(Decimal::ZERO, Decimal::from);
        let ram_gb = hardware
            .get("memory_total_bytes")
            .and_then(serde_json::Value::as_u64)
            .map_or(Decimal::ZERO, |bytes| {
                Decimal::from(bytes) / Decimal::from(BYTES_PER_GB)
            });
        let gpu_count = hardware
            .get("gpus")
            .and_then(serde_json::Value::as_array)
            .map_or(Decimal::ZERO, |gpus| Decimal::from(gpus.len()));
        let normalized_type = normalize_instance_type(instance_type);
        let is_fargate = normalized_type.contains("fargate");
        let provider = match aws.provider.as_deref().map(str::trim) {
            Some(value) if value.eq_ignore_ascii_case("aws") => MachineProvider::Aws,
            Some(value)
                if value.eq_ignore_ascii_case("other") || value.eq_ignore_ascii_case("none") =>
            {
                MachineProvider::Other
            }
            _ if aws.enabled
                && (is_fargate || known_aws_instance_type(&normalized_type, &aws.region)) =>
            {
                MachineProvider::Aws
            }
            _ => MachineProvider::Other,
        };
        Self {
            machine_id: machine_id.to_owned(),
            groups: Vec::new(),
            provider,
            instance_type: normalized_type,
            region: aws.region.clone(),
            purchase_type: aws.purchase_type,
            vcpus,
            ram_gb,
            gpu_count,
            platform: is_fargate.then(|| "fargate".to_owned()),
        }
    }
}

fn normalize_instance_type(instance_type: &str) -> String {
    let trimmed = instance_type.trim().to_ascii_lowercase();
    trimmed
        .strip_prefix("eks:")
        .or_else(|| trimmed.strip_prefix("eks/"))
        .unwrap_or(&trimmed)
        .trim()
        .to_owned()
}

fn known_aws_instance_type(instance_type: &str, _region: &Option<String>) -> bool {
    documented_aws_rates()
        .iter()
        .any(|rate| rate.instance_type.eq_ignore_ascii_case(instance_type))
}

/// Resolved per-machine rates including the CPU/RAM/GPU split.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineRateQuote {
    /// Selected price source.
    pub source: PriceSource,
    /// Whole-machine hourly cost recovered from capacity rates.
    pub whole_hourly_usd: Decimal,
    /// USD per vCPU-hour.
    pub cpu_per_vcpu_hour_usd: Decimal,
    /// USD per GB-hour.
    pub ram_per_gb_hour_usd: Decimal,
    /// USD per GPU-hour.
    pub gpu_per_gpu_hour_usd: Decimal,
    /// Comparable non-GPU compute hourly price used for the split.
    pub compute_hourly_usd: Decimal,
    /// vCPU capacity used to derive rates.
    pub vcpus: Decimal,
    /// RAM GB capacity used to derive rates.
    pub ram_gb: Decimal,
    /// GPU count used to derive rates.
    pub gpu_count: Decimal,
    /// Whether no usable machine price exists.
    pub unpriced: bool,
    /// Why the machine is unpriced, when applicable.
    pub unpriced_reason: Option<String>,
    /// Unknown instance type reported for visibility.
    pub unknown_instance_type: Option<String>,
    /// Non-fatal pricing warnings.
    pub warnings: Vec<String>,
    /// Snapshot details stored with cost lines.
    pub snapshot: serde_json::Value,
}

impl MachineRateQuote {
    /// Returns an unpriced zero quote.
    #[must_use]
    pub fn unpriced(
        machine: &MachineContext,
        reason: impl Into<String>,
        unknown_instance_type: Option<String>,
    ) -> Self {
        let reason = reason.into();
        Self {
            source: PriceSource::Unpriced,
            whole_hourly_usd: Decimal::ZERO,
            cpu_per_vcpu_hour_usd: Decimal::ZERO,
            ram_per_gb_hour_usd: Decimal::ZERO,
            gpu_per_gpu_hour_usd: Decimal::ZERO,
            compute_hourly_usd: Decimal::ZERO,
            vcpus: machine.vcpus,
            ram_gb: machine.ram_gb,
            gpu_count: machine.gpu_count,
            unpriced: true,
            unpriced_reason: Some(reason.clone()),
            unknown_instance_type,
            warnings: vec![reason],
            snapshot: serde_json::json!({ "unpriced": true }),
        }
    }

    /// Allocates an amount across GPU/CPU/RAM in proportion to capacity
    /// component costs, putting any decimal residual on the last component so
    /// the parts sum exactly to the amount.
    #[must_use]
    pub fn split_amount(&self, amount: Decimal) -> [(CostCategory, Decimal); 3] {
        let cpu_capacity = (self.vcpus * self.cpu_per_vcpu_hour_usd).max(Decimal::ZERO);
        let ram_capacity = (self.ram_gb * self.ram_per_gb_hour_usd).max(Decimal::ZERO);
        let gpu_capacity = (self.gpu_count * self.gpu_per_gpu_hour_usd).max(Decimal::ZERO);
        let total = cpu_capacity + ram_capacity + gpu_capacity;
        if total <= Decimal::ZERO {
            return [
                (CostCategory::Gpu, Decimal::ZERO),
                (CostCategory::Cpu, amount),
                (CostCategory::Ram, Decimal::ZERO),
            ];
        }
        let gpu_amount = amount * gpu_capacity / total;
        let cpu_amount = amount * cpu_capacity / total;
        let ram_amount = amount - gpu_amount - cpu_amount;
        [
            (CostCategory::Gpu, gpu_amount),
            (CostCategory::Cpu, cpu_amount),
            (CostCategory::Ram, ram_amount),
        ]
    }

    /// Hourly cost of the full machine capacity.
    #[must_use]
    pub fn capacity_hourly_usd(&self) -> Decimal {
        self.vcpus * self.cpu_per_vcpu_hour_usd
            + self.ram_gb * self.ram_per_gb_hour_usd
            + self.gpu_count * self.gpu_per_gpu_hour_usd
    }
}

/// Pricing engine combining a price book with exact arithmetic.
#[derive(Debug, Clone)]
pub struct PricingEngine {
    /// Effective price book.
    pub book: PriceBook,
}

impl PricingEngine {
    /// Creates an engine from a price book.
    #[must_use]
    pub fn new(book: PriceBook) -> Self {
        Self { book }
    }

    /// Resolves machine component rates honoring operator override, then AWS,
    /// then unpriced `$0`.
    #[must_use]
    pub fn machine_quote(&self, machine: &MachineContext) -> MachineRateQuote {
        let operator = self
            .book
            .machines
            .iter()
            .find(|candidate| candidate.matches(machine));
        let base = self.aws_quote(machine, operator);
        self.apply_operator_machine_override(machine, operator, base)
    }

    fn aws_quote(
        &self,
        machine: &MachineContext,
        operator: Option<&MachinePriceOverride>,
    ) -> Option<MachineRateQuote> {
        if machine.provider != MachineProvider::Aws || !self.book.aws.enabled {
            return None;
        }
        let instance_type = normalize_instance_type(&machine.instance_type);
        if instance_type.is_empty() || instance_type == "unknown" {
            return None;
        }
        if machine.platform.as_deref() == Some("fargate") || instance_type.contains("fargate") {
            return self.fargate_quote(machine);
        }
        let region = machine
            .region
            .clone()
            .or_else(|| self.book.aws.region.clone())
            .unwrap_or_else(|| "us-east-1".into())
            .to_ascii_lowercase();
        let purchase_type = machine.purchase_type;
        let rate = self.find_aws_rate(&instance_type, &region)?;
        let origin = rate.origin;
        let raw_whole = match purchase_type {
            PurchaseType::OnDemand => rate.on_demand_hourly,
            PurchaseType::Spot => match rate.spot_hourly {
                Some(price) => price,
                None => {
                    return Some(MachineRateQuote::unpriced(
                        machine,
                        format!(
                            "no AWS spot price for instance type '{instance_type}' in region '{region}'"
                        ),
                        Some(instance_type),
                    ));
                }
            },
        };
        let discount_factor = Decimal::ONE - self.book.aws.discount_percent / Decimal::from(100);
        let whole_hourly = raw_whole * discount_factor;
        let vcpus = if rate.vcpus > 0 {
            Decimal::from(rate.vcpus)
        } else {
            machine.vcpus
        };
        let ram_gb = if rate.ram_gb > Decimal::ZERO {
            rate.ram_gb
        } else {
            machine.ram_gb
        };
        let gpu_count = Decimal::from(rate.gpu_count);
        if vcpus <= Decimal::ZERO || ram_gb <= Decimal::ZERO {
            return Some(MachineRateQuote::unpriced(
                machine,
                format!("missing vCPU/RAM capacity for AWS instance type '{instance_type}'"),
                Some(instance_type),
            ));
        }
        let mut warnings = Vec::new();
        let (compute_hourly, mut gpu_per_gpu_hour) = if gpu_count > Decimal::ZERO {
            let comparable = rate
                .compute_comparable
                .as_deref()
                .and_then(|name| self.find_aws_rate(&normalize_instance_type(name), &region));
            let comparable_hourly = comparable.map_or_else(
                || {
                    warnings.push(format!(
                        "no comparable non-GPU instance rate for '{instance_type}'; treating whole price as compute"
                    ));
                    whole_hourly
                },
                |comparable| {
                    let comparable_whole = match purchase_type {
                        PurchaseType::OnDemand => comparable.on_demand_hourly,
                        PurchaseType::Spot => comparable.spot_hourly.unwrap_or(comparable.on_demand_hourly),
                    };
                    (comparable_whole * discount_factor).min(whole_hourly)
                },
            );
            let gpu_total = (whole_hourly - comparable_hourly).max(Decimal::ZERO);
            (comparable_hourly, gpu_total / gpu_count)
        } else {
            (whole_hourly, Decimal::ZERO)
        };
        let mut cpu_per_vcpu_hour = compute_hourly * DEFAULT_CPU_SHARE / vcpus;
        let mut ram_per_gb_hour = compute_hourly * (Decimal::ONE - DEFAULT_CPU_SHARE) / ram_gb;
        let mut source = match origin {
            AwsRateOrigin::Live | AwsRateOrigin::Cached => match purchase_type {
                PurchaseType::OnDemand => PriceSource::AwsOnDemand,
                PurchaseType::Spot => PriceSource::AwsSpot,
            },
            AwsRateOrigin::Documented => PriceSource::AwsDocumented,
        };
        let mut compute_hourly_out = compute_hourly;
        if let Some(operator) = operator {
            let mut overridden = false;
            if let Some(compute_override) = operator.usd_per_compute_hour {
                compute_hourly_out = compute_override.min(whole_hourly);
                cpu_per_vcpu_hour = compute_hourly_out * DEFAULT_CPU_SHARE / vcpus;
                ram_per_gb_hour = compute_hourly_out * (Decimal::ONE - DEFAULT_CPU_SHARE) / ram_gb;
                gpu_per_gpu_hour = if gpu_count > Decimal::ZERO {
                    (whole_hourly - compute_hourly_out).max(Decimal::ZERO) / gpu_count
                } else {
                    Decimal::ZERO
                };
                overridden = true;
            }
            if let Some(share) = operator.gpu_share {
                let gpu_total = whole_hourly * share;
                compute_hourly_out = (whole_hourly - gpu_total).max(Decimal::ZERO);
                cpu_per_vcpu_hour = compute_hourly_out * DEFAULT_CPU_SHARE / vcpus;
                ram_per_gb_hour = compute_hourly_out * (Decimal::ONE - DEFAULT_CPU_SHARE) / ram_gb;
                gpu_per_gpu_hour = if gpu_count > Decimal::ZERO {
                    gpu_total / gpu_count
                } else {
                    Decimal::ZERO
                };
                overridden = true;
            }
            if let Some(rate) = operator.usd_per_vcpu_hour {
                cpu_per_vcpu_hour = rate;
                overridden = true;
            }
            if let Some(rate) = operator.usd_per_gb_hour {
                ram_per_gb_hour = rate;
                overridden = true;
            }
            if let Some(rate) = operator.usd_per_gpu_hour {
                gpu_per_gpu_hour = rate;
                overridden = true;
            }
            if overridden {
                source = PriceSource::OperatorOverride;
            }
        }
        if source == PriceSource::OperatorOverride {
            compute_hourly_out = vcpus * cpu_per_vcpu_hour + ram_gb * ram_per_gb_hour;
        }
        let capacity_hourly =
            vcpus * cpu_per_vcpu_hour + ram_gb * ram_per_gb_hour + gpu_count * gpu_per_gpu_hour;
        let whole_out = if source == PriceSource::OperatorOverride {
            capacity_hourly
        } else {
            whole_hourly
        };
        let snapshot = serde_json::json!({
            "machine_id": machine.machine_id,
            "instance_type": instance_type,
            "region": region,
            "purchase_type": purchase_type.as_str(),
            "aws_rate_origin": origin,
            "aws_raw_hourly_usd": raw_whole.to_string(),
            "aws_discount_percent": self.book.aws.discount_percent.to_string(),
            "whole_hourly_usd": whole_hourly.to_string(),
            "compute_hourly_usd": compute_hourly_out.to_string(),
            "cpu_per_vcpu_hour_usd": cpu_per_vcpu_hour.to_string(),
            "ram_per_gb_hour_usd": ram_per_gb_hour.to_string(),
            "gpu_per_gpu_hour_usd": gpu_per_gpu_hour.to_string(),
            "vcpus": vcpus.to_string(),
            "ram_gb": ram_gb.to_string(),
            "gpu_count": gpu_count.to_string(),
            "split_overridden": source == PriceSource::OperatorOverride,
        });
        Some(MachineRateQuote {
            source,
            whole_hourly_usd: whole_out,
            cpu_per_vcpu_hour_usd: cpu_per_vcpu_hour,
            ram_per_gb_hour_usd: ram_per_gb_hour,
            gpu_per_gpu_hour_usd: gpu_per_gpu_hour,
            compute_hourly_usd: compute_hourly_out,
            vcpus,
            ram_gb,
            gpu_count,
            unpriced: false,
            unpriced_reason: None,
            unknown_instance_type: None,
            warnings,
            snapshot: {
                let mut value = snapshot;
                if let Some(object) = value.as_object_mut() {
                    object.insert(
                        "capacity_hourly_usd".into(),
                        serde_json::Value::String(capacity_hourly.to_string()),
                    );
                }
                value
            },
        })
    }

    fn fargate_quote(&self, machine: &MachineContext) -> Option<MachineRateQuote> {
        let vcpus = machine.vcpus;
        let ram_gb = machine.ram_gb;
        if vcpus <= Decimal::ZERO || ram_gb <= Decimal::ZERO {
            return Some(MachineRateQuote::unpriced(
                machine,
                "Fargate machine is missing vCPU/RAM capacity",
                Some("fargate".into()),
            ));
        }
        let rates = documented_fargate_rates();
        let mut raw_cpu = rates.usd_per_vcpu_hour;
        let mut raw_ram = rates.usd_per_gb_hour;
        let mut warnings = Vec::new();
        if machine.purchase_type == PurchaseType::Spot {
            let discount = self
                .book
                .aws
                .fargate_spot_discount_percent
                .unwrap_or(DEFAULT_FARGATE_SPOT_DISCOUNT_PERCENT);
            let spot_factor = Decimal::ONE - discount / Decimal::from(100);
            raw_cpu *= spot_factor;
            raw_ram *= spot_factor;
            warnings.push(format!(
                "Fargate Spot uses documented {discount}% discount unless configured"
            ));
        }
        let discount_factor = Decimal::ONE - self.book.aws.discount_percent / Decimal::from(100);
        let cpu_rate = raw_cpu * discount_factor;
        let ram_rate = raw_ram * discount_factor;
        let whole = vcpus * cpu_rate + ram_gb * ram_rate;
        let source = if machine.purchase_type == PurchaseType::Spot {
            PriceSource::AwsSpot
        } else {
            PriceSource::AwsDocumented
        };
        Some(MachineRateQuote {
            source,
            whole_hourly_usd: whole,
            cpu_per_vcpu_hour_usd: cpu_rate,
            ram_per_gb_hour_usd: ram_rate,
            gpu_per_gpu_hour_usd: Decimal::ZERO,
            compute_hourly_usd: whole,
            vcpus,
            ram_gb,
            gpu_count: Decimal::ZERO,
            unpriced: false,
            unpriced_reason: None,
            unknown_instance_type: None,
            warnings,
            snapshot: serde_json::json!({
                "machine_id": machine.machine_id,
                "platform": "fargate",
                "purchase_type": machine.purchase_type.as_str(),
                "vcpus": vcpus.to_string(),
                "ram_gb": ram_gb.to_string(),
                "cpu_per_vcpu_hour_usd": cpu_rate.to_string(),
                "ram_per_gb_hour_usd": ram_rate.to_string(),
                "aws_discount_percent": self.book.aws.discount_percent.to_string(),
            }),
        })
    }

    fn find_aws_rate(&self, instance_type: &str, region: &str) -> Option<AwsInstanceRate> {
        let region = region.to_ascii_lowercase();
        let runtime = self.book.aws_rates.iter().find(|rate| {
            rate.instance_type.eq_ignore_ascii_case(instance_type)
                && rate.region.eq_ignore_ascii_case(&region)
        });
        runtime.cloned().or_else(|| {
            documented_aws_rates().into_iter().find(|rate| {
                rate.instance_type.eq_ignore_ascii_case(instance_type)
                    && rate.region.eq_ignore_ascii_case(&region)
            })
        })
    }

    fn apply_operator_machine_override(
        &self,
        machine: &MachineContext,
        operator: Option<&MachinePriceOverride>,
        base: Option<MachineRateQuote>,
    ) -> MachineRateQuote {
        let Some(operator) = operator else {
            return base.unwrap_or_else(|| {
                let reason = if machine.provider == MachineProvider::Aws {
                    format!(
                        "no AWS price for instance type '{}' in region '{}'",
                        machine.instance_type,
                        machine.region.as_deref().unwrap_or("unknown")
                    )
                } else {
                    format!("no operator price matches machine '{}'", machine.machine_id)
                };
                let unknown = (machine.provider == MachineProvider::Aws
                    && !machine.instance_type.is_empty()
                    && machine.instance_type != "unknown")
                    .then(|| machine.instance_type.clone());
                MachineRateQuote::unpriced(machine, reason, unknown)
            });
        };
        let mut warnings = Vec::new();
        if let Some(whole) = operator.whole_usd_per_hour {
            let vcpus = machine.vcpus.max(Decimal::ONE);
            let ram_gb = machine.ram_gb.max(Decimal::ONE);
            let gpu_count = machine.gpu_count.max(Decimal::ZERO);
            let compute_hourly = operator.usd_per_compute_hour.map_or_else(
                || {
                    if gpu_count > Decimal::ZERO {
                        (whole * DEFAULT_CPU_SHARE).min(whole)
                    } else {
                        whole
                    }
                },
                |value| value.min(whole),
            );
            let cpu_rate = operator
                .usd_per_vcpu_hour
                .unwrap_or(compute_hourly * DEFAULT_CPU_SHARE / vcpus);
            let ram_rate = operator
                .usd_per_gb_hour
                .unwrap_or(compute_hourly * (Decimal::ONE - DEFAULT_CPU_SHARE) / ram_gb);
            let gpu_rate = operator.usd_per_gpu_hour.unwrap_or_else(|| {
                if gpu_count > Decimal::ZERO {
                    (whole - compute_hourly).max(Decimal::ZERO) / gpu_count
                } else {
                    Decimal::ZERO
                }
            });
            let mut quote = MachineRateQuote {
                source: PriceSource::OperatorOverride,
                whole_hourly_usd: whole,
                cpu_per_vcpu_hour_usd: cpu_rate,
                ram_per_gb_hour_usd: ram_rate,
                gpu_per_gpu_hour_usd: gpu_rate,
                compute_hourly_usd: compute_hourly,
                vcpus: machine.vcpus,
                ram_gb: machine.ram_gb,
                gpu_count: machine.gpu_count,
                unpriced: false,
                unpriced_reason: None,
                unknown_instance_type: None,
                warnings: warnings.clone(),
                snapshot: serde_json::json!({
                    "machine_id": machine.machine_id,
                    "override": operator.match_pattern,
                    "whole_usd_per_hour": whole.to_string(),
                    "compute_hourly_usd": compute_hourly.to_string(),
                    "cpu_per_vcpu_hour_usd": cpu_rate.to_string(),
                    "ram_per_gb_hour_usd": ram_rate.to_string(),
                    "gpu_per_gpu_hour_usd": gpu_rate.to_string(),
                    "vcpus": machine.vcpus.to_string(),
                    "ram_gb": machine.ram_gb.to_string(),
                    "gpu_count": machine.gpu_count.to_string(),
                }),
            };
            quote.warnings.append(&mut warnings);
            return quote;
        }
        if let Some(mut quote) = base {
            if quote.source == PriceSource::OperatorOverride {
                return quote;
            }
            let mut overridden = false;
            if let Some(rate) = operator.usd_per_compute_hour {
                quote.compute_hourly_usd = rate;
                let vcpus = quote.vcpus.max(Decimal::ONE);
                let ram_gb = quote.ram_gb.max(Decimal::ONE);
                quote.cpu_per_vcpu_hour_usd = rate * DEFAULT_CPU_SHARE / vcpus;
                quote.ram_per_gb_hour_usd = rate * (Decimal::ONE - DEFAULT_CPU_SHARE) / ram_gb;
                quote.gpu_per_gpu_hour_usd = if quote.gpu_count > Decimal::ZERO {
                    (quote.whole_hourly_usd - rate).max(Decimal::ZERO) / quote.gpu_count
                } else {
                    Decimal::ZERO
                };
                overridden = true;
            }
            if let Some(share) = operator.gpu_share {
                let gpu_total = quote.whole_hourly_usd * share;
                quote.compute_hourly_usd = (quote.whole_hourly_usd - gpu_total).max(Decimal::ZERO);
                let vcpus = quote.vcpus.max(Decimal::ONE);
                let ram_gb = quote.ram_gb.max(Decimal::ONE);
                quote.cpu_per_vcpu_hour_usd = quote.compute_hourly_usd * DEFAULT_CPU_SHARE / vcpus;
                quote.ram_per_gb_hour_usd =
                    quote.compute_hourly_usd * (Decimal::ONE - DEFAULT_CPU_SHARE) / ram_gb;
                quote.gpu_per_gpu_hour_usd = if quote.gpu_count > Decimal::ZERO {
                    gpu_total / quote.gpu_count
                } else {
                    Decimal::ZERO
                };
                overridden = true;
            }
            if let Some(rate) = operator.usd_per_vcpu_hour {
                quote.cpu_per_vcpu_hour_usd = rate;
                overridden = true;
            }
            if let Some(rate) = operator.usd_per_gb_hour {
                quote.ram_per_gb_hour_usd = rate;
                overridden = true;
            }
            if let Some(rate) = operator.usd_per_gpu_hour {
                quote.gpu_per_gpu_hour_usd = rate;
                overridden = true;
            }
            if overridden {
                quote.source = PriceSource::OperatorOverride;
                quote.compute_hourly_usd = quote.vcpus * quote.cpu_per_vcpu_hour_usd
                    + quote.ram_gb * quote.ram_per_gb_hour_usd;
                quote.whole_hourly_usd = quote.capacity_hourly_usd();
                if let Some(object) = quote.snapshot.as_object_mut() {
                    object.insert("split_overridden".into(), serde_json::Value::Bool(true));
                    object.insert(
                        "cpu_per_vcpu_hour_usd".into(),
                        serde_json::Value::String(quote.cpu_per_vcpu_hour_usd.to_string()),
                    );
                    object.insert(
                        "ram_per_gb_hour_usd".into(),
                        serde_json::Value::String(quote.ram_per_gb_hour_usd.to_string()),
                    );
                    object.insert(
                        "gpu_per_gpu_hour_usd".into(),
                        serde_json::Value::String(quote.gpu_per_gpu_hour_usd.to_string()),
                    );
                    object.insert(
                        "whole_hourly_usd".into(),
                        serde_json::Value::String(quote.whole_hourly_usd.to_string()),
                    );
                }
            }
            return quote;
        }
        // No AWS base. Partial operator component prices are accepted only when
        // every component needed by the machine capacity is explicitly set.
        let vcpus = machine.vcpus;
        let ram_gb = machine.ram_gb;
        let gpu_count = machine.gpu_count;
        let cpu_rate = operator.usd_per_vcpu_hour;
        let ram_rate = operator.usd_per_gb_hour;
        let gpu_rate = operator.usd_per_gpu_hour;
        let mut missing = Vec::new();
        if vcpus > Decimal::ZERO && cpu_rate.is_none() {
            missing.push("usd_per_vcpu_hour");
        }
        if ram_gb > Decimal::ZERO && ram_rate.is_none() {
            missing.push("usd_per_gb_hour");
        }
        if gpu_count > Decimal::ZERO && gpu_rate.is_none() {
            missing.push("usd_per_gpu_hour");
        }
        if !missing.is_empty() {
            warnings.push(format!(
                "operator price for '{}' is missing {}",
                operator.match_pattern,
                missing.join(", ")
            ));
            let mut quote = MachineRateQuote::unpriced(machine, warnings.join("; "), None);
            quote.source = PriceSource::OperatorOverride;
            return quote;
        }
        let cpu_rate = cpu_rate.unwrap_or(Decimal::ZERO);
        let ram_rate = ram_rate.unwrap_or(Decimal::ZERO);
        let gpu_rate = gpu_rate.unwrap_or(Decimal::ZERO);
        let whole = vcpus * cpu_rate + ram_gb * ram_rate + gpu_count * gpu_rate;
        MachineRateQuote {
            source: PriceSource::OperatorOverride,
            whole_hourly_usd: whole,
            cpu_per_vcpu_hour_usd: cpu_rate,
            ram_per_gb_hour_usd: ram_rate,
            gpu_per_gpu_hour_usd: gpu_rate,
            compute_hourly_usd: vcpus * cpu_rate + ram_gb * ram_rate,
            vcpus,
            ram_gb,
            gpu_count,
            unpriced: false,
            unpriced_reason: None,
            unknown_instance_type: None,
            warnings,
            snapshot: serde_json::json!({
                "machine_id": machine.machine_id,
                "override": operator.match_pattern,
                "cpu_per_vcpu_hour_usd": cpu_rate.to_string(),
                "ram_per_gb_hour_usd": ram_rate.to_string(),
                "gpu_per_gpu_hour_usd": gpu_rate.to_string(),
                "vcpus": vcpus.to_string(),
                "ram_gb": ram_gb.to_string(),
                "gpu_count": gpu_count.to_string(),
            }),
        }
    }

    fn cost_dimension_lines(
        &self,
        input: &CostUsageInput,
        estimate: bool,
    ) -> Result<Vec<CostLine>, CostError> {
        let dimension = input.dimension.as_str();
        if !USAGE_DIMENSIONS.contains(&dimension) {
            return Err(CostError::InvalidRequest(format!(
                "unknown usage dimension '{dimension}'"
            )));
        }
        let operation_rate = self
            .book
            .operation_prices
            .get(&input.operation)
            .and_then(|rates| rates.get(dimension))
            .copied();
        if let Some(rate) = operation_rate {
            return Ok(vec![self.fixed_line(
                input,
                operation_category(&input.operation),
                operation_unit(dimension),
                input.amount,
                rate,
                PriceSource::OperatorOverride,
                true,
                None,
                serde_json::json!({
                    "operation": input.operation,
                    "dimension": dimension,
                    "usd_per_unit": rate.to_string(),
                }),
            )]);
        }
        match dimension {
            "gpu_seconds" | "cpu_seconds" | "ram_gb_seconds" => {
                let (category, unit, rate) = match dimension {
                    "gpu_seconds" => (
                        CostCategory::Gpu,
                        CostUnit::GpuHour,
                        self.machine_component_rate(input, |quote| quote.gpu_per_gpu_hour_usd)?,
                    ),
                    "cpu_seconds" => (
                        CostCategory::Cpu,
                        CostUnit::VcpuHour,
                        self.machine_component_rate(input, |quote| quote.cpu_per_vcpu_hour_usd)?,
                    ),
                    _ => (
                        CostCategory::Ram,
                        CostUnit::GbHour,
                        self.machine_component_rate(input, |quote| quote.ram_per_gb_hour_usd)?,
                    ),
                };
                let quantity = input.amount / Decimal::from(SECONDS_PER_HOUR);
                Ok(vec![self.rate_line(
                    input, category, dimension, unit, quantity, rate,
                )])
            }
            "byte_hours" => {
                let category = match input.operation.as_str() {
                    "storage_audio" | "storage_multipart" => CostCategory::ObjectStorage,
                    "temporary_disk" | "shared_storage" => CostCategory::Disk,
                    _ => CostCategory::ObjectStorage,
                };
                let destination = input.destination.as_deref().unwrap_or("default");
                let price = self
                    .storage_price(destination)
                    .and_then(|p| p.usd_per_gb_month);
                let quantity =
                    input.amount / (Decimal::from(BYTES_PER_GB) * Decimal::from(HOURS_PER_MONTH));
                let snapshot = serde_json::json!({
                    "destination": destination,
                    "usd_per_gb_month": price.map(|value| value.to_string()),
                });
                Ok(vec![match price {
                    Some(rate) => self.rate_line_with_snapshot(
                        input,
                        category,
                        dimension,
                        CostUnit::GbMonth,
                        quantity,
                        rate,
                        PriceSource::OperatorOverride,
                        snapshot,
                    ),
                    None => self.unpriced_line(
                        input,
                        category,
                        dimension,
                        CostUnit::GbMonth,
                        quantity,
                        format!("no storage price configured for destination '{destination}'"),
                        snapshot,
                    ),
                }])
            }
            "object_requests" => {
                let destination = input.destination.as_deref().unwrap_or("default");
                let request_type = input.request_type;
                let destination_price = self.storage_price(destination).and_then(|price| {
                    request_type.and_then(|kind| match kind {
                        ObjectRequestKind::Write => price.usd_per_request_write,
                        ObjectRequestKind::Read => price.usd_per_request_read,
                        ObjectRequestKind::List => price.usd_per_request_list,
                    })
                });
                let global_price = request_type.and_then(|kind| self.book.requests.rate(kind));
                let price = destination_price.or(global_price);
                let snapshot = serde_json::json!({
                    "destination": destination,
                    "request_type": request_type.map(ObjectRequestKind::as_str),
                    "usd_per_request": price.map(|value| value.to_string()),
                });
                let reason = if request_type.is_none() {
                    "object-storage request type is missing".to_owned()
                } else {
                    format!(
                        "no request price configured for destination '{destination}' and type '{}'",
                        request_type.map_or("unknown", ObjectRequestKind::as_str)
                    )
                };
                Ok(vec![match price {
                    Some(rate) => self.rate_line_with_snapshot(
                        input,
                        CostCategory::ObjectStorage,
                        dimension,
                        CostUnit::Request,
                        input.amount,
                        rate,
                        PriceSource::OperatorOverride,
                        snapshot,
                    ),
                    None => self.unpriced_line(
                        input,
                        CostCategory::ObjectStorage,
                        dimension,
                        CostUnit::Request,
                        input.amount,
                        reason,
                        snapshot,
                    ),
                }])
            }
            "network_bytes" => {
                let class = input.network_class.unwrap_or_default();
                let direction = input.direction.unwrap_or(NetworkDirection::Out);
                let custom = self.book.network.rate(class, direction);
                let aws_fallback = if custom.is_none() && input.on_aws() {
                    documented_aws_network_rate(class, direction)
                } else {
                    None
                };
                let (price, source) = match (custom, aws_fallback) {
                    (Some(rate), _) => (Some(rate), PriceSource::OperatorOverride),
                    (None, Some(rate)) => (Some(rate), PriceSource::AwsDocumented),
                    (None, None) => (None, PriceSource::Unpriced),
                };
                let quantity = input.amount / Decimal::from(BYTES_PER_GB);
                let snapshot = serde_json::json!({
                    "network_class": class.as_str(),
                    "direction": direction.as_str(),
                    "usd_per_gb": price.map(|value| value.to_string()),
                    "on_aws": input.on_aws(),
                });
                let reason = format!(
                    "no network price configured for {} {}",
                    class.as_str(),
                    direction.as_str()
                );
                Ok(vec![match price {
                    Some(rate) => self.rate_line_with_snapshot(
                        input,
                        CostCategory::Network,
                        dimension,
                        CostUnit::Gb,
                        quantity,
                        rate,
                        source,
                        snapshot,
                    ),
                    None => self.unpriced_line(
                        input,
                        CostCategory::Network,
                        dimension,
                        CostUnit::Gb,
                        quantity,
                        reason,
                        snapshot,
                    ),
                }])
            }
            "external_units" => {
                let price = self
                    .external_service_price(input)
                    .and_then(|service| service.usd_per_unit);
                let snapshot = serde_json::json!({
                    "service": input.external_service_key(),
                    "usd_per_unit": price.map(|value| value.to_string()),
                });
                Ok(vec![match price {
                    Some(rate) => self.rate_line_with_snapshot(
                        input,
                        CostCategory::ExternalService,
                        dimension,
                        CostUnit::Unit,
                        input.amount,
                        rate,
                        PriceSource::OperatorOverride,
                        snapshot,
                    ),
                    None => self.unpriced_line(
                        input,
                        CostCategory::ExternalService,
                        dimension,
                        CostUnit::Unit,
                        input.amount,
                        format!(
                            "no external-service price configured for '{}'",
                            input.external_service_key()
                        ),
                        snapshot,
                    ),
                }])
            }
            "tokens" => {
                let configured = self.external_service_price(input);
                let price = configured.and_then(|service| service.usd_per_token);
                if configured.is_none() && !estimate {
                    return Ok(Vec::new());
                }
                let snapshot = serde_json::json!({
                    "service": input.external_service_key(),
                    "usd_per_token": price.map(|value| value.to_string()),
                });
                Ok(vec![match price {
                    Some(rate) => self.rate_line_with_snapshot(
                        input,
                        CostCategory::ExternalService,
                        dimension,
                        CostUnit::Token,
                        input.amount,
                        rate,
                        PriceSource::OperatorOverride,
                        snapshot,
                    ),
                    None => self.unpriced_line(
                        input,
                        CostCategory::ExternalService,
                        dimension,
                        CostUnit::Token,
                        input.amount,
                        format!(
                            "no token price configured for '{}'",
                            input.external_service_key()
                        ),
                        snapshot,
                    ),
                }])
            }
            "items" if input.operation == "email" => {
                let price = self.book.email.usd_per_message;
                let snapshot = serde_json::json!({
                    "usd_per_message": price.map(|value| value.to_string()),
                });
                Ok(vec![match price {
                    Some(rate) => self.rate_line_with_snapshot(
                        input,
                        CostCategory::Email,
                        dimension,
                        CostUnit::Message,
                        input.amount,
                        rate,
                        PriceSource::OperatorOverride,
                        snapshot,
                    ),
                    None => self.unpriced_line(
                        input,
                        CostCategory::Email,
                        dimension,
                        CostUnit::Message,
                        input.amount,
                        "no email price configured (costs.email.usd_per_message)".into(),
                        snapshot,
                    ),
                }])
            }
            "machine_seconds" | "uptime_seconds" if estimate => {
                let machine = input.machine.as_ref().ok_or_else(|| {
                    CostError::InvalidRequest(
                        "machine context is required for machine pricing".into(),
                    )
                })?;
                let quote = self.machine_quote(machine);
                let hours = input.amount / Decimal::from(SECONDS_PER_HOUR);
                if quote.unpriced {
                    let reason = quote
                        .unpriced_reason
                        .clone()
                        .unwrap_or_else(|| "machine price unavailable".into());
                    return Ok(vec![self.unpriced_line(
                        input,
                        if machine.gpu_count > Decimal::ZERO {
                            CostCategory::Gpu
                        } else {
                            CostCategory::Cpu
                        },
                        dimension,
                        CostUnit::GpuHour,
                        hours,
                        reason,
                        quote.snapshot.clone(),
                    )]);
                }
                let categories = [
                    (
                        CostCategory::Gpu,
                        "gpu_seconds",
                        CostUnit::GpuHour,
                        quote.gpu_per_gpu_hour_usd,
                    ),
                    (
                        CostCategory::Cpu,
                        "cpu_seconds",
                        CostUnit::VcpuHour,
                        quote.cpu_per_vcpu_hour_usd,
                    ),
                    (
                        CostCategory::Ram,
                        "ram_gb_seconds",
                        CostUnit::GbHour,
                        quote.ram_per_gb_hour_usd,
                    ),
                ];
                let mut remaining = hours * quote.whole_hourly_usd;
                let mut lines = Vec::new();
                for (index, (category, dim, unit, _)) in categories.iter().enumerate() {
                    let amount = if index == 2 {
                        remaining
                    } else {
                        let capacity = match category {
                            CostCategory::Gpu => quote.gpu_count * quote.gpu_per_gpu_hour_usd,
                            CostCategory::Cpu => quote.vcpus * quote.cpu_per_vcpu_hour_usd,
                            CostCategory::Ram => quote.ram_gb * quote.ram_per_gb_hour_usd,
                            _ => Decimal::ZERO,
                        };
                        let total = quote.capacity_hourly_usd();
                        let part = if total > Decimal::ZERO {
                            hours * quote.whole_hourly_usd * capacity / total
                        } else {
                            Decimal::ZERO
                        };
                        remaining -= part;
                        part
                    };
                    let unit_price = if hours > Decimal::ZERO {
                        amount / hours
                    } else {
                        Decimal::ZERO
                    };
                    let quantity = if hours > Decimal::ZERO {
                        hours
                    } else {
                        Decimal::ZERO
                    };
                    let mut line = self.fixed_line(
                        input,
                        *category,
                        *unit,
                        quantity,
                        unit_price,
                        quote.source,
                        true,
                        None,
                        quote.snapshot.clone(),
                    );
                    line.dimension = (*dim).to_owned();
                    line.raw_cost_usd = amount;
                    lines.push(line);
                }
                Ok(lines)
            }
            _ => {
                if estimate {
                    let category = operation_category(&input.operation);
                    let snapshot = serde_json::json!({
                        "operation": input.operation,
                        "dimension": dimension,
                        "configured": false,
                    });
                    Ok(vec![self.unpriced_line(
                        input,
                        category,
                        dimension,
                        operation_unit(dimension),
                        input.amount,
                        format!(
                            "no price configured for operation '{}' dimension '{dimension}'",
                            input.operation
                        ),
                        snapshot,
                    )])
                } else {
                    Ok(Vec::new())
                }
            }
        }
    }

    fn machine_component_rate(
        &self,
        input: &CostUsageInput,
        select: impl Fn(&MachineRateQuote) -> Decimal,
    ) -> Result<(Decimal, Option<String>), CostError> {
        let Some(machine) = &input.machine else {
            return Ok((Decimal::ZERO, Some("machine context is missing".into())));
        };
        let quote = self.machine_quote(machine);
        if quote.unpriced {
            return Ok((Decimal::ZERO, quote.unpriced_reason));
        }
        Ok((select(&quote), None))
    }

    fn storage_price(&self, destination: &str) -> Option<&StoragePrice> {
        self.book
            .storage
            .get(destination)
            .or_else(|| self.book.storage.get("default"))
    }

    fn external_service_price(&self, input: &CostUsageInput) -> Option<&ExternalServicePrice> {
        for key in [&input.destination, &input.model, &input.stage] {
            if let Some(key) = key.as_ref()
                && let Some(price) = self
                    .book
                    .external_services
                    .iter()
                    .find(|(name, _)| name.eq_ignore_ascii_case(key))
                    .map(|(_, price)| price)
            {
                return Some(price);
            }
        }
        self.book.external_services.get("default")
    }

    #[allow(clippy::too_many_arguments)]
    fn fixed_line(
        &self,
        input: &CostUsageInput,
        category: CostCategory,
        unit: CostUnit,
        quantity: Decimal,
        unit_price: Decimal,
        source: PriceSource,
        priced: bool,
        unpriced_reason: Option<String>,
        snapshot: serde_json::Value,
    ) -> CostLine {
        let admin_only = input.billing.admin_only() || category == CostCategory::Email;
        let raw = if priced {
            quantity * unit_price
        } else {
            Decimal::ZERO
        };
        CostLine {
            category,
            dimension: input.dimension.clone(),
            unit,
            quantity,
            unit_price_usd: unit_price,
            raw_cost_usd: raw,
            price_source: source,
            priced,
            unpriced_reason,
            billing_class: input.billing,
            admin_only,
            price_snapshot: snapshot,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rate_line(
        &self,
        input: &CostUsageInput,
        category: CostCategory,
        dimension: &str,
        unit: CostUnit,
        quantity: Decimal,
        rate_and_reason: (Decimal, Option<String>),
    ) -> CostLine {
        let snapshot = serde_json::json!({
            "dimension": dimension,
            "component_rate": rate_and_reason.0.to_string(),
            "machine_id": input.machine.as_ref().map(|machine| machine.machine_id.clone()),
        });
        match rate_and_reason.1 {
            Some(reason) => {
                self.unpriced_line(input, category, dimension, unit, quantity, reason, snapshot)
            }
            None => self.rate_line_with_snapshot(
                input,
                category,
                dimension,
                unit,
                quantity,
                rate_and_reason.0,
                self.machine_source(input),
                snapshot,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rate_line_with_snapshot(
        &self,
        input: &CostUsageInput,
        category: CostCategory,
        dimension: &str,
        unit: CostUnit,
        quantity: Decimal,
        rate: Decimal,
        source: PriceSource,
        snapshot: serde_json::Value,
    ) -> CostLine {
        let mut line = self.fixed_line(
            input, category, unit, quantity, rate, source, true, None, snapshot,
        );
        line.dimension = dimension.to_owned();
        line
    }

    #[allow(clippy::too_many_arguments)]
    fn unpriced_line(
        &self,
        input: &CostUsageInput,
        category: CostCategory,
        dimension: &str,
        unit: CostUnit,
        quantity: Decimal,
        reason: String,
        snapshot: serde_json::Value,
    ) -> CostLine {
        let mut line = self.fixed_line(
            input,
            category,
            unit,
            quantity,
            Decimal::ZERO,
            PriceSource::Unpriced,
            false,
            Some(reason),
            snapshot,
        );
        line.dimension = dimension.to_owned();
        line
    }

    fn machine_source(&self, input: &CostUsageInput) -> PriceSource {
        input
            .machine
            .as_ref()
            .map_or(PriceSource::Unpriced, |machine| {
                self.machine_quote(machine).source
            })
    }

    /// Costs one usage record line and applies tenant markup.
    pub fn cost_usage(&self, input: &CostUsageInput) -> Result<Vec<PricedCostLine>, CostError> {
        let lines = self.cost_dimension_lines(input, false)?;
        Ok(lines
            .into_iter()
            .map(|line| apply_markup(line, input.tenant_markup_percent))
            .collect())
    }

    /// Looks up a registered operation estimator.
    #[must_use]
    pub fn estimator(operation: &str) -> Option<&'static OperationCostEstimator> {
        operation_estimator(operation)
    }

    /// Calculates expected cost for an operation before work starts.
    ///
    /// Unknown or unsupported operations fail closed with
    /// [`CostError::MissingEstimator`]. Missing prices return `$0` marked
    /// unpriced; an explicitly configured `$0` price is valid and priced.
    pub fn estimate_expected_cost(
        &self,
        request: &EstimateRequest,
    ) -> Result<ExpectedCost, CostError> {
        let estimator = operation_estimator(&request.operation)
            .ok_or_else(|| CostError::MissingEstimator(request.operation.clone()))?;
        (estimator.estimate)(self, request)
    }
}

/// Applies tenant markup to a raw cost line.
///
/// Admin-only lines (idle, overhead, email) keep the raw admin cost but have
/// zero tenant markup and zero tenant price.
#[must_use]
pub fn apply_markup(line: CostLine, markup_percent: Decimal) -> PricedCostLine {
    let effective_markup = if line.admin_only {
        Decimal::ZERO
    } else {
        markup_percent.max(Decimal::ZERO)
    };
    let markup_usd = if line.admin_only {
        Decimal::ZERO
    } else {
        line.raw_cost_usd * effective_markup / Decimal::from(100)
    };
    let tenant_price_usd = if line.admin_only {
        Decimal::ZERO
    } else {
        line.raw_cost_usd + markup_usd
    };
    PricedCostLine {
        line,
        markup_percent: effective_markup,
        markup_usd,
        tenant_price_usd,
    }
}

/// One raw cost line before tenant markup.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostLine {
    /// Cost category.
    pub category: CostCategory,
    /// Usage ledger dimension.
    pub dimension: String,
    /// Cost unit.
    pub unit: CostUnit,
    /// Quantized cost quantity.
    pub quantity: Decimal,
    /// Unit price in USD.
    pub unit_price_usd: Decimal,
    /// Raw cost in USD.
    pub raw_cost_usd: Decimal,
    /// Selected price source.
    pub price_source: PriceSource,
    /// Whether a usable price was found (explicit `$0` is priced).
    pub priced: bool,
    /// Why the line is unpriced, when applicable.
    pub unpriced_reason: Option<String>,
    /// Billing class.
    pub billing_class: CostBillingClass,
    /// Whether the line is admin-only.
    pub admin_only: bool,
    /// Snapshot of the price used.
    pub price_snapshot: serde_json::Value,
}

/// Cost line with markup and tenant price snapshots applied.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PricedCostLine {
    /// Raw cost line.
    #[serde(flatten)]
    pub line: CostLine,
    /// Markup percent used (zero for admin-only lines).
    pub markup_percent: Decimal,
    /// Markup USD amount.
    pub markup_usd: Decimal,
    /// Tenant price (`raw + markup`; zero for admin-only lines).
    pub tenant_price_usd: Decimal,
}

/// One usage record input to the cost engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CostUsageInput {
    /// Metered operation name.
    pub operation: String,
    /// Usage dimension.
    pub dimension: String,
    /// Quantized decimal amount (signed for corrections).
    pub amount: Decimal,
    /// Billing class.
    pub billing: CostBillingClass,
    /// Machine context for machine-based costs.
    pub machine: Option<MachineContext>,
    /// Cloud context for category fallbacks.
    pub cloud: Option<CloudContext>,
    /// Storage destination or external-service key.
    pub destination: Option<String>,
    /// Network destination class.
    pub network_class: Option<NetworkClass>,
    /// Object request kind.
    pub request_type: Option<ObjectRequestKind>,
    /// Network direction.
    pub direction: Option<NetworkDirection>,
    /// Model identifier (used to match external services).
    pub model: Option<String>,
    /// Stage label (used to match external services).
    pub stage: Option<String>,
    /// Tenant markup percent for this occurrence time.
    pub tenant_markup_percent: Decimal,
}

impl Default for CostUsageInput {
    fn default() -> Self {
        Self {
            operation: String::new(),
            dimension: String::new(),
            amount: Decimal::ZERO,
            billing: CostBillingClass::Attributed,
            machine: None,
            cloud: None,
            destination: None,
            network_class: None,
            request_type: None,
            direction: None,
            model: None,
            stage: None,
            tenant_markup_percent: Decimal::ZERO,
        }
    }
}

impl CostUsageInput {
    fn on_aws(&self) -> bool {
        self.cloud
            .as_ref()
            .is_some_and(|cloud| cloud.provider == MachineProvider::Aws)
            || self
                .machine
                .as_ref()
                .is_some_and(|machine| machine.provider == MachineProvider::Aws)
    }

    fn external_service_key(&self) -> String {
        self.destination
            .clone()
            .or_else(|| self.model.clone())
            .or_else(|| self.stage.clone())
            .unwrap_or_else(|| "default".into())
    }
}

fn documented_aws_network_rate(
    class: NetworkClass,
    direction: NetworkDirection,
) -> Option<Decimal> {
    let value = match (class, direction) {
        (NetworkClass::Internet, NetworkDirection::In) => "0",
        (NetworkClass::Internet, NetworkDirection::Out) => "0.09",
        (NetworkClass::SameRegion, NetworkDirection::In) => "0",
        (NetworkClass::SameRegion, NetworkDirection::Out) => "0.01",
        (NetworkClass::OtherRegion, NetworkDirection::In) => "0.02",
        (NetworkClass::OtherRegion, NetworkDirection::Out) => "0.02",
    };
    parse_decimal(value).ok()
}

fn operation_category(operation: &str) -> CostCategory {
    match operation {
        "email" => CostCategory::Email,
        "network_transfer" => CostCategory::Network,
        "storage_audio" | "storage_multipart" | "storage_object_request" => {
            CostCategory::ObjectStorage
        }
        "temporary_disk" | "shared_storage" => CostCategory::Disk,
        _ => CostCategory::ExternalService,
    }
}

fn operation_unit(dimension: &str) -> CostUnit {
    match dimension {
        "gpu_seconds" => CostUnit::GpuHour,
        "cpu_seconds" => CostUnit::VcpuHour,
        "ram_gb_seconds" | "gpu_memory_gb_seconds" => CostUnit::GbHour,
        "byte_hours" => CostUnit::GbMonth,
        "object_requests" => CostUnit::Request,
        "network_bytes" => CostUnit::Gb,
        "tokens" => CostUnit::Token,
        "items" => CostUnit::Item,
        "audio_seconds" | "characters" | "bytes" | "attempts" | "machine_seconds"
        | "uptime_seconds" => CostUnit::Second,
        _ => CostUnit::Unit,
    }
}

/// Expected usage quantities for an operation estimate.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageQuantities {
    /// Dimension name to quantity.
    pub amounts: BTreeMap<String, f64>,
}

impl UsageQuantities {
    /// Creates empty quantities.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one dimension quantity.
    #[must_use]
    pub fn with(mut self, dimension: &str, amount: f64) -> Self {
        self.amounts.insert(dimension.to_owned(), amount);
        self
    }

    /// Returns a quantity when present.
    #[must_use]
    pub fn get(&self, dimension: &str) -> Option<f64> {
        self.amounts.get(dimension).copied()
    }
}

/// Request for an expected-cost estimate before work starts.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EstimateRequest {
    /// Metered operation name.
    pub operation: String,
    /// Expected usage quantities.
    pub quantities: UsageQuantities,
    /// Billing class for the expected work.
    pub billing: CostBillingClass,
    /// Optional machine context.
    pub machine: Option<MachineContext>,
    /// Optional cloud context.
    pub cloud: Option<CloudContext>,
    /// Storage destination or external-service key.
    pub destination: Option<String>,
    /// Network destination class.
    pub network_class: Option<NetworkClass>,
    /// Object request kind.
    pub request_type: Option<ObjectRequestKind>,
    /// Network direction.
    pub direction: Option<NetworkDirection>,
    /// Model identifier.
    pub model: Option<String>,
    /// Stage label.
    pub stage: Option<String>,
    /// Tenant markup percent.
    pub tenant_markup_percent: Decimal,
}

/// Expected cost for one operation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExpectedCost {
    /// Operation name.
    pub operation: String,
    /// Raw cost in USD.
    pub raw_cost_usd: Decimal,
    /// Markup percent used.
    pub markup_percent: Decimal,
    /// Markup USD amount.
    pub markup_usd: Decimal,
    /// Tenant price in USD.
    pub tenant_price_usd: Decimal,
    /// Whether any expected cost line lacked a price.
    pub unpriced: bool,
    /// Cost lines.
    pub lines: Vec<PricedCostLine>,
    /// Warnings such as unpriced or missing context.
    pub warnings: Vec<String>,
}

/// One registered operation cost estimator.
#[derive(Debug, Clone, Copy)]
pub struct OperationCostEstimator {
    /// Metered operation name.
    pub operation: &'static str,
    /// Usage dimensions this estimator understands.
    pub usage_dimensions: &'static [&'static str],
    /// Estimator implementation.
    pub estimate: fn(&PricingEngine, &EstimateRequest) -> Result<ExpectedCost, CostError>,
}

impl OperationCostEstimator {
    /// Costs one usage record.
    pub fn cost(
        &self,
        engine: &PricingEngine,
        input: &CostUsageInput,
    ) -> Result<Vec<PricedCostLine>, CostError> {
        engine.cost_usage(input)
    }
}

/// Looks up the estimator for one metered operation.
#[must_use]
pub fn operation_estimator(operation: &str) -> Option<&'static OperationCostEstimator> {
    OPERATION_ESTIMATORS
        .iter()
        .find(|estimator| estimator.operation == operation)
}

/// Completeness list of every metered operation in the ledger catalog.
#[must_use]
pub fn catalog_operations() -> &'static [MeteredOperationSpec] {
    METERED_OPERATIONS
}

type EstimateFn = fn(&PricingEngine, &EstimateRequest) -> Result<ExpectedCost, CostError>;

const COMPUTE: EstimateFn = estimate_compute;
const STORAGE: EstimateFn = estimate_storage;
const REQUEST: EstimateFn = estimate_request;
const NETWORK: EstimateFn = estimate_network;
const EMAIL: EstimateFn = estimate_email;
const MACHINE: EstimateFn = estimate_machine;
const GENERIC: EstimateFn = estimate_generic;

/// Registry of cost estimators for every metered operation in the ledger catalog.
pub const OPERATION_ESTIMATORS: &[OperationCostEstimator] = &[
    OperationCostEstimator {
        operation: "transcribe",
        usage_dimensions: &[
            "audio_seconds",
            "gpu_seconds",
            "cpu_seconds",
            "ram_gb_seconds",
        ],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "transcribe_live",
        usage_dimensions: &[
            "audio_seconds",
            "gpu_seconds",
            "cpu_seconds",
            "ram_gb_seconds",
        ],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "diarize",
        usage_dimensions: &[
            "audio_seconds",
            "gpu_seconds",
            "cpu_seconds",
            "ram_gb_seconds",
        ],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "rolling_correction",
        usage_dimensions: &[
            "audio_seconds",
            "gpu_seconds",
            "cpu_seconds",
            "ram_gb_seconds",
        ],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "assemble_session",
        usage_dimensions: &["bytes", "attempts"],
        estimate: GENERIC,
    },
    OperationCostEstimator {
        operation: "track_echo",
        usage_dimensions: &["audio_seconds", "attempts"],
        estimate: GENERIC,
    },
    OperationCostEstimator {
        operation: "speaker_match",
        usage_dimensions: &[
            "audio_seconds",
            "gpu_seconds",
            "cpu_seconds",
            "ram_gb_seconds",
        ],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "embed",
        usage_dimensions: &[
            "audio_seconds",
            "gpu_seconds",
            "cpu_seconds",
            "ram_gb_seconds",
        ],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "synthesize",
        usage_dimensions: &["characters", "gpu_seconds", "cpu_seconds", "ram_gb_seconds"],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "chat",
        usage_dimensions: &["tokens", "gpu_seconds", "cpu_seconds", "ram_gb_seconds"],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "upload_audio",
        usage_dimensions: &["bytes"],
        estimate: GENERIC,
    },
    OperationCostEstimator {
        operation: "upload_chunk",
        usage_dimensions: &["bytes"],
        estimate: GENERIC,
    },
    OperationCostEstimator {
        operation: "reembed",
        usage_dimensions: &["audio_seconds"],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "shadow_evaluate",
        usage_dimensions: &[
            "audio_seconds",
            "gpu_seconds",
            "cpu_seconds",
            "ram_gb_seconds",
        ],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "evaluate",
        usage_dimensions: &[
            "audio_seconds",
            "items",
            "gpu_seconds",
            "cpu_seconds",
            "ram_gb_seconds",
        ],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "email",
        usage_dimensions: &["items"],
        estimate: EMAIL,
    },
    OperationCostEstimator {
        operation: "storage_audio",
        usage_dimensions: &["byte_hours"],
        estimate: STORAGE,
    },
    OperationCostEstimator {
        operation: "storage_multipart",
        usage_dimensions: &["byte_hours"],
        estimate: STORAGE,
    },
    OperationCostEstimator {
        operation: "storage_object_request",
        usage_dimensions: &["object_requests"],
        estimate: REQUEST,
    },
    OperationCostEstimator {
        operation: "network_transfer",
        usage_dimensions: &["network_bytes"],
        estimate: NETWORK,
    },
    OperationCostEstimator {
        operation: "temporary_disk",
        usage_dimensions: &["byte_hours"],
        estimate: STORAGE,
    },
    OperationCostEstimator {
        operation: "shared_storage",
        usage_dimensions: &["byte_hours"],
        estimate: STORAGE,
    },
    OperationCostEstimator {
        operation: "shared_service",
        usage_dimensions: &["items", "cpu_seconds", "ram_gb_seconds", "gpu_seconds"],
        estimate: COMPUTE,
    },
    OperationCostEstimator {
        operation: "machine",
        usage_dimensions: &["machine_seconds", "uptime_seconds"],
        estimate: MACHINE,
    },
];

fn input_from_request(
    request: &EstimateRequest,
    dimension: &str,
    amount: Decimal,
    billing: CostBillingClass,
) -> CostUsageInput {
    CostUsageInput {
        operation: request.operation.clone(),
        dimension: dimension.to_owned(),
        amount,
        billing,
        machine: request.machine.clone(),
        cloud: request.cloud.clone(),
        destination: request.destination.clone(),
        network_class: request.network_class,
        request_type: request.request_type,
        direction: request.direction,
        model: request.model.clone(),
        stage: request.stage.clone(),
        tenant_markup_percent: request.tenant_markup_percent,
    }
}

fn build_expected_cost(
    engine: &PricingEngine,
    request: &EstimateRequest,
    mut lines: Vec<PricedCostLine>,
    warnings: Vec<String>,
) -> ExpectedCost {
    let raw_cost_usd: Decimal = lines.iter().map(|line| line.line.raw_cost_usd).sum();
    let markup_usd: Decimal = lines.iter().map(|line| line.markup_usd).sum();
    let tenant_price_usd: Decimal = lines.iter().map(|line| line.tenant_price_usd).sum();
    let mut unpriced = lines.is_empty() || lines.iter().any(|line| !line.line.priced);
    let mut warnings = warnings;
    if lines.is_empty() {
        warnings.push(format!(
            "no expected quantities supplied for operation '{}'",
            request.operation
        ));
    }
    for line in &lines {
        if !line.line.priced
            && let Some(reason) = &line.line.unpriced_reason
        {
            warnings.push(format!("unpriced {}: {reason}", line.line.dimension));
        }
    }
    // Drop unpriced logical-only lines when another priced cost line exists;
    // they document measurement units already covered by the priced resource.
    if lines.iter().any(|line| line.line.priced) {
        let before = lines.len();
        lines.retain(|line| line.line.priced || line.line.dimension != "audio_seconds");
        if lines.len() != before {
            unpriced = lines.iter().any(|line| !line.line.priced);
        }
    }
    let _ = engine;
    ExpectedCost {
        operation: request.operation.clone(),
        raw_cost_usd,
        markup_percent: request.tenant_markup_percent.max(Decimal::ZERO),
        markup_usd,
        tenant_price_usd,
        unpriced,
        lines,
        warnings,
    }
}

fn requested_decimal(amount: f64) -> Result<Decimal, CostError> {
    usage_decimal(amount)
}

fn estimate_compute(
    engine: &PricingEngine,
    request: &EstimateRequest,
) -> Result<ExpectedCost, CostError> {
    let mut lines = Vec::new();
    let warnings = Vec::new();
    let compute_dimensions = [
        "gpu_seconds",
        "cpu_seconds",
        "ram_gb_seconds",
        "gpu_memory_gb_seconds",
        "machine_seconds",
        "tokens",
        "external_units",
    ];
    let has_compute = [
        "gpu_seconds",
        "cpu_seconds",
        "ram_gb_seconds",
        "machine_seconds",
    ]
    .iter()
    .any(|dimension| request.quantities.get(dimension).is_some());
    for (dimension, amount) in &request.quantities.amounts {
        let amount = requested_decimal(*amount)?;
        if amount == Decimal::ZERO && *dimension != "tokens" {
            continue;
        }
        let is_compute = compute_dimensions.contains(&dimension.as_str());
        let has_operation_rate = engine
            .book
            .operation_prices
            .get(&request.operation)
            .is_some_and(|rates| rates.contains_key(dimension));
        if !is_compute && !has_operation_rate {
            if !has_compute {
                let input = input_from_request(request, dimension, amount, request.billing);
                let line = engine.cost_dimension_lines(&input, true)?;
                lines.extend(
                    line.into_iter()
                        .map(|line| apply_markup(line, request.tenant_markup_percent)),
                );
            }
            continue;
        }
        let input = input_from_request(request, dimension, amount, request.billing);
        let raw_lines = engine.cost_dimension_lines(&input, true)?;
        lines.extend(
            raw_lines
                .into_iter()
                .map(|line| apply_markup(line, request.tenant_markup_percent)),
        );
    }
    Ok(build_expected_cost(engine, request, lines, warnings))
}

fn estimate_storage(
    engine: &PricingEngine,
    request: &EstimateRequest,
) -> Result<ExpectedCost, CostError> {
    estimate_single_dimension(engine, request, &["byte_hours"], request.billing)
}

fn estimate_request(
    engine: &PricingEngine,
    request: &EstimateRequest,
) -> Result<ExpectedCost, CostError> {
    estimate_single_dimension(engine, request, &["object_requests"], request.billing)
}

fn estimate_network(
    engine: &PricingEngine,
    request: &EstimateRequest,
) -> Result<ExpectedCost, CostError> {
    estimate_single_dimension(engine, request, &["network_bytes"], request.billing)
}

fn estimate_email(
    engine: &PricingEngine,
    request: &EstimateRequest,
) -> Result<ExpectedCost, CostError> {
    estimate_single_dimension(
        engine,
        request,
        &["items"],
        CostBillingClass::Overhead(OverheadCause::Email),
    )
}

fn estimate_machine(
    engine: &PricingEngine,
    request: &EstimateRequest,
) -> Result<ExpectedCost, CostError> {
    estimate_single_dimension(
        engine,
        request,
        &["uptime_seconds", "machine_seconds"],
        request.billing,
    )
}

fn estimate_generic(
    engine: &PricingEngine,
    request: &EstimateRequest,
) -> Result<ExpectedCost, CostError> {
    let mut lines = Vec::new();
    let mut warnings = Vec::new();
    for (dimension, amount) in &request.quantities.amounts {
        let amount = requested_decimal(*amount)?;
        if amount == Decimal::ZERO {
            continue;
        }
        let input = input_from_request(request, dimension, amount, request.billing);
        let raw = engine.cost_dimension_lines(&input, true)?;
        lines.extend(
            raw.into_iter()
                .map(|line| apply_markup(line, request.tenant_markup_percent)),
        );
    }
    if lines.is_empty() {
        warnings.push(format!(
            "no configured expected price or quantities for operation '{}'",
            request.operation
        ));
    }
    Ok(build_expected_cost(engine, request, lines, warnings))
}

fn estimate_single_dimension(
    engine: &PricingEngine,
    request: &EstimateRequest,
    dimensions: &[&str],
    billing: CostBillingClass,
) -> Result<ExpectedCost, CostError> {
    let mut lines = Vec::new();
    let mut warnings = Vec::new();
    let mut found = false;
    for dimension in dimensions {
        if let Some(amount) = request.quantities.get(dimension) {
            found = true;
            let amount = requested_decimal(amount)?;
            let input = input_from_request(request, dimension, amount, billing);
            let raw = engine.cost_dimension_lines(&input, true)?;
            lines.extend(
                raw.into_iter()
                    .map(|line| apply_markup(line, request.tenant_markup_percent)),
            );
        }
    }
    if !found {
        warnings.push(format!(
            "no expected quantities for operation '{}'",
            request.operation
        ));
    }
    Ok(build_expected_cost(engine, request, lines, warnings))
}

/// Validates that every metered operation in the catalog has an estimator and
/// that the estimator registry has no extras.
pub fn validate_estimator_registry() -> Result<(), CostError> {
    let catalog: BTreeSet<&str> = catalog_operations()
        .iter()
        .map(|spec| spec.operation)
        .collect();
    let registered: BTreeSet<&str> = OPERATION_ESTIMATORS
        .iter()
        .map(|estimator| estimator.operation)
        .collect();
    for operation in &catalog {
        if !registered.contains(operation) {
            return Err(CostError::MissingEstimator((*operation).to_owned()));
        }
    }
    for operation in &registered {
        if !catalog.contains(operation) {
            return Err(CostError::InvalidConfiguration(format!(
                "estimator registered for unknown operation '{operation}'"
            )));
        }
    }
    Ok(())
}

/// Reconciles attributed, overhead, and idle cost against full machine cost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineCostReconciliation {
    /// Full machine cost for the reconciled uptime.
    pub full_machine_cost_usd: Decimal,
    /// Attributed tenant cost.
    pub attributed_cost_usd: Decimal,
    /// Attributed overhead cost.
    pub overhead_cost_usd: Decimal,
    /// Idle cost (`full - attributed - overhead`, clamped at zero).
    pub idle_cost_usd: Decimal,
    /// Amount by which attributed plus overhead exceeded full cost, if any.
    pub over_attributed_cost_usd: Decimal,
}

impl MachineCostReconciliation {
    /// Returns whether attributed plus overhead plus idle reconciles to full cost.
    #[must_use]
    pub fn reconciles(&self) -> bool {
        self.over_attributed_cost_usd == Decimal::ZERO
            && self.attributed_cost_usd + self.overhead_cost_usd + self.idle_cost_usd
                == self.full_machine_cost_usd
    }
}

/// Computes machine cost reconciliation for one reconciled uptime interval.
pub fn reconcile_machine_cost(
    quote: &MachineRateQuote,
    uptime_seconds: Decimal,
    attributed_cost_usd: Decimal,
    overhead_cost_usd: Decimal,
) -> Result<MachineCostReconciliation, CostError> {
    if uptime_seconds < Decimal::ZERO {
        return Err(CostError::InvalidRequest(
            "uptime seconds must not be negative".into(),
        ));
    }
    let full = if quote.unpriced {
        Decimal::ZERO
    } else {
        quote.whole_hourly_usd * uptime_seconds / Decimal::from(SECONDS_PER_HOUR)
    };
    let used = attributed_cost_usd + overhead_cost_usd;
    let idle = (full - used).max(Decimal::ZERO);
    let over = (used - full).max(Decimal::ZERO);
    Ok(MachineCostReconciliation {
        full_machine_cost_usd: full,
        attributed_cost_usd,
        overhead_cost_usd,
        idle_cost_usd: idle,
        over_attributed_cost_usd: over,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(value: &str) -> Decimal {
        Decimal::from_str(value).unwrap()
    }

    fn machine_home() -> MachineContext {
        MachineContext {
            machine_id: "home-4090".into(),
            groups: vec!["gpu".into()],
            provider: MachineProvider::Other,
            instance_type: "home-4090".into(),
            region: None,
            purchase_type: PurchaseType::OnDemand,
            vcpus: dec("8"),
            ram_gb: dec("32"),
            gpu_count: dec("1"),
            platform: None,
        }
    }

    fn aws_machine(instance_type: &str) -> MachineContext {
        MachineContext {
            machine_id: "aws-node".into(),
            groups: Vec::new(),
            provider: MachineProvider::Aws,
            instance_type: instance_type.into(),
            region: Some("us-east-1".into()),
            purchase_type: PurchaseType::OnDemand,
            vcpus: dec("4"),
            ram_gb: dec("16"),
            gpu_count: dec("1"),
            platform: None,
        }
    }

    #[test]
    fn usage_conversion_is_quantized_half_even_and_exact_sum() {
        assert_eq!(usage_decimal(1.234_567_890_4).unwrap(), dec("1.234567890"));
        assert_eq!(usage_decimal(1.234_567_891_4).unwrap(), dec("1.234567891"));
        assert_eq!(usage_decimal(-2.0).unwrap(), dec("-2"));
        assert!(usage_decimal(f64::NAN).is_err());
        let a = usage_decimal(0.1).unwrap();
        let b = usage_decimal(0.2).unwrap();
        assert_eq!(a + b, dec("0.3"));
        assert_eq!(format_usd(dec("1.005")), "$1.01");
        assert_eq!(format_usd_display(dec("1.234567"), 4), "1.2346");
    }

    #[test]
    fn price_precedence_operator_then_aws_then_unpriced() {
        let mut book = PriceBook::with_documented_aws();
        book.machines.push(MachinePriceOverride {
            match_pattern: "home-4090".into(),
            usd_per_vcpu_hour: Some(dec("0")),
            usd_per_gb_hour: Some(dec("0")),
            usd_per_gpu_hour: Some(dec("0.35")),
            ..MachinePriceOverride::default()
        });
        let engine = PricingEngine::new(book);
        let home = engine.machine_quote(&machine_home());
        assert_eq!(home.source, PriceSource::OperatorOverride);
        assert!(!home.unpriced);
        assert_eq!(home.gpu_per_gpu_hour_usd, dec("0.35"));
        assert_eq!(home.whole_hourly_usd, dec("0.35"));

        let aws = engine.machine_quote(&aws_machine("g4dn.xlarge"));
        assert_eq!(aws.source, PriceSource::AwsDocumented);
        assert!(!aws.unpriced);
        assert_eq!(aws.whole_hourly_usd, dec("0.526"));
        assert_eq!(aws.compute_hourly_usd, dec("0.192"));
        assert_eq!(aws.gpu_per_gpu_hour_usd, dec("0.334"));
        assert_eq!(
            aws.vcpus * aws.cpu_per_vcpu_hour_usd + aws.ram_gb * aws.ram_per_gb_hour_usd,
            dec("0.192")
        );
        assert_eq!(aws.capacity_hourly_usd(), dec("0.526"));

        let eks = engine.machine_quote(&aws_machine("eks:g4dn.xlarge"));
        assert_eq!(eks.source, PriceSource::AwsDocumented);
        assert!(!eks.unpriced);
        assert_eq!(eks.whole_hourly_usd, dec("0.526"));

        let unknown = engine.machine_quote(&aws_machine("x9.unknown"));
        assert!(unknown.unpriced);
        assert_eq!(unknown.source, PriceSource::Unpriced);
        assert_eq!(unknown.unknown_instance_type.as_deref(), Some("x9.unknown"));
        assert_eq!(unknown.whole_hourly_usd, Decimal::ZERO);

        let other = engine.machine_quote(&MachineContext {
            machine_id: "unpriced-box".into(),
            provider: MachineProvider::Other,
            vcpus: dec("4"),
            ram_gb: dec("8"),
            ..MachineContext::default()
        });
        assert!(other.unpriced);
        assert_eq!(other.source, PriceSource::Unpriced);
    }

    #[test]
    fn aws_spot_discount_and_split_override() {
        let mut book = PriceBook::with_documented_aws();
        book.aws.discount_percent = dec("25");
        book.machines.push(MachinePriceOverride {
            match_pattern: "g5.xlarge".into(),
            usd_per_compute_hour: Some(dec("0.30")),
            ..MachinePriceOverride::default()
        });
        let engine = PricingEngine::new(book);
        let mut machine = aws_machine("g5.xlarge");
        machine.purchase_type = PurchaseType::Spot;
        let quote = engine.machine_quote(&machine);
        assert_eq!(quote.source, PriceSource::OperatorOverride);
        assert_eq!(quote.whole_hourly_usd, dec("0.3018") * dec("0.75"));
        assert_eq!(
            quote.compute_hourly_usd,
            quote.whole_hourly_usd.min(dec("0.30"))
        );
        assert_eq!(
            quote.capacity_hourly_usd(),
            quote.vcpus * quote.cpu_per_vcpu_hour_usd
                + quote.ram_gb * quote.ram_per_gb_hour_usd
                + quote.gpu_count * quote.gpu_per_gpu_hour_usd
        );
    }

    #[test]
    fn fargate_and_spot_are_handled() {
        let engine = PricingEngine::new(PriceBook::with_documented_aws());
        let mut machine = MachineContext {
            machine_id: "fargate-task".into(),
            provider: MachineProvider::Aws,
            instance_type: "fargate".into(),
            vcpus: dec("2"),
            ram_gb: dec("4"),
            ..MachineContext::default()
        };
        let on_demand = engine.machine_quote(&machine);
        assert!(!on_demand.unpriced);
        assert_eq!(on_demand.cpu_per_vcpu_hour_usd, dec("0.04048"));
        assert_eq!(on_demand.ram_per_gb_hour_usd, dec("0.004445"));
        assert_eq!(
            on_demand.whole_hourly_usd,
            dec("2") * dec("0.04048") + dec("4") * dec("0.004445")
        );
        machine.purchase_type = PurchaseType::Spot;
        let spot = engine.machine_quote(&machine);
        assert!(!spot.unpriced);
        assert!(spot.whole_hourly_usd < on_demand.whole_hourly_usd);
    }

    #[test]
    fn machine_split_allocates_exactly_and_reconciles_idle() {
        let engine = PricingEngine::new(PriceBook::with_documented_aws());
        let quote = engine.machine_quote(&aws_machine("g4dn.xlarge"));
        let parts = quote.split_amount(dec("10.00"));
        let total = parts.iter().map(|(_, amount)| *amount).sum::<Decimal>();
        assert_eq!(total, dec("10.00"));
        let reconciliation =
            reconcile_machine_cost(&quote, dec("3600"), dec("0.20"), dec("0.10")).unwrap();
        assert_eq!(reconciliation.full_machine_cost_usd, dec("0.526"));
        assert_eq!(reconciliation.idle_cost_usd, dec("0.226"));
        assert!(reconciliation.reconciles());
    }

    #[test]
    fn custom_category_prices_and_unpriced_marking() {
        let mut book = PriceBook::default();
        book.storage.insert(
            "local".into(),
            StoragePrice {
                usd_per_gb_month: Some(dec("0.02")),
                ..StoragePrice::default()
            },
        );
        book.requests.usd_per_write = Some(dec("0.000005"));
        book.network.usd_per_gb_internet_out = Some(dec("0.09"));
        book.email.usd_per_message = Some(dec("0.0001"));
        book.external_services.insert(
            "llm".into(),
            ExternalServicePrice {
                usd_per_unit: Some(dec("0.01")),
                usd_per_token: Some(dec("0.000002")),
            },
        );
        let engine = PricingEngine::new(book);
        let storage = engine
            .cost_usage(&CostUsageInput {
                operation: "storage_audio".into(),
                dimension: "byte_hours".into(),
                amount: dec("730") * Decimal::from(BYTES_PER_GB),
                destination: Some("local".into()),
                ..CostUsageInput::default()
            })
            .unwrap();
        assert_eq!(storage[0].line.raw_cost_usd, dec("0.02"));
        assert!(storage[0].line.priced);

        let request = engine
            .estimate_expected_cost(&EstimateRequest {
                operation: "storage_object_request".into(),
                quantities: UsageQuantities::new().with("object_requests", 1000.0),
                request_type: Some(ObjectRequestKind::Write),
                destination: Some("local".into()),
                ..EstimateRequest::default()
            })
            .unwrap();
        assert_eq!(request.raw_cost_usd, dec("0.005"));
        assert!(!request.unpriced);

        let network = engine
            .estimate_expected_cost(&EstimateRequest {
                operation: "network_transfer".into(),
                quantities: UsageQuantities::new()
                    .with("network_bytes", f64::from(BYTES_PER_GB as u32)),
                network_class: Some(NetworkClass::Internet),
                direction: Some(NetworkDirection::Out),
                ..EstimateRequest::default()
            })
            .unwrap();
        assert_eq!(network.raw_cost_usd, dec("0.09"));

        let email = engine
            .estimate_expected_cost(&EstimateRequest {
                operation: "email".into(),
                quantities: UsageQuantities::new().with("items", 10.0),
                ..EstimateRequest::default()
            })
            .unwrap();
        assert_eq!(email.raw_cost_usd, dec("0.001"));
        assert!(email.lines[0].line.admin_only);
        assert_eq!(email.tenant_price_usd, Decimal::ZERO);

        let external = engine
            .estimate_expected_cost(&EstimateRequest {
                operation: "chat".into(),
                quantities: UsageQuantities::new().with("tokens", 1000.0),
                model: Some("llm".into()),
                ..EstimateRequest::default()
            })
            .unwrap();
        assert_eq!(external.raw_cost_usd, dec("0.002"));
        assert!(!external.unpriced);

        let missing = PricingEngine::new(PriceBook::default());
        let unpriced = missing
            .cost_usage(&CostUsageInput {
                operation: "storage_audio".into(),
                dimension: "byte_hours".into(),
                amount: dec("1"),
                destination: Some("local".into()),
                ..CostUsageInput::default()
            })
            .unwrap();
        assert!(!unpriced[0].line.priced);
        assert_eq!(unpriced[0].line.raw_cost_usd, Decimal::ZERO);
        assert!(unpriced[0].line.unpriced_reason.is_some());
    }

    #[test]
    fn configured_zero_price_is_valid_but_unconfigured_is_unpriced() {
        let mut book = PriceBook::default();
        book.email.usd_per_message = Some(Decimal::ZERO);
        let engine = PricingEngine::new(book);
        let zero = engine
            .estimate_expected_cost(&EstimateRequest {
                operation: "email".into(),
                quantities: UsageQuantities::new().with("items", 1.0),
                ..EstimateRequest::default()
            })
            .unwrap();
        assert!(!zero.unpriced);
        assert_eq!(zero.raw_cost_usd, Decimal::ZERO);
        assert!(zero.lines[0].line.priced);

        let unconfigured = PricingEngine::new(PriceBook::default())
            .estimate_expected_cost(&EstimateRequest {
                operation: "email".into(),
                quantities: UsageQuantities::new().with("items", 1.0),
                ..EstimateRequest::default()
            })
            .unwrap();
        assert!(unconfigured.unpriced);
        assert_eq!(unconfigured.raw_cost_usd, Decimal::ZERO);
    }

    #[test]
    fn markup_snapshots_and_admin_only_lines() {
        let mut book = PriceBook::default();
        book.email.usd_per_message = Some(dec("1"));
        book.external_services.insert(
            "llm".into(),
            ExternalServicePrice {
                usd_per_unit: None,
                usd_per_token: Some(dec("1")),
            },
        );
        let engine = PricingEngine::new(book);
        let billable = engine
            .cost_usage(&CostUsageInput {
                operation: "chat".into(),
                dimension: "tokens".into(),
                amount: dec("10"),
                model: Some("llm".into()),
                tenant_markup_percent: dec("15"),
                ..CostUsageInput::default()
            })
            .unwrap();
        assert_eq!(billable[0].line.raw_cost_usd, dec("10"));
        assert_eq!(billable[0].markup_usd, dec("1.5"));
        assert_eq!(billable[0].tenant_price_usd, dec("11.5"));

        let admin = engine
            .cost_usage(&CostUsageInput {
                operation: "email".into(),
                dimension: "items".into(),
                amount: dec("2"),
                billing: CostBillingClass::Overhead(OverheadCause::Email),
                tenant_markup_percent: dec("15"),
                ..CostUsageInput::default()
            })
            .unwrap();
        assert_eq!(admin[0].line.raw_cost_usd, dec("2"));
        assert_eq!(admin[0].markup_usd, Decimal::ZERO);
        assert_eq!(admin[0].tenant_price_usd, Decimal::ZERO);
        assert!(admin[0].line.admin_only);
    }

    #[test]
    fn estimator_registry_is_complete_and_fail_closed() {
        validate_estimator_registry().unwrap();
        for spec in catalog_operations() {
            assert!(
                operation_estimator(spec.operation).is_some(),
                "missing estimator for {}",
                spec.operation
            );
            assert!(validate_estimator_registry().is_ok(), "registry invalid");
        }
        let engine = PricingEngine::new(PriceBook::default());
        let error = engine
            .estimate_expected_cost(&EstimateRequest {
                operation: "not-a-metered-operation".into(),
                quantities: UsageQuantities::new().with("items", 1.0),
                ..EstimateRequest::default()
            })
            .unwrap_err();
        assert_eq!(
            error,
            CostError::MissingEstimator("not-a-metered-operation".into())
        );
    }

    #[test]
    fn estimator_compute_and_machine_expected_cost() {
        let engine = PricingEngine::new(PriceBook::with_documented_aws());
        let estimated = engine
            .estimate_expected_cost(&EstimateRequest {
                operation: "transcribe".into(),
                quantities: UsageQuantities::new()
                    .with("gpu_seconds", 3600.0)
                    .with("cpu_seconds", 3600.0)
                    .with("ram_gb_seconds", 3600.0),
                machine: Some(aws_machine("g4dn.xlarge")),
                tenant_markup_percent: dec("10"),
                ..EstimateRequest::default()
            })
            .unwrap();
        assert!(!estimated.unpriced);
        assert_eq!(estimated.raw_cost_usd, dec("0.364"));
        assert_eq!(
            estimated.tenant_price_usd,
            estimated.raw_cost_usd + estimated.markup_usd
        );
        let machine = engine
            .estimate_expected_cost(&EstimateRequest {
                operation: "machine".into(),
                quantities: UsageQuantities::new().with("machine_seconds", 3600.0),
                machine: Some(aws_machine("g4dn.xlarge")),
                ..EstimateRequest::default()
            })
            .unwrap();
        assert_eq!(machine.raw_cost_usd, dec("0.526"));
    }
}
