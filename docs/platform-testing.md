# Unified platform test containers

Start the Postgres and SeaweedFS S3-compatible services used by the new platform:

```bash
docker compose -f docker/platform-compose.yml up -d
```

This exposes Postgres on `5432` and S3 on `8333`, with bucket `my-bucket` and credentials
`admin` / `secret`.

Run the database-backed tests against it:

```bash
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap \
  cargo test -p sap-store
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap \
  cargo test -p sap-worker
TEST_DATABASE_URL=postgres://sap:sap@localhost:5432/sap \
  cargo test -p sap-server
```

Run the S3 store test against SeaweedFS, covering a small object and a multipart upload:

```bash
TEST_S3_ENDPOINT=http://localhost:8333 REQUIRE_S3_TESTS=1 \
  cargo test -p sap-audio-store --features s3 --test s3_integration
```

`TEST_S3_BUCKET`, `TEST_S3_REGION`, `TEST_S3_ACCESS_KEY`, and `TEST_S3_SECRET_KEY` override
the defaults (`my-bucket`, `us-east-1`, `admin`, `secret`). The test skips when
`TEST_S3_ENDPOINT` is unset unless `REQUIRE_S3_TESTS=1` makes it fail. SeaweedFS is pinned
to `4.59` in the compose file.
