# Issue 153 mesh replicas review fixes

- `ClusterEnvelope` now carries optional `schema` and `signature_v2` fields. Schema 2 keeps
  the original `signature` over the legacy step-1 projection so old peers can still verify
  and admit new peers, and adds `signature_v2` over the full advertisement including replica
  policy, zone, and free-slot fields. A schema-0/1 envelope is accepted only when those new
  fields are absent/default; schema-2 requires `signature_v2`. The single HMAC field stays
  on the step-1 body for mixed-version admission, while `signature_v2` authenticates the
  new fields. Compatibility tests round-trip signed step-1 and step-2 envelopes through
  both old and new structs/signature verification.
- `can_unload` now gates every pipeline model until all planned replacement nodes have
  freshly loaded every model sharing that placement (colocated pipeline), using
  `ClusterState::loaded_models(node, now_ms)` which respects peer timeout/leave freshness.
  Replica trimming ranks already-loaded pipeline model count before zone spread and node
  id, and `CapacityTracker` deduplicates required model keys before checking/taking slots.
- The reconciler performs safe unloads before loads. Replacement unloads remain held back
  by `can_unload` until the new pipeline is complete, but old model sets that are no longer
  in the placement are unloaded first so incompatible old/new versions can swap without an
  OOM retry deadlock. An exclusive-capacity `ModelHost` test verifies a model-set/version
  swap converges.

Not covered here: real rolling mixed-version cluster load behavior with non-default
replica policies still lets step-1 peers ignore new policy/capacity fields by design.
