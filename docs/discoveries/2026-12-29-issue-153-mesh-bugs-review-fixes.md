# Issue 153 mesh bug fixes, review follow-up

- Workers now gate claiming on `WorkHandler::ready()`; `TranscriptionHandler` reports ready
  only when a configured managed pipeline runtime has a current snapshot with all required
  models loaded. Non-owner cluster nodes therefore leave `Transcribe` work pending with
  attempts untouched until placement loads the pipeline on them.
- Draining nodes never unload (and do not start new loads) in the reconciler, so a model
  load that finishes after drain begins stays loaded until the node leaves. Leaving the
  mesh in server shutdown is also bounded by the hard deadline with `timeout_at`.
- Mixed pipeline model sets advertised by healthy nodes are refused placement as a whole
  instead of merging foreign model keys that a node can never load.
- Live recording streams for `DraftMode::Client` also pass the cluster ownership guard
  because they can switch to server transcription later; all live recording, session, and
  conversation streams now refuse non-owner nodes consistently.

Remaining limitations are unchanged from step 1: no multi-copy routing, remote execution,
free-slot reporting, any-gateway forwarding, or DNS auto-join.
