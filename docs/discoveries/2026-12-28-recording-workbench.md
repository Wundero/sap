# Recording Workbench implementation findings

## Browser SDK needs a CORS-enabled SAP origin

The workspace client SDK is browser-oriented, but `services/sap` currently emits no CORS
headers. A Next page on `http://localhost:3000` calling SAP on `http://localhost:8080`
therefore fails preflight (and model-proxy fetches) even though `/health` works. The demo
keeps the browser-direct SDK path by adding a stateless Caddy relay in
`apps/demo/docker-compose.yml` that forwards HTTP and WebSocket traffic and adds CORS
headers. `SAP_BASE_URL` remains the server-side URL; `SAP_BROWSER_URL` is the browser-side
URL. Remote deployments either need CORS at the SAP origin or an equivalent HTTPS relay.
SAP itself was not changed.

## Optional SDK runtimes are not directly bundle-safe in Next

The client SDK loads optional on-device runtimes through bundler-opaque dynamic imports.
Importing those packages with literal imports in the Next app worked for Cactus Whistle,
but Moonshine's published ESM imports `module` and `worker_threads` from a Node branch,
which fails the client build. The workbench therefore exposes Cactus Whistle only and
resolves its runtime through a literal import before passing it to the SDK loader. The
manifest and model files still come through SAP's model proxy and the SDK's checksum
verification is unchanged.

## Concurrent polling duplicated final events

List and detail endpoints can reconcile the same processing run at the same time. Both
originally read the run while it was still processing, both wrote `final_ready`, and the
timeline showed duplicate events. Reconciliation is now de-duplicated per run inside the
server process and re-reads the row after acquiring the slot. A database-backed test
asserts one `final_ready` event and one SAP read for concurrent calls.

## Native file input keeps its value when React state is cleared

Clearing only React state after starting an upload left the native file input's value in
place. Selecting the same file again then produced no change event, so the next Start
failed validation. The workbench keeps the selected file after submission, which fixes
the same-file case and makes repeated runs convenient.

## Verified and unverified

Verified with the demo Postgres: schema migrations, repositories, configuration
validation, policy conversion, cost/timing arithmetic, reconciliation mapping, stale-run
handling, and the Cactus runtime chunk loading in Chromium. Verified against a small
local HTTP mock of SAP: concurrent direct file uploads, server-created jobs, run
reconciliation to final transcripts, speaker directory/snippet upload, settings-driven
costs, and comparison. Live microphone streaming, reliable chunk upload, and real SAP
model/worker processing still need a real SAP deployment with models and credentials.
