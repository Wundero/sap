# Cost engine (#109)

- **Exact decimal conversion boundary.** Usage rows are `f64`; the cost engine
  converts them once with `rust_decimal` (`from_f64_retain` then 9-decimal
  half-even quantization) and stores/reads `numeric` as decimal text. Idle cost
  is derived as full machine cost minus the quantized attributed/overhead cost,
  so reconciliation remains exact and display rounding happens only in format
  helpers.
- **Machine pricing.** Operator machine/group overrides precede AWS; AWS uses
  live/cached Price List API (`GetProducts`) and Spot Price History
  (`DescribeSpotPriceHistory`), then documented fixtures. Whole-instance AWS
  prices split CPU/RAM at a comparable non-GPU instance's hourly rate (split
  50/50 between CPU and RAM by default) and assign the remainder to GPU, with
  operator split overrides. Fargate uses documented vCPU/GB rates and a 70%
  default Spot discount. Unknown instance types remain visible as unpriced `$0`.
- **Cost driver choice.** Costing uses the finest recorded resource dimensions
  (`gpu_seconds`, `cpu_seconds`, `ram_gb_seconds`) for machine compute;
  `machine_seconds`/`gpu_memory_gb_seconds` are reconciliation/measurement
  detail so a single operation is not charged twice. Storage, request, network,
  external-service and email prices are category-specific. Email is always
  admin-only.
- **History and audit.** `cost_price_overrides` and `cost_markups` carry
  `effective_from` and write `admin_audit` rows. `cost_records` snapshots price
  source/unit/snapshot and markup/tenant price; recalculation is explicit,
  audited, and appends signed `adjustment` rows linked to immutable originals.
  Cost facts include hourly/daily buckets, finality, overhead causes and a
  reservation link seam for #110/#111/#124.
- **Estimator completeness.** `OPERATION_ESTIMATORS` covers every catalog entry;
  tests fail on missing/extra estimators and `estimate_expected_cost` fails
  closed for unknown operations. Missing price returns `$0`/unpriced; explicit
  configured `$0` is valid/priced.
- **AWS comparison.** No live AWS bill comparison was run (no live AWS pricing
  access in this environment). `docs/costs.md` documents the comparison plan
  and expected differences; fixture rates are documented offline/fallback
  values, and the AWS client currently uses environment static credentials
  rather than the full workload role chain.
- **Limits.** A flat network/storage fixture cannot model tiers/free-tier/
  taxes/credits; Fargate capacity is taken from heartbeat hardware/instance
  metadata; presigned downloads remain the #108 metering gap. The background
  generation loop scans missing cost facts periodically while existing facts
  change only through explicit audited recalculation.
