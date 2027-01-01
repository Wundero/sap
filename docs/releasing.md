# Releasing

Each releasable package has its own semantic version. The server, model service
containers, and SDKs do not need matching version numbers.

The current release automation calculates versions, writes changelogs, and opens a
release pull request. Publishing binaries and SDK packages is handled separately and is
not enabled yet. Container images are published by `.github/workflows/images.yml`
(manually dispatched with a tag, or on `v*` tags): CPU images are published under one
multi-arch manifest tag for `linux/amd64` and `linux/arm64`, while GPU images are
published for `linux/amd64` only. Those images go to `ghcr.io/<owner>/<image>:<tag>`.

## Packages

| Package | Version file | Distribution |
|---|---|---|
| `sap-server` | `services/sap/Cargo.toml` | server binary |
| `onnx-whisper` | `services/onnx-whisper/Cargo.toml` | server binary |
| `onnx-diarization` | `services/onnx-diarization/Cargo.toml` | server binary |
| `onnx-parakeet` | `services/onnx-parakeet/Cargo.toml` | server binary |
| `vllm-qwen3-asr` | `services/vllm-qwen3-asr/pyproject.toml` | container image |
| `vllm-qwen3-tts` | `services/vllm-qwen3-tts/pyproject.toml` | container image |
| `torch-chatterbox` | `services/torch-chatterbox/pyproject.toml` | container image |
| `@sam-audio/client-sdk` | `packages/sap-client-sdk/package.json` | npm |
| `@sam-audio/client-sdk-react` | `packages/sap-client-sdk-react/package.json` | npm |
| `@sam-audio/server-sdk` | `packages/sap-server-sdk/package.json` | npm |

Package definitions and their version files live in `knope.toml`.

## Change files

A user-visible change includes a file under `.changeset/`:

```markdown
---
sap-server: minor
---

Add resumable uploads.
```

Quote scoped npm package names:

```markdown
---
"@sam-audio/client-sdk": patch
---

Reconnect when the event stream drops.
```

Use `major` for a breaking change, `minor` for a feature, and `patch` for a fix.
Only the packages named in the file are updated. CI requires every pull request to
include a change file and rejects change files with unknown packages or bump levels
other than `major`, `minor`, and `patch`; documentation and CI-only changes must
instead carry the `no-release` label.

Version rules before 1.0 follow Knope's interpretation of semantic versioning:
breaking (`major`) changes bump the minor number, while features and fixes bump the
patch number. After 1.0, major, minor, and patch bumps follow the usual rules.

Do not edit package versions or changelogs by hand. Lockfile versions are updated
with the release pull request as well.

## Release pull requests

The repository's Actions policy restricts third-party actions to an allowlist. Both release
workflows use `knope-dev/action`, so `knope-dev/action@*` must remain in that allowlist;
otherwise the workflow fails at startup without running any jobs.

The `Prepare release` workflow runs on pushes to `main` and can be dispatched
manually. If there are pending change files, it:

1. Runs Knope to calculate each affected package's next version and update its
   changelog.
2. Updates the Bun lockfile and the affected uv lockfiles.
3. Pushes the generated `automation/prepare-release` branch.
4. Opens or updates a pull request containing those changes.

Review the release pull request before merging. Pull requests are checked by the
`Release changes` workflow, which requires and validates change files without
modifying the repository. The release PR commit is created through GitHub's API so
it is signed like a change made in the web UI. Each run force-updates the
`automation/prepare-release` branch from the current `main`, so edits made directly
on the release PR branch are overwritten on the next run; update the generator or
change files instead.

The workflow uses the `release` environment, which is restricted to `main`. It
mints a short-lived token from a GitHub App installed only on this repository.
Store the app ID and private key as `RELEASE_APP_ID` and
`RELEASE_APP_PRIVATE_KEY` secrets on that environment. The app needs contents
and pull-request write permissions; no PAT is required. The default `GITHUB_TOKEN`
is not used because pull requests it creates do not trigger CI. Required reviewers
can be added to the environment to approve each release run.

After a release pull request merges, the consumed change files are gone, so the
workflow makes no further changes until new change files are added.
