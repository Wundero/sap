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

## License

This project is dual-licensed under [MIT](LICENSE-MIT) or
[Apache-2.0](LICENSE-APACHE), at your option. By submitting a contribution, you agree
to license it under the same terms unless you explicitly state otherwise.
