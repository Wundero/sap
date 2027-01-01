//! AWS cost price lookup (Price List API and Spot Price History), cache/outage
//! fallback, and the background cost generation loop.

use std::sync::OnceLock;
use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use rust_decimal::Decimal;
use sap_domain::cost::{
    AwsCostConfig, AwsInstanceRate, AwsRateOrigin, MachineContext, MachineProvider, PriceBook,
    PricingEngine, documented_aws_rates, parse_decimal,
};
use sap_store::Store;
use serde_json::{Value, json};
use sha2::Sha256;
use url::Url;

use crate::shutdown::{Shutdown, wait_for_drain};

type HmacSha256 = Hmac<Sha256>;

const PRICE_LIST_DEFAULT_ENDPOINT: &str = "https://api.pricing.us-east-1.amazonaws.com/";
const PRICE_LIST_TARGET: &str = "AWSPriceListService.GetProducts";
const PRICE_LIST_CREDENTIALS_HELP: &str =
    "read-only AWS credentials are required (pricing:GetProducts, ec2:DescribeSpotPriceHistory)";

/// Static AWS credentials used to sign read-only pricing requests.
#[derive(Clone)]
pub struct AwsCredentials {
    /// Access key id.
    pub access_key_id: String,
    /// Secret access key.
    pub secret_access_key: String,
    /// Optional session token.
    pub session_token: Option<String>,
}

impl std::fmt::Debug for AwsCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AwsCredentials")
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[redacted]")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

impl AwsCredentials {
    /// Resolves static credentials from environment variables.
    pub fn from_env() -> Result<Self, String> {
        let access_key_id = std::env::var("AWS_ACCESS_KEY_ID")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                format!("AWS_ACCESS_KEY_ID is not configured; {PRICE_LIST_CREDENTIALS_HELP}")
            })?;
        let secret_access_key = std::env::var("AWS_SECRET_ACCESS_KEY")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| {
                format!("AWS_SECRET_ACCESS_KEY is not configured; {PRICE_LIST_CREDENTIALS_HELP}")
            })?;
        let session_token = std::env::var("AWS_SESSION_TOKEN")
            .ok()
            .filter(|value| !value.trim().is_empty());
        Ok(Self {
            access_key_id,
            secret_access_key,
            session_token,
        })
    }
}

/// Read-only AWS pricing client.
#[derive(Clone)]
pub struct AwsPricingClient {
    http: reqwest::Client,
    config: AwsCostConfig,
    credentials: AwsCredentials,
}

impl std::fmt::Debug for AwsPricingClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AwsPricingClient")
            .field("config", &self.config)
            .field("credentials", &self.credentials)
            .finish()
    }
}

impl AwsPricingClient {
    /// Creates a client from environment credentials.
    pub fn new(config: AwsCostConfig) -> Result<Self, String> {
        let credentials = AwsCredentials::from_env()?;
        Self::with_credentials(config, credentials)
    }

    /// Creates a client with explicit credentials.
    pub fn with_credentials(
        config: AwsCostConfig,
        credentials: AwsCredentials,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .map_err(|error| error.to_string())?;
        Ok(Self {
            http,
            config,
            credentials,
        })
    }

