# Issue 153 mesh bug fixes, step 1

- Pipeline models must be treated as one placement unit until remote model execution
  exists: sessions and server-draft recordings need every pipeline model on one node.
  `compute_placement` now filters by aggregate host/GPU requirements and assigns one
  primary node for all requested models; if the whole pipeline does not fit, every model
  is left unplaced rather than partially placed.
- Placement no longer sorts by advertised load. It prefers a healthy node already holding
  models from the pipeline, then the lowest node id, so load changes and joining nodes do
  not move or unload models. This replaces the previous join-time load balancing.
- A draining node keeps its models loaded: `submit_desired` pins the desired set to the
  current loaded set while the local advertisement is draining. The server advertises
  draining before waiting for shutdown tasks and only sends Leave after those tasks
  finish or the hard deadline aborts them.
- Session ownership routing now also guards all live recording streams (including
  client-draft streams that may later switch to server transcription) and conversation
  streams, matching session streams. A client that lands on a non-owning node still
  receives an unavailable response: forwarding a client to the owner needs the later
  gateway/remote-execution work and is intentionally not implemented here.
- Worker job claiming is gated on managed pipeline readiness, so a node without the
  loaded pipeline does not claim recording jobs or consume attempts on them. Placement
  uses the healthy pipeline set and ignores nodes advertising no pipeline, so a draining
  old-version peer cannot cause its models to be assigned to a healthy new-version node.

Remaining limitations for later steps: multi-copy placement and free-slot routing,
remote model execution, any-gateway session reachability, and DNS auto-join.
