# Usage costs (#109)

The cost engine turns durable usage-ledger facts into exact-decimal USD cost
records. Tenant usage/cost reporting is documented in
[tenant-reporting.md](tenant-reporting.md); admin reporting (#110), spend limits
(#124), email delivery and settings UI remain separate slices.

## Exact arithmetic and usage conversion

- Money uses `rust_decimal::Decimal` (up to 28 significant decimal digits).
  Costs, quantities, unit prices, markups and snapshots are stored as Postgres
  `numeric` and bind/read as decimal text; nothing is rounded to cents before
  display.
- Display helpers (`format_usd`, `format_usd_display`) are the only rounding
  boundary.
- Ledger usage amounts are recorded as `f64`. At the costing boundary each
  amount is converted once by `usage_decimal`: finite `f64`, converted with
  `Decimal::from_f64_retain`, then quantized to 9 fractional digits with
  round-half-even. Reconciliation derives idle cost from the full machine cost
  minus the same quantized attributed/overhead amounts, so
  `attributed + overhead + idle == full` exactly.
- Conversions: 1 hour = 3,600 seconds; 1 GB = 1,073,741,824 bytes; 1 month =
  730 hours for byte-hour -> GB-month. GPU/CPU/RAM usage is priced from
  `gpu_seconds`, `cpu_seconds` and `ram_gb_seconds`; `machine_seconds` and
  `uptime_seconds` are reconciliation quantities rather than a second charge.

## Price precedence and categories

For a machine:

1. Explicit operator override (TOML `[[costs.machines]]` or an effective
   database override).
2. AWS price when the machine is on AWS: on-demand Price List API or Spot Price
   History; cached rate; then the documented fixture rate in
   `documented_aws_rates()`.
3. `$0` marked `price_source = unpriced` with a visible reason. An explicitly
   configured `$0` price is valid (`priced = true`) and is not unpriced.

AWS selection detects the machine's instance type, region and purchase type
(`on_demand` or `spot`). EC2 instances and EKS nodes use EC2 prices; `Fargate`
tasks use documented vCPU-hour and GB-hour rates (Fargate Spot defaults to a
70% discount, configurable). Unknown instance types are stored with
`price_source = unpriced`, `priced = false`, and an `unpriced_reason`/snapshot
warning instead of pretending to be free.

Cost categories are `gpu`, `cpu`, `ram`, `disk`, `object_storage`, `network`,
`external_service` and `email`. External services (for example hosted LLMs) and
email are their own categories. Missing configured prices produce a `$0` line
with `priced = false` and a reason, visible to later admin reporting.

### Machine split

AWS returns one whole-instance price. The engine takes a comparable non-GPU
instance in the same region/purchase type (documented `compute_comparable` or
matching fixture), applies the same AWS discount, and prices CPU+RAM at that
comparable hourly rate. The remainder is the GPU price. The comparable compute
price is split 50/50 between CPU and RAM by default to derive per-vCPU-hour and
per-GB-hour component rates. Operators can override the split with
`usd_per_compute_hour`, `gpu_share`, or direct per-component rates in
`[[costs.machines]]`/database overrides. Documentation fixtures and the formula
are deterministic so attributed + idle cost reconstruct the whole machine price.

To avoid double charging, usage costs use the finest recorded resource
dimensions (`gpu_seconds`, `cpu_seconds`, `ram_gb_seconds`); `machine_seconds`
and `gpu_memory_gb_seconds` are measurement/reconciliation detail.

## Configuration TOML

```toml
[costs.aws]
enabled = true                 # optional; default true
provider = "auto"              # aws | other | none | auto (detect known AWS instance types/Fargate)
region = "us-east-1"
purchase_type = "on_demand"    # on_demand | spot
discount_percent = 0           # Savings Plans / EDP / private discount; 0..100
# fargate_spot_discount_percent = 70
# cache_ttl_seconds = 21600
# price_list_endpoint = "https://api.pricing.us-east-1.amazonaws.com/"
# spot_endpoint = "https://ec2.us-east-1.amazonaws.com/"

[[costs.machines]]
match = "home-4090"            # machine id, machine group, group:<name>, or glob
usd_per_vcpu_hour = 0.0
usd_per_gb_hour = 0.0
usd_per_gpu_hour = 0.35
# whole_usd_per_hour = 0.80    # optional whole-machine price
# usd_per_compute_hour = 0.25  # optional split override (CPU+RAM)
# gpu_share = 0.5              # optional split override

[costs.storage.local]
usd_per_gb_month = 0.02
# usd_per_request_write = 0.000005
# usd_per_request_read = 0.0000004
# usd_per_request_list = 0.000005

[costs.requests]
usd_per_write = 0.000005
usd_per_read = 0.0000004
usd_per_list = 0.000005

[costs.network]
usd_per_gb_internet_in = 0.0
usd_per_gb_internet_out = 0.09
usd_per_gb_same_region_in = 0.0
usd_per_gb_same_region_out = 0.01
usd_per_gb_other_region_in = 0.02
usd_per_gb_other_region_out = 0.02

[costs.email]
usd_per_message = 0.0001

[costs.external_services.llm]
usd_per_unit = 0.0
usd_per_token = 0.000002

# Optional per-operation expected-cost unit rates, keyed by metered operation
# then usage dimension. Explicit zero is a valid configured price.
[costs.operations.transcribe]
audio_seconds = 0.0001
```

Environment overrides: `SAP_COSTS_AWS_ENABLED`, `SAP_COSTS_PROVIDER`,
`SAP_COSTS_AWS_REGION`, `SAP_COSTS_AWS_PURCHASE_TYPE`,
`SAP_COSTS_AWS_DISCOUNT_PERCENT`.

## AWS Price List API, Spot history, cache and outage fallback

- On-demand prices are requested from the AWS Price List Query API
  (`AWSPriceListService.GetProducts`, service `pricing`, region `us-east-1`)
  filtered to Linux/Shared/Used EC2 instance prices; responses are parsed from
  `PriceList` entries.
- Spot prices are requested from EC2 `DescribeSpotPriceHistory` (service `ec2`,
  configured region) and parsed from XML or JSON.
- Fetched prices are cached in `aws_price_cache` with a TTL
  (`costs.aws.cache_ttl_seconds`, default 6 hours). Lookup order is fresh cache
  -> live API -> stale cache during an outage -> documented AWS fixture -> `$0`
  unpriced. An unreachable AWS API therefore never blocks work or costing.
- The client currently signs with `AWS_ACCESS_KEY_ID`,
  `AWS_SECRET_ACCESS_KEY` and optional `AWS_SESSION_TOKEN` from the process
  environment; wiring the broader workload/role credential chain belongs with
  the AWS roles follow-up (#11).
- The AWS Price List API does not include Savings Plans/EDP discounts, so set
  `costs.aws.discount_percent` to apply the contract discount to list/spot
  prices.

### Required read-only AWS permissions

Attach a read-only policy; no pricing or EC2 write actions are needed:

```json
{
  "Version": "2012-10-17",
  "Statement": [
    {
      "Effect": "Allow",
      "Action": [
        "pricing:GetProducts",
        "ec2:DescribeSpotPriceHistory"
      ],
      "Resource": "*"
    }
  ]
}
```

The application never creates, modifies or deletes AWS resources for costing.

## Idle, overhead, admin-only visibility and markup

- Usage billed as billable is `billing_class = attributed`; overhead records
  keep `billing_class = overhead` and their cause (`failed_attempt`,
  `shadow_model`, `reembedding`, `evaluation`, `email`, `shared_service`).
- Machine idle time is written as admin-only `billing_class = idle` cost lines
  under the reserved shared overhead tenant. Reconciliation uses heartbeat
  uptime and the machine split; attributed + overhead + idle equals the full
  machine cost for the hour. Storage has no idle charge: all storage byte-hours
  are attributed or shared overhead, and corrections are signed ledger rows.
- Email is always admin-only (`admin_only = true`), even if its ledger rows are
  misclassified. Idle and overhead lines carry zero tenant markup and zero
  tenant price.
- Tenant price = raw cost + tenant markup percent (default `0%`). Each cost
  row snapshots the price used (`price_source`, `unit_price_usd`,
  `price_snapshot`, quantity and unit) and the markup used (`markup_percent`,
  `markup_usd`, `tenant_price_usd`). Later price or markup changes never rewrite
  existing rows.
- Database price overrides (`set_cost_price_override`) and tenant markup changes
  (`set_tenant_markup`) take an `effective_from` timestamp, apply from that time
  when costs are computed/recalculated, and write `admin_audit` entries
  (`costs.price.set`, `costs.markup.set`).
- Recalculation (`recalculate_costs`) is explicit and audited
  (`costs.recalculate` plus a `cost_recalculations` row). It appends signed
  `entry_kind = adjustment` rows linked to the corrected cost row; originals
  remain immutable. Cost facts carry `hour_bucket`, `day_bucket`, `finality`
  (`provisional`, `final`, `adjusted`), tenant/app/user/resource/machine/
  operation/category dimensions and an optional reservation link seam for later
  #110/#111 reporting and #124 spend reservations/limits.

## Admin cost reporting (#110)

Admin credentials with `billing`, `read_only`, `full` or legacy unscoped access can
query `GET /v1/admin/usage`, `/v1/admin/costs`, `/v1/admin/costs/machines`,
`/v1/admin/costs/overhead` and `/v1/admin/performance`. Reports read durable Postgres
rollups (`usage_rollups`, `cost_rollups`) and performance minute summaries rather than
depending on OTel exporters. Cost rows show `raw_cost_usd`, `markup_usd` and
`tenant_price_usd` separately; admin-only idle/overhead lines have zero markup and zero
tenant price, are broken down by cause and are included in grand totals. Responses
only contain internal IDs and safe labels, and carry estimated/unpriced/settling
indicators. Usage and cost reports accept filters, multi-grouping, hour/day/month
steps, stable keyset cursors and CSV export. Machine reports combine hourly rollups
with reconciled use/idle time, and performance percentiles combine replica histogram
buckets before interpolation rather than averaging replica percentiles.

## Operation cost estimator registry

`sap_domain::cost::OPERATION_ESTIMATORS` registers one estimator for every
metered operation in `METERED_OPERATIONS`; a completeness test fails if a
catalog operation is missing or an estimator is extra.
`PricingEngine::estimate_expected_cost` fails closed with
`CostError::MissingEstimator` for an unknown/unsupported operation. A missing
price returns `$0` with `unpriced = true`; an explicit configured `$0` returns
`priced = true`. Expected cost includes raw cost, markup snapshot and tenant
price for the later spend-limit reservation path (#124).

## AWS bill comparison plan (not run)

No live AWS bill comparison was possible in this environment. Fixture rates in
`documented_aws_rates()` are documented test/offline rates, not a verified live
bill. The comparison plan for a deployment is:

1. Run a known workload for at least one full UTC hour with machine heartbeats,
   `costs.aws.region`/purchase type correct, and `pricing:GetProducts` +
   `ec2:DescribeSpotPriceHistory` granted.
2. Export `cost_records` summed by `hour_bucket`, `machine`, `category`,
   `billing_class` and `overhead_cause`.
3. Pull the matching AWS Cost and Usage Report / Cost Explorer lines for EC2
   (or Fargate) on-demand/Spot, S3 storage and requests, data transfer and any
   external service billed outside AWS.
4. Compare per category and document the difference. Expected differences to
   review, not hide:
   - spot prices change during the hour and the API returns the latest point;
   - Savings Plans/EDR/private discounts need `costs.aws.discount_percent`;
   - Fargate Spot uses a documented 70% default discount unless configured;
   - EKS control-plane fixed charges, NAT gateways, load balancers and other
     shared services must be recorded separately as shared-service overhead;
   - network tiers, free tier, taxes, credits and minimum storage request
     charges are not modeled by a flat per-GB/request fixture;
   - presigned storage downloads bypass server metering (existing #108 gap);
   - billing is reconciled per usage/data interval, while a bill is a monthly
     aggregate and may lag by hours.

Any observed residual should be recorded in a discovery note with the bill
period and configuration, rather than claiming this slice ran a live bill
comparison.

## Spend limits and expected-cost reservations (#124)

Each tenant has an optional admin maximum and an optional tenant self-limit; the
lower non-null value applies and `NULL` means unlimited. Current spend sums
attributed, non-admin-only `cost_records.tenant_price_usd` (markup included) in
the tenant's configured UTC reset period. Overhead, idle, email and missing-price
records never count. New work reserves expected tenant price on its existing
quota reservation using the operation estimators; concurrent starts serialize on
the tenant spend row. Because cost facts are generated periodically, a short
window exists between a reservation releasing at completion and its cost record
being generated, and accepted work can still finish slightly over the limit.
