CREATE TABLE model_versions (
    model_id text NOT NULL CHECK (model_id <> ''),
    version text NOT NULL CHECK (version <> ''),
    checksum text NOT NULL CHECK (char_length(checksum) = 64),
    manifest_toml text NOT NULL CHECK (manifest_toml <> ''),
    active boolean NOT NULL DEFAULT false,
    activated_at timestamptz NOT NULL DEFAULT now(),
    retired_at timestamptz,
    PRIMARY KEY (model_id, version)
);

CREATE UNIQUE INDEX model_versions_one_active
    ON model_versions (model_id)
    WHERE active;

CREATE INDEX model_versions_retired
    ON model_versions (retired_at)
    WHERE retired_at IS NOT NULL;
