# AGENTS.md — SAP Monorepo

Instructions for AI coding agents (OpenCode, OMO, Claude Code, etc.) working in this repository.

---

## After Every Large Unit of Work

When completing a significant task (multi-file implementation, a plan phase, a feature), **always** do these three things before declaring done:

### 1. Clean build artifacts

```bash
cargo clean
```

Removes `target/` directory. Keeps the repo lean. Build artifacts are reproducible.

### 2. Write notes in DISCOVERIES.md

Document anything non-obvious encountered during implementation:
- API quirks or version-specific behavior
- Deviations from the plan spec and why
- Dependency issues and workarounds
- Test isolation tricks
- Any decisions a future maintainer would need to understand

Format: `### Phase XX — Task Name` with bulleted findings. Append to existing file.

### 3. Commit and push changes

```bash
git add -A
git commit -m "<conventional commit message>"
git push
```

Atomic commits. One logical change per commit. Use [Conventional Commits](https://www.conventionalcommits.org/) format.

---

## Repository Structure

```
sap/
├── crates/          # Shared Rust libraries (sap-core, sap-queue, sap-redis, etc.)
├── services/        # Binary service crates (gateway, workers, ASR services)
├── admin/           # Next.js admin dashboard (Phase 09)
├── admin-packages/  # Shared admin UI/config/db packages
├── packages/        # Shared JS/TS packages (sap-client-sdk)
├── migrations/      # Postgres SQL migrations
├── docker/          # Docker Compose, configs, model storage
├── plans/           # Phase implementation plans
├── docs/            # Architecture, API, deployment docs
├── scripts/         # Utility scripts
```

---

## Key Technical Details

- **Language**: Rust edition 2024 (crates + services), TypeScript (admin, packages)
- **Build**: Cargo workspace (`crates/*`, `services/*`), Bun workspace (`services/*`, `admin`, `packages/*`)
- **Orchestration**: Turborepo for task running
- **Infra**: Redis 7 (streams), Postgres 16 + pgvector
- **Testing**: `cargo test --workspace` for Rust, `bun test` for JS/TS
- **Linting**: `cargo clippy --workspace -- -D warnings`, `oxlint` for JS/TS

### Workspace Lints

- `unsafe_code = "deny"`
- `missing_docs = "warn"` — all public items need doc comments
- `unused_crate_dependencies = "warn"` — only include deps your crate actually uses
- Clippy: `all = "warn"`, `pedantic = "warn"`, `nursery = "warn"`, `cargo = "warn"`

### Running Tests

```bash
# All Rust tests
cargo test --workspace

# Specific crate
cargo test -p sap-core

# Redis-dependent tests (need docker compose up -d first)
cargo test -p sap-redis -- --test-threads=1

# All JS tests
bun run test
```

### Running Infrastructure

```bash
docker compose -f docker/docker-compose.yml up -d   # Start Redis + Postgres
docker compose -f docker/docker-compose.yml down     # Stop
```

---

## Plan Files

Implementation plans live in `plans/`. Each plan specifies tasks, dependencies, verification steps, and commit strategy. When implementing a plan:

1. Read the full plan first
2. Follow the dependency graph exactly
3. Parallelize independent tasks
4. Gate at each wave boundary (all tests pass, clippy clean, fmt clean)
5. Commit atomically per task
