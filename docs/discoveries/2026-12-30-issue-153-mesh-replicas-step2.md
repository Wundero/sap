# Issue 153 mesh replicas and free-slot routing, step 2

- `ModelRequirements` now carries a `ModelPolicy` (`min_copies`, `max_copies`), defaulting
  to one fixed copy with `ReplicaCount::AllCapable` serialized as `"all"`. Because remote
  model execution is still step 3, colocated pipeline models aggregate to the largest
  minimum and smallest finite maximum (clamped to the minimum), and `Placement.nodes` now
  lists only active replica hosts rather than hardware-eligible fallback nodes.
- Placement keeps loaded replicas fixed across load and join changes, fills new replica
  slots preferring zones with no selected replica, and replaces only nodes that drain,
  leave, or stop fitting. `rebalance_for_local` defers unloading a lost-fit replica until
  every planned replacement has loaded it; the reconciler now performs one action per
  placement/state wake, loads before unloading, and `submit_desired` always notifies so
  deferred unloads wake when a peer finishes loading.
- Nodes advertise `free_slots` per model and `WorkKind` (`live`, `correction`, `recording`,
  `live_final`), matching #147's scheduling classes for later integration. Missing
  capacity entries count as zero when comparing candidates but do not remove older nodes
  from candidacy, keeping mixed-version gossip workable.
- Routing samples two suitable healthy assigned hosts deterministically from the request
  id, picks the one with more advertised free slots, and keeps the other candidates for
  retry. `CapacityTracker` enforces local per-model/per-kind slots with RAII leases;
  `route_and_try` and `SessionRouter::route_trying` retry `NodeFull` responses and return
  `AllNodesFull` when every candidate refuses. Live sessions stay pinned on the first
  accepted node and move only on drain, failure, or admission refusal.
- Server config adds `[cluster] zone` / `SAP_CLUSTER_ZONE` and `[cluster.model_copies]`
  keyed by `model@version` or model id, applying policies to the validated pipeline's
  desired models in `start_with_host`. Unknown model copy keys are rejected at startup.
- Deterministic simulations cover 100 nodes (all-capable placement across five zones plus
  300 routed sessions with per-node leases), full-node refusal/retry, replica spread and
  stability, drain/leave failover, live pinning, and fit-loss load-before-unload; the iroh
  local test also verifies replicated loading and free-slot advertisement over gossip.

Remaining for later steps: remote model execution and remote capacity admission (step 3),
any-gateway session forwarding, DNS/automatic join refinements (step 4), and wiring the
server's scheduling limits into `LocalUpdate::free_slots` (#147). No cloud or real
Fargate/EC2 validation was performed.
