# Contributing to SAP

Thanks for your interest in contributing! Bug reports, documentation fixes, and pull
requests are welcome.

By participating in this project, you agree to follow the
[Code of Conduct](CODE_OF_CONDUCT.md).

## Reporting Issues

- Search existing issues before opening a new one.
- Include clear reproduction steps, expected and actual behavior, and relevant logs.
- For security vulnerabilities, follow [SECURITY.md](SECURITY.md) instead of opening a
  public issue.

## Development Setup

Prerequisites:

- Rust (stable toolchain with `rustfmt` and `clippy`)
- Docker (for Postgres and S3-compatible test services)
- Bun `1.3.14` for the TypeScript SDK
- `uv` for the Python model services

Common commands:

```bash
# Rust platform crates
cargo test -p sap-domain -p sap-store -p sap-worker -p sap-processing -p sap-audio-store
cargo fmt -p sap-domain -p sap-store -p sap-worker -p sap-processing -p sap-audio-store -p sap-server -- --check
cargo clippy -p sap-domain -p sap-store -p sap-worker -p sap-processing -p sap-audio-store -p sap-server --all-targets --all-features -- -D warnings

# Client SDK
cd packages/sap-client-sdk
bun install --frozen-lockfile
bun run test
bun run typecheck
bun run lint

# Python model services
(cd services/vllm-qwen3-asr && uv sync --frozen && uv run pytest)
(cd services/vllm-qwen3-tts && uv sync --frozen && uv run pytest)
(cd services/torch-chatterbox && uv sync --frozen && uv run pytest)
```

See [docs/platform-testing.md](docs/platform-testing.md) for database and S3 test setup.

## Pull Requests

1. Branch from `main`.
2. Use [Conventional Commits](https://www.conventionalcommits.org/) for commit messages.
3. Sign your commits with a verified GPG or SSH key; `main` requires signed commits.
4. Keep changes focused and update tests and documentation when behavior changes.
5. Add a change file under `.changeset/` for user-visible package changes; see
   [docs/releasing.md](docs/releasing.md).
6. Ensure all CI checks pass and resolve review conversations before merging.
7. Link related issues in the PR description using `Fixes #123` or `Closes #123`.

## Dependency Licenses

Rust dependencies must pass `cargo deny check licenses` using the allowlist in
`deny.toml`. Any license not listed there fails CI, including unknown or missing license
metadata, and the check runs with all features and all target platforms. As project
policy, workspace crates must declare `license = "MIT OR Apache-2.0"`. The enforced check
only verifies that each crate declares an allowed license expression, so a workspace
crate declaring just `MIT` or `Apache-2.0` would still pass; reviewers should catch that
in review.

`MPL-2.0` is allowed only for the named `symphonia` audio decoder crates (including
`symphonia-opus`). The exception is scoped per crate so a new MPL-2.0 dependency needs a
deliberate policy decision. Recipients must be able to get the covered source; the
generated `THIRD_PARTY_NOTICES.md` lists the `symphonia` repositories and crate sources
and is shipped in the Rust runtime images.

GPL, AGPL, and LGPL dependencies are not allowed in workspace crates. A GPL component
may live in this repository only as a separate program in its own folder, excluded from
the Cargo workspace, with its own `LICENSE` and `Cargo.lock` and reached over HTTP or a
socket. No MIT/Apache crate may depend on it, and it never receives an exception in
`deny.toml`. Nothing in the repository currently needs this arrangement.

To request an exception, open an issue or pull request identifying the crate name and
version, its license expression, why it enters the dependency graph, and what
alternatives were considered. Maintainers review the policy impact and, if accepted,
add the narrowest possible exception to `deny.toml` and update this section. Do not edit
`deny.toml` to approve a new license without that review.

Run the check locally with `cargo deny check licenses` after installing `cargo-deny`
0.22.3, or let the `License policy (cargo-deny)` CI job run it. `cargo-deny` only checks
Rust crates: prebuilt `sherpa-onnx` and ONNX Runtime libraries, `ffmpeg`, Python and
JavaScript packages, and model weights are outside this check and require separate
review. After changing `Cargo.lock`, regenerate the notices with
`python3 scripts/generate_third_party_notices.py`; CI checks that the file is current.

## License

This project is dual-licensed under [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. By submitting a contribution, you agree
to license it under the same terms unless you explicitly state otherwise.