    /// Fetches the EC2 on-demand hourly price and instance attributes.
    pub async fn fetch_on_demand(
        &self,
        instance_type: &str,
        region: &str,
    ) -> Result<AwsOnDemandLookup, String> {
        let endpoint = self
            .config
            .price_list_endpoint
            .as_deref()
            .unwrap_or(PRICE_LIST_DEFAULT_ENDPOINT);
        let url = Url::parse(endpoint)
            .map_err(|error| format!("invalid price list endpoint: {error}"))?;
        let body = json!({
            "ServiceCode": "AmazonEC2",
            "Filters": [
                {"Type": "TERM_MATCH", "Field": "instanceType", "Value": instance_type},
                {"Type": "TERM_MATCH", "Field": "regionCode", "Value": region},
                {"Type": "TERM_MATCH", "Field": "operatingSystem", "Value": "Linux"},
                {"Type": "TERM_MATCH", "Field": "tenancy", "Value": "Shared"},
                {"Type": "TERM_MATCH", "Field": "preInstalledSw", "Value": "NA"},
                {"Type": "TERM_MATCH", "Field": "capacitystatus", "Value": "Used"},
                {"Type": "TERM_MATCH", "Field": "licenseModel", "Value": "No License required"}
            ],
            "MaxResults": 100
        });
        let body_bytes = serde_json::to_vec(&body).map_err(|error| error.to_string())?;
        let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let headers = sigv4_headers(SigV4Request {
            method: "POST",
            url: &url,
            query: "",
            service: "pricing",
            region: "us-east-1",
            content_type: "application/x-amz-json-1.1",
            extra_headers: &[("x-amz-target", PRICE_LIST_TARGET)],
            body: &body_bytes,
            credentials: &self.credentials,
            timestamp: &timestamp,
        });
        let mut request = self.http.post(url).body(body_bytes);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!("AWS Price List API returned HTTP {status}: {text}"));
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| format!("invalid Price List API response: {error}"))?;
        parse_price_list_response(&value, instance_type, region)
    }

    /// Fetches the EC2 spot hourly price history for an instance type and region.
    pub async fn fetch_spot(&self, instance_type: &str, region: &str) -> Result<Decimal, String> {
        let endpoint = self
            .config
            .spot_endpoint
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("https://ec2.{region}.amazonaws.com/"));
        let url =
            Url::parse(&endpoint).map_err(|error| format!("invalid spot endpoint: {error}"))?;
        let mut params = [
            ("Action", "DescribeSpotPriceHistory".to_owned()),
            ("Version", "2016-11-15".to_owned()),
            ("InstanceType", instance_type.to_owned()),
            ("ProductDescription", "Linux/UNIX".to_owned()),
            ("MaxResults", "1".to_owned()),
        ];
        params.sort_by(|left, right| left.0.cmp(right.0));
        let query: String = params
            .iter()
            .map(|(key, value)| format!("{}={}", uri_encode(key), uri_encode(value)))
            .collect::<Vec<_>>()
            .join("&");
        let timestamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let headers = sigv4_headers(SigV4Request {
            method: "GET",
            url: &url,
            query: &query,
            service: "ec2",
            region,
            content_type: "",
            extra_headers: &[],
            body: &[],
            credentials: &self.credentials,
            timestamp: &timestamp,
        });
        let mut target = url.clone();
        target.set_query(Some(&query));
        let mut request = self.http.get(target);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = request.send().await.map_err(|error| error.to_string())?;
        let status = response.status();
        let text = response.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format!(
                "AWS Spot Price History returned HTTP {status}: {text}"
            ));
        }
        parse_spot_price_response(&text)
    }

    /// Fetches on-demand and spot prices, merges fixture metadata, caches the
    /// result, and returns it as a live AWS rate.
    pub async fn fetch_and_cache_rate(
        &self,
        store: &Store,
        instance_type: &str,
        region: &str,
        now: &str,
        ttl_seconds: u64,
    ) -> Result<AwsInstanceRate, String> {
        let on_demand = self.fetch_on_demand(instance_type, region).await?;
        let spot = self.fetch_spot(instance_type, region).await.ok();
        let documented = documented_aws_rates().into_iter().find(|rate| {
            rate.instance_type.eq_ignore_ascii_case(instance_type)
                && rate.region.eq_ignore_ascii_case(region)
        });
        let rate = AwsInstanceRate {
            instance_type: instance_type.trim().to_ascii_lowercase(),
            region: region.trim().to_ascii_lowercase(),
            vcpus: on_demand
                .vcpus
                .or_else(|| documented.as_ref().map(|rate| rate.vcpus))
                .unwrap_or(0),
            ram_gb: on_demand
                .ram_gb
                .or_else(|| documented.as_ref().map(|rate| rate.ram_gb))
                .unwrap_or(Decimal::ZERO),
            gpu_count: if on_demand.gpu_count > 0 {
                on_demand.gpu_count
            } else {
                documented.as_ref().map_or(0, |rate| rate.gpu_count)
            },
            on_demand_hourly: on_demand.hourly_usd,
            spot_hourly: spot,
            compute_comparable: documented.and_then(|rate| rate.compute_comparable),
            origin: AwsRateOrigin::Live,
        };
        let expires_at = expiry(now, ttl_seconds)?;
        let raw = json!({
            "on_demand": on_demand.hourly_usd.to_string(),
            "spot": rate.spot_hourly.map(|price| price.to_string()),
            "vcpus": rate.vcpus,
            "ram_gb": rate.ram_gb.to_string(),
            "gpu_count": rate.gpu_count,
            "source": "aws_price_list_and_spot_history",
        });
        store
            .cache_aws_price(&rate, &expires_at, &raw)
            .await
            .map_err(|error| error.to_string())?;
        Ok(rate)
    }
}

