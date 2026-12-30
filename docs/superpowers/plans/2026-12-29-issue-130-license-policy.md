# License Policy Enforcement Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Enforce the repository's MIT OR Apache-2.0 dependency license policy in CI, document it for contributors, and ship third-party license notices in released Rust images.

**Architecture:** Add `deny.toml` with an SPDX allowlist and 17 scoped MPL-2.0 exceptions for `symphonia` crates, fix the missing `license` on `sap-asr-eval`, and add a pinned `cargo-deny` job to CI. Generate a checked-in `THIRD_PARTY_NOTICES.md` from `cargo metadata` with a tested Python script and copy it into the Rust runtime images. Document the policy and exception process in `CONTRIBUTING.md`.

**Tech Stack:** cargo-deny 0.22.3, Rust workspace, GitHub Actions, Python 3 stdlib, Docker multi-stage builds.

**Spec:** GitHub issue #130 (`gh issue view 130 --repo Wundero/sap`).

## Global Constraints

- Project license is `MIT OR Apache-2.0`; every workspace crate must declare it.
- `deny.toml` uses an allowlist, `confidence-threshold = 0.9`, `[graph] all-features = true`, and no target filter so all target platforms are checked.
- MPL-2.0 is allowed only for the 17 named `symphonia` crates (16 `symphonia*` 0.6.1 crates plus `symphonia-opus` 0.1.3), with a comment explaining why.
- GPL components may only exist as a separate program in an excluded workspace folder with its own `LICENSE` and `Cargo.lock`, reached over HTTP/socket; they never get an exception.
- CI installs cargo-deny 0.22.3 from a pinned release with SHA-256 verification (no new third-party GitHub Action, because Actions are allowlisted).
- Notices must tell recipients where to get `symphonia` source. cargo-deny does not cover native sherpa-onnx/ONNX Runtime, `ffmpeg`, Python/JavaScript packages, or model weights; document that limitation.
- No policy/legal decision is made by this change: manual review of the allowlist and notices remains a user item.

## Review Focus

- A new GPL, AGPL, or license-less dependency must fail CI, including a target-specific or feature-gated crate (all-features and all targets).
- A new MPL crate outside the named `symphonia` list must fail instead of inheriting the exception.
- Stale or hand-edited notices must fail the `--check` test; a dependency with no license fails notice generation.
- Runtime images must contain the notice file at `/usr/share/doc/sap/THIRD_PARTY_NOTICES.md` with the `symphonia` source URLs.
- Existing crates with multi-license expressions (`r-efi` offering LGPL as one choice) must still pass.

---

### Task 1: Declare `sap-asr-eval` license and add `deny.toml`

**Files:**
- Create: `deny.toml`
- Modify: `crates/sap-asr-eval/Cargo.toml:1-5`

**Interfaces:**
- Produces: `cargo deny check licenses` passes against the workspace and fails for a GPL-3.0-only crate.

- [ ] **Step 1: Write `deny.toml` from the issue with a comment explaining the MPL-2.0 exceptions and that omitting `graph.targets` checks all platforms**

Use the issue's allowlist, `confidence-threshold = 0.9`, `[graph] all-features = true`, and all 17 `symphonia*`/`symphonia-opus` exceptions.

- [ ] **Step 2: Verify the check fails on `sap-asr-eval`**

Run: `/tmp/opencode/cargo-deny/cargo-deny-0.22.3-x86_64-unknown-linux-musl/cargo-deny check licenses`
Expected: FAIL mentioning `sap-asr-eval` has no license.

- [ ] **Step 3: Add `license = "MIT OR Apache-2.0"` to `crates/sap-asr-eval/Cargo.toml`**

- [ ] **Step 4: Verify the check passes and a dummy GPL crate fails**

Run the same command in the worktree; expect success. Create a temporary cargo project in `/tmp/opencode` depending on a dummy `license = "GPL-3.0-or-later"` path crate and a copy of `deny.toml`; run `cargo-deny check licenses`; expect failure for the GPL crate.

- [ ] **Step 5: Commit**

```bash
git add deny.toml crates/sap-asr-eval/Cargo.toml
git commit -m "ci(licenses): enforce Rust license allowlist with cargo-deny"
```

### Task 2: Add pinned cargo-deny license job to CI

**Files:**
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: `deny.toml`.
- Produces: a `licenses` job on every pull request and push to `main`.

- [ ] **Step 1: Add a `licenses` job to `ci.yml`**

Run on `ubuntu-latest`: checkout with `persist-credentials: false`, install Rust via the existing pinned `dtolnay/rust-toolchain` action, download `cargo-deny-0.22.3-{x86_64,aarch64}-unknown-linux-musl.tar.gz` from the EmbarkStudios release, verify the pinned SHA-256 from the release `.sha256` files, install the binary, run `cargo deny check licenses`, and run `python3 scripts/generate_third_party_notices.py --check` (the script arrives in Task 4; add the step in Task 4).

- [ ] **Step 2: Verify workflow YAML parses**

Run: `python3 -c 'import yaml; yaml.safe_load(open(".github/workflows/ci.yml"))'`
Expected: exit 0.

- [ ] **Step 3: Commit**

