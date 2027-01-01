# Runtime settings (#118)

- **Settings documents are flat dotted-path maps.** The registry lists every runtime-adjustable
  key (`pipeline.*`, `worker.*`, `retention.*`, `audit.*`, `compliance.*`, `tenants.default_limits`);
  unknown paths and secret-looking paths are rejected before storage. Later email/spend/pricing
  slices add keys to the registry when their runtime behavior lands instead of storing inert
  keys now.
- **Locked keys are merged from the deployment file on every apply.** A file lock wins even for
  an older stored version restored on a node with a different lock set, and save/preview reject
  attempts to change a locked path. This is why the propagation failure test uses a corrupted
  stored version rather than a lock mismatch.
- **Per-tenant allowed models restrict the validated pipeline snapshot.** `pipeline_for_tenant`
  filters permitted ASR/shadow/alignment slots and rejects disallowed diarization or an empty ASR
  set; non-empty overrides validate model ids against the node's manifest registry at save time.
- **Evaluation gate evidence lives in `model_evaluation_gates`.** `sap eval --record --manifest`
  writes a passing row; both `sap models promote` and runtime settings validation require it for
  a new model binding. Runtime settings can change weights/urls/shadow slots on already-bound
  models without a new gate, but cannot introduce a different model id/version ungated.
- **Runtime settings version is stamped in session/job policy JSON.** Transcript endpoints and
  model audit inference parameters expose `settings_version` from that policy without adding a
  column or changing the domain `Transcript` struct. Reprocessing a recording stamps the current
  version on its new job policy.
- **Worker concurrency is enforced by 64 fixed idle slots gated in `WorkHandler::ready`.** Adding
  slots dynamically would need supervisor state; fixed gates let increases take effect within the
  propagation bound and decreases stop claiming after the current job while keeping in-flight
  work untouched. Slots above the configured concurrency simply sleep.
- **Worker and API processes share one `SettingsRuntime` handle per process.** The watcher polls
  every 5 seconds (10 second bound) and applies atomically; failed versions are remembered per
  process to avoid alert spam until a newer version arrives.