/// On-demand price plus attributes parsed from the Price List API response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsOnDemandLookup {
    /// On-demand hourly USD price.
    pub hourly_usd: Decimal,
    /// vCPU count, when present in the product attributes.
    pub vcpus: Option<u32>,
    /// RAM in GB, when present in the product attributes.
    pub ram_gb: Option<Decimal>,
    /// GPU count, when present in the product attributes.
    pub gpu_count: u32,
}

/// Parses an AWS Price List API `GetProducts` response for an EC2 on-demand rate.
pub fn parse_price_list_response(
    body: &Value,
    instance_type: &str,
    region: &str,
) -> Result<AwsOnDemandLookup, String> {
    let items: Vec<Value> = if let Some(list) = body.get("PriceList").and_then(Value::as_array) {
        let mut parsed = Vec::new();
        for item in list {
            match item {
                Value::String(text) => {
                    let value: Value = serde_json::from_str(text)
                        .map_err(|error| format!("invalid PriceList entry: {error}"))?;
                    parsed.push(value);
                }
                value @ Value::Object(_) => parsed.push(value.clone()),
                _ => {}
            }
        }
        parsed
    } else if let Some(products) = body.get("products").and_then(Value::as_object) {
        products.values().cloned().collect()
    } else {
        Vec::new()
    };
    let instance_lower = instance_type.to_ascii_lowercase();
    let region_lower = region.to_ascii_lowercase();
    let mut fallback: Option<AwsOnDemandLookup> = None;
    for item in &items {
        let product = item.get("product").unwrap_or(item);
        let attributes = product
            .get("attributes")
            .or_else(|| product.get("Attributes"))
            .and_then(Value::as_object);
        let item_type = attributes
            .and_then(|attrs| {
                attrs
                    .get("instanceType")
                    .or_else(|| attrs.get("InstanceType"))
            })
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        if let Some(item_type) = &item_type
            && item_type != &instance_lower
        {
            continue;
        }
        let item_region = attributes
            .and_then(|attrs| attrs.get("regionCode").or_else(|| attrs.get("location")))
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase);
        if let Some(item_region) = &item_region
            && item_region != &region_lower
            && item_region != "us east (n. virginia)"
        {
            continue;
        }
        let vcpus = attributes
            .and_then(|attrs| attrs.get("vcpu").or_else(|| attrs.get("vCPU")))
            .and_then(Value::as_str)
            .and_then(|value| value.trim().parse::<u32>().ok());
        let ram_gb = attributes
            .and_then(|attrs| attrs.get("memory").or_else(|| attrs.get("Memory")))
            .and_then(Value::as_str)
            .and_then(parse_memory_gib);
        let gpu_count = attributes
            .and_then(|attrs| {
                attrs
                    .get("gpu")
                    .or_else(|| attrs.get("GPU"))
                    .or_else(|| attrs.get("gpuCount"))
            })
            .and_then(Value::as_str)
            .and_then(|value| value.trim().parse::<u32>().ok())
            .unwrap_or(0);
        let terms = item
            .get("terms")
            .and_then(|terms| terms.get("OnDemand"))
            .and_then(Value::as_object);
        let Some(terms) = terms else {
            continue;
        };
        for term in terms.values() {
            let Some(dimensions) = term.get("priceDimensions").and_then(Value::as_object) else {
                continue;
            };
            for dimension in dimensions.values() {
                let unit = dimension
                    .get("unit")
                    .and_then(Value::as_str)
                    .unwrap_or("Hrs");
                if unit != "Hrs" {
                    continue;
                }
                let Some(price_text) = dimension
                    .get("pricePerUnit")
                    .and_then(|prices| prices.get("USD"))
                    .and_then(Value::as_str)
                else {
                    continue;
                };
                let hourly_usd = parse_decimal(price_text)
                    .map_err(|error| format!("invalid AWS hourly price: {error}"))?;
                let lookup = AwsOnDemandLookup {
                    hourly_usd,
                    vcpus,
                    ram_gb,
                    gpu_count,
                };
                if item_type.is_some() {
                    return Ok(lookup);
                }
                if fallback.is_none() {
                    fallback = Some(lookup);
                }
            }
        }
    }
    fallback.ok_or_else(|| {
        format!(
            "no on-demand AWS price found for instance type '{instance_type}' in region '{region}'"
        )
    })
}

