# Discoveries — issue #151 review fixes

- **Inheriting workspace lints is not clean for `sap-cpu` yet**: adding
  `[lints] workspace = true` to `crates/sap-cpu/Cargo.toml` makes
  `cargo clippy -p sap-cpu` fail on existing workspace crates missing
  `package.description`/`repository`/`keywords`/`categories` metadata under
  `clippy::cargo` (plus two local pedantic style suggestions, which were fixed).
  The crate keeps the repository's current per-crate lint-inheritance state.
- **GPU-enabled ONNX services switch placement**: model Deployment templates now
  override `nodeSelector.kubernetes.io/arch` to `amd64` whenever `gpu.enabled` is true,
  even for ONNX services whose defaults are `arm64`. `scripts/check-helm-chart.sh`
  renders `modelServices.onnx-whisper.gpu.enabled=true` and asserts only five arm64
  workloads remain and the ONNX Deployment itself selects amd64.
- **CI path filters cover the installer and new crate**: `model-services.yml` now
  triggers on `crates/sap-cpu/**` and `scripts/install-sherpa-onnx.sh`, and runs
  `sap-cpu` formatting, clippy, and tests alongside the ONNX services. `ci.yml` also
  includes `sap-cpu` in the platform fmt/test/clippy package list.