```bash
git add .github/workflows/ci.yml
git commit -m "ci(licenses): run cargo deny license check on every PR"
```

### Task 3: Document dependency license policy in `CONTRIBUTING.md`

**Files:**
- Modify: `CONTRIBUTING.md`

**Interfaces:**
- Produces: contributor-facing policy, exception request process, local check command, and scope limitations.

- [ ] **Step 1: Add a "Dependency licenses" section**

Explain the allowlist, that MPL-2.0 is allowed only for the named `symphonia` crates, the separate-program rule for GPL components, how to request an exception (open an issue/PR with crate, version, license, dependency path, and alternatives; maintainers decide and add a narrow exception to `deny.toml`), how to run the check locally, and that cargo-deny does not cover native/prebuilt libraries, ffmpeg, Python/JavaScript packages, or model weights.

- [ ] **Step 2: Commit**

```bash
git add CONTRIBUTING.md
git commit -m "docs: document dependency license policy"
```

### Task 4: Generate and ship third-party license notices

**Files:**
- Create: `scripts/generate_third_party_notices.py`
- Create: `scripts/test_generate_third_party_notices.py`
- Create: `THIRD_PARTY_NOTICES.md` (generated)
- Modify: `services/sap/Dockerfile`, `services/onnx-whisper/Dockerfile`, `services/onnx-parakeet/Dockerfile`, `services/onnx-diarization/Dockerfile`
- Modify: `.github/workflows/ci.yml` (server-image verification + notices freshness step in licenses job)
- Create: `.changeset/license-notices.md`

**Interfaces:**
- Produces: `render_notices(metadata: dict) -> str`; CLI flags `--output PATH` (default `THIRD_PARTY_NOTICES.md`), `--metadata PATH` (read fixture JSON instead of running cargo), `--check` (exit 1 if output is stale/missing).

- [ ] **Step 1: Write failing tests in `scripts/test_generate_third_party_notices.py`**

Cover: sorted crate table with license/source; workspace crates excluded; MPL-2.0 section lists repository and crates.io source for `symphonia`; unlicensed third-party crate raises/fails; `--check` returns 1 for stale file and 0 for current file.

- [ ] **Step 2: Run tests to verify they fail**

Run: `python3 -m unittest scripts/test_generate_third_party_notices.py -v`
Expected: FAIL because module does not exist.

- [ ] **Step 3: Implement `scripts/generate_third_party_notices.py`**

Deterministic Markdown with header, sorted table of third-party crates (`Crate | Version | License | Source`), and an MPL-2.0 section with repository and `https://crates.io/crates/<name>/<version>` source links. Reject third-party crates without license metadata. Support `--metadata`, `--output`, `--check`.

- [ ] **Step 4: Run tests and generate `THIRD_PARTY_NOTICES.md`**

Run: `python3 -m unittest scripts/test_generate_third_party_notices.py -v` and `python3 scripts/generate_third_party_notices.py` and `python3 scripts/generate_third_party_notices.py --check`.
Expected: tests pass; file generated with `symphonia` source URLs.

- [ ] **Step 5: Copy notices into the four Rust runtime images and verify in CI**

Add `COPY --from=builder /app/THIRD_PARTY_NOTICES.md /app/LICENSE-MIT /app/LICENSE-APACHE /usr/share/doc/sap/` to each Rust Dockerfile runtime stage. In the CI server-image verify step, assert the notice file exists and mentions `symphonia`. Add `python3 scripts/generate_third_party_notices.py --check` to the `licenses` job after installing the Rust toolchain. Add `.changeset/license-notices.md` with patch bumps for `sap-server`, `onnx-whisper`, `onnx-parakeet`, and `onnx-diarization`.

- [ ] **Step 6: Commit**

```bash
git add scripts/generate_third_party_notices.py scripts/test_generate_third_party_notices.py THIRD_PARTY_NOTICES.md services/sap/Dockerfile services/onnx-whisper/Dockerfile services/onnx-parakeet/Dockerfile services/onnx-diarization/Dockerfile .github/workflows/ci.yml .changeset/license-notices.md
git commit -m "feat(images): include third-party license notices"
```

### Task 5: Record discovery and verify

**Files:**
- Create: `docs/discoveries/2026-12-29-issue-130-license-policy.md`

- [ ] **Step 1: Write the discovery file**

Record: cargo-deny omitting `targets` covers all platforms; `symphonia-opus` is a separate MPL-2.0 repo in addition to the 16 Symphonia 0.6.1 crates; Actions allowlist led to pinned release binary download; notices are generated from `cargo metadata` covering all features/targets; cargo-deny does not cover Python/native/model assets (manual follow-up); Python images do not yet carry notices.

- [ ] **Step 2: Run verification**

Run: `python3 -m unittest discover -s scripts -p 'test_*.py' -v`; `python3 scripts/validate_changesets.py`; `python3 scripts/generate_third_party_notices.py --check`; cargo-deny license check; cargo fmt/clippy/test for touched Rust package `sap-asr-eval` (metadata-only change; `cargo check -p sap-asr-eval` plus fmt check).

- [ ] **Step 3: Commit**

```bash
git add docs/discoveries/2026-12-29-issue-130-license-policy.md
git commit -m "docs(discoveries): record license policy findings"
```