fn parse_memory_gib(value: &str) -> Option<Decimal> {
    let trimmed = value.trim();
    let mut parts = trimmed.split_whitespace();
    let number = parts.next()?;
    let amount = parse_decimal(number).ok()?;
    match parts.next().map(str::to_ascii_lowercase).as_deref() {
        None => Some(amount),
        Some("gib") | Some("gb") => Some(amount),
        Some("mib") | Some("mb") => Some(amount / Decimal::from(1024)),
        Some("tib") | Some("tb") => Some(amount * Decimal::from(1024)),
        Some(_) => None,
    }
}

/// Parses an EC2 `DescribeSpotPriceHistory` XML or JSON response.
pub fn parse_spot_price_response(body: &str) -> Result<Decimal, String> {
    if let Ok(value) = serde_json::from_str::<Value>(body) {
        let history = value
            .get("SpotPriceHistory")
            .or_else(|| value.get("spotPriceHistory"))
            .and_then(Value::as_array);
        if let Some(history) = history {
            for item in history {
                if let Some(price) = item
                    .get("SpotPrice")
                    .or_else(|| item.get("spotPrice"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        item.get("SpotPrice")
                            .or_else(|| item.get("spotPrice"))
                            .and_then(Value::as_f64)
                            .map(|_| "")
                    })
                {
                    if !price.is_empty() {
                        return parse_decimal(price)
                            .map_err(|error| format!("invalid spot price: {error}"));
                    }
                    if let Some(number) = item
                        .get("SpotPrice")
                        .or_else(|| item.get("spotPrice"))
                        .and_then(Value::as_f64)
                    {
                        return Decimal::try_from(number)
                            .map_err(|error| format!("invalid spot price: {error}"));
                    }
                }
            }
        }
    }
    if let Some(start) = body.find("<spotPrice>") {
        let rest = &body[start + "<spotPrice>".len()..];
        if let Some(end) = rest.find("</spotPrice>") {
            return parse_decimal(&rest[..end])
                .map_err(|error| format!("invalid spot price: {error}"));
        }
    }
    Err("no spot price found in AWS response".into())
}

/// Resolves an AWS rate with fresh cache, live API, stale cache fallback, and
/// finally the documented fixture left to the pricing engine.
pub async fn resolve_aws_rate(
    store: &Store,
    client: Option<&AwsPricingClient>,
    instance_type: &str,
    region: &str,
    now: &str,
    ttl_seconds: u64,
) -> Result<AwsInstanceRate, String> {
    let instance_type = instance_type.trim().to_ascii_lowercase();
    let region = region.trim().to_ascii_lowercase();
    if let Some(rate) = store
        .cached_aws_rate(&instance_type, &region, Some(now), false)
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(rate);
    }
    if let Some(client) = client {
        match client
            .fetch_and_cache_rate(store, &instance_type, &region, now, ttl_seconds)
            .await
        {
            Ok(rate) => return Ok(rate),
            Err(error) => {
                if let Some(stale) = store
                    .cached_aws_rate(&instance_type, &region, Some(now), true)
                    .await
                    .map_err(|store_error| store_error.to_string())?
                {
                    return Ok(stale);
                }
                return Err(format!(
                    "live AWS pricing failed ({error}) and no cached price exists"
                ));
            }
        }
    }
    if let Some(stale) = store
        .cached_aws_rate(&instance_type, &region, Some(now), true)
        .await
        .map_err(|error| error.to_string())?
    {
        return Ok(stale);
    }
    Err(format!(
        "AWS pricing client unavailable and no cached price for '{instance_type}' in '{region}'"
    ))
}

static CONFIGURED_PRICE_BOOK: OnceLock<PriceBook> = OnceLock::new();

/// Installs the deployment cost price book used by spend reservations.
pub fn install_price_book(book: PriceBook) {
    let _ = CONFIGURED_PRICE_BOOK.set(book);
}

/// Returns the configured deployment price book, or an empty/default book.
#[must_use]
pub fn configured_price_book() -> PriceBook {
    CONFIGURED_PRICE_BOOK
        .get()
        .cloned()
        .unwrap_or_else(PriceBook::with_documented_aws)
}

/// Builds a pricing engine from base configuration and fresh/stale AWS cache.
pub async fn pricing_engine_with_cache(
    store: &Store,
    base: &PriceBook,
    now: Option<&str>,
) -> PricingEngine {
    let mut book = match store.effective_price_book(base, now).await {
        Ok(book) => book,
        Err(error) => {
            tracing::warn!(%error, "failed to load effective cost price overrides");
            base.clone()
        }
    };
    match store.cached_aws_prices(now, true).await {
        Ok(rates) => book.aws_rates.extend(rates),
        Err(error) => tracing::warn!(%error, "failed to load cached AWS prices"),
    }
    PricingEngine::new(book)
}

fn expiry(now: &str, ttl_seconds: u64) -> Result<String, String> {
    let parsed = chrono::DateTime::parse_from_rfc3339(now)
        .map_err(|error| format!("invalid AWS cache timestamp '{now}': {error}"))?;
    let ttl = i64::try_from(ttl_seconds).map_err(|_| "AWS cache ttl too large".to_owned())?;
    let expires = parsed.with_timezone(&chrono::Utc) + chrono::Duration::seconds(ttl);
    Ok(expires.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

struct SigV4Request<'a> {
    method: &'a str,
    url: &'a Url,
    query: &'a str,
    service: &'a str,
    region: &'a str,
    content_type: &'a str,
    extra_headers: &'a [(&'a str, &'a str)],
    body: &'a [u8],
    credentials: &'a AwsCredentials,
    timestamp: &'a str,
}

fn sigv4_headers(request: SigV4Request<'_>) -> Vec<(String, String)> {
    let host = request.url.port().map_or_else(
        || request.url.host_str().unwrap_or_default().to_owned(),
        |port| format!("{}:{port}", request.url.host_str().unwrap_or_default()),
    );
    let path = if request.url.path().is_empty() {
        "/"
    } else {
        request.url.path()
    };
    let payload_hash = sha256_hex(request.body);
    let mut headers = vec![
        ("host".to_owned(), host),
        ("x-amz-date".to_owned(), request.timestamp.to_owned()),
    ];
    if !request.content_type.is_empty() {
        headers.push(("content-type".to_owned(), request.content_type.to_owned()));
    }
    for (name, value) in request.extra_headers {
        headers.push(((*name).to_owned(), (*value).to_owned()));
    }
    if let Some(token) = &request.credentials.session_token {
        headers.push(("x-amz-security-token".to_owned(), token.clone()));
    }
    headers.sort_by(|left, right| left.0.cmp(&right.0));
    let canonical_headers: String = headers
        .iter()
        .map(|(name, value)| format!("{name}:{}\n", value.trim()))
        .collect();
    let signed_headers = headers
        .iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>()
        .join(";");
    let canonical_request = format!(
        "{}\n{path}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        request.method, request.query
    );
    let date = &request.timestamp[..8];
    let scope = format!("{date}/{}/{}/aws4_request", request.region, request.service);
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{}\n{scope}\n{}",
        request.timestamp,
        sha256_hex(canonical_request.as_bytes())
    );
    let mut key = hmac_sha256(
        format!("AWS4{}", request.credentials.secret_access_key).as_bytes(),
        date.as_bytes(),
    );
    key = hmac_sha256(&key, request.region.as_bytes());
    key = hmac_sha256(&key, request.service.as_bytes());
    key = hmac_sha256(&key, b"aws4_request");
    let signature = hex_encode(&hmac_sha256(&key, string_to_sign.as_bytes()));
    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed_headers}, Signature={signature}",
        request.credentials.access_key_id
    );
    let mut output: Vec<(String, String)> = headers
        .into_iter()
        .filter(|(name, _)| name != "host")
        .collect();
    output.push(("authorization".to_owned(), authorization));
    output
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    let digest = Sha256::digest(data);
    hex_encode(&digest)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn uri_encode(value: &str) -> String {
    let mut output = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            output.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(output, "%{byte:02X}");
        }
    }
    output
}

async fn refresh_aws_prices(
    store: &Store,
    config: &PriceBook,
    machines: &[sap_store::MachineHeartbeatRecord],
) {
    if !config.aws.enabled {
        return;
    }
    let client = match AwsPricingClient::new(config.aws.clone()) {
        Ok(client) => client,
        Err(error) => {
            tracing::debug!(%error, "AWS pricing refresh skipped");
            return;
        }
    };
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    for machine in machines {
        let context = MachineContext::from_heartbeat(
            &machine.machine_id,
            &machine.instance_type,
            &machine.hardware,
            &config.aws,
        );
        if context.provider != MachineProvider::Aws
            || context.instance_type.is_empty()
            || context.instance_type == "unknown"
            || context.instance_type.contains("fargate")
        {
            continue;
        }
        let region = context.region.clone().unwrap_or_else(|| "us-east-1".into());
        if let Err(error) = resolve_aws_rate(
            store,
            Some(&client),
            &context.instance_type,
            &region,
            &now,
            config.aws.cache_ttl_seconds,
        )
        .await
        {
            tracing::warn!(
                %error,
                instance_type = %context.instance_type,
                region = %region,
                "AWS price refresh failed; using cache/documented fallback"
            );
        }
    }
}

/// Periodically generates missing cost facts and reconciles the current hour's
/// machine idle cost. Recalculation of existing facts remains explicit/audited.
pub async fn run_cost_generation(store: Store, config: PriceBook, shutdown: Shutdown) {
    let mut drain = shutdown.subscribe();
    let mut tick = tokio::time::interval(Duration::from_secs(300));
    loop {
        tokio::select! {
            () = wait_for_drain(&mut drain) => return,
            _ = tick.tick() => {}
        }
        let machines = store.latest_machine_heartbeats().await.unwrap_or_default();
        refresh_aws_prices(&store, &config, &machines).await;
        let engine = pricing_engine_with_cache(&store, &config, None).await;
        match store.generate_costs(&engine, None, None).await {
            Ok(generation) if generation.cost_records > 0 => {
                tracing::info!(
                    usage_records = generation.usage_records,
                    cost_records = generation.cost_records,
                    "generated cost records"
                );
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "cost generation failed"),
        }
        let hour_start = chrono::Utc::now().format("%Y-%m-%dT%H:00:00Z").to_string();
        for machine in machines {
            if let Err(error) = store
                .reconcile_machine_hour_cost(&engine, &machine.machine_id, &hour_start)
                .await
            {
                tracing::warn!(
                    %error,
                    machine_id = %machine.machine_id,
                    "machine cost reconciliation failed"
                );
            }
        }
    }
}

/// Clears stale cache entries when AWS pricing is configured to fetch on demand.
pub async fn remove_cached_aws_price(
    store: &Store,
    instance_type: &str,
    region: &str,
) -> Result<(), String> {
    store
        .delete_aws_price_cache(instance_type, region)
        .await
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_price_list_api_response_and_memory() {
        let product = json!({
            "product": {
                "attributes": {
                    "instanceType": "g4dn.xlarge",
                    "regionCode": "us-east-1",
                    "vcpu": "4",
                    "memory": "16 GiB",
                    "gpu": "1"
                }
            },
            "terms": {
                "OnDemand": {
                    "TERM": {
                        "priceDimensions": {
                            "DIM": {
                                "unit": "Hrs",
                                "pricePerUnit": {"USD": "0.5260000000"}
                            }
                        }
                    }
                }
            }
        });
        let body = json!({"PriceList": [product.to_string()]});
        let parsed = parse_price_list_response(&body, "g4dn.xlarge", "us-east-1").unwrap();
        assert_eq!(parsed.hourly_usd, parse_decimal("0.526").unwrap());
        assert_eq!(parsed.vcpus, Some(4));
        assert_eq!(parsed.ram_gb, Some(Decimal::from(16)));
        assert_eq!(parsed.gpu_count, 1);
        assert_eq!(
            parse_memory_gib("512 MiB"),
            Some(parse_decimal("0.5").unwrap())
        );
        assert!(parse_price_list_response(&json!({"PriceList": []}), "x", "us-east-1").is_err());
    }

    #[test]
    fn parses_spot_xml_and_json_responses() {
        let xml = "<DescribeSpotPriceHistoryResponse><spotPriceHistorySet><item>\
            <instanceType>g4dn.xlarge</instanceType><spotPrice>0.157800</spotPrice>\
            </item></spotPriceHistorySet></DescribeSpotPriceHistoryResponse>";
        assert_eq!(
            parse_spot_price_response(xml).unwrap(),
            parse_decimal("0.1578").unwrap()
        );
        let json = r#"{"SpotPriceHistory":[{"SpotPrice":"0.241400"}]}"#;
        assert_eq!(
            parse_spot_price_response(json).unwrap(),
            parse_decimal("0.2414").unwrap()
        );
        assert!(parse_spot_price_response("<xml/>").is_err());
    }

    #[test]
    fn purchase_type_and_fixture_rates_are_documented() {
        use sap_domain::cost::PurchaseType;
        assert_eq!(PurchaseType::parse("spot"), Some(PurchaseType::Spot));
        let rates = documented_aws_rates();
        let g6 = rates
            .iter()
            .find(|rate| rate.instance_type == "g6.xlarge")
            .unwrap();
        assert_eq!(g6.gpu_count, 1);
        assert_eq!(g6.compute_comparable.as_deref(), Some("m5.xlarge"));
    }
}
