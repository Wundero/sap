-- AWS IAM role workload clients: exact role ARN mapped to an app, no stored secrets.
ALTER TABLE oauth_clients ADD COLUMN aws_role_arn text;

ALTER TABLE oauth_clients DROP CONSTRAINT oauth_clients_client_type_check;
ALTER TABLE oauth_clients ADD CONSTRAINT oauth_clients_client_type_check
    CHECK (client_type IN ('secret', 'private_key_jwt', 'workload', 'aws_role'));

ALTER TABLE oauth_clients DROP CONSTRAINT oauth_clients_check;
ALTER TABLE oauth_clients ADD CONSTRAINT oauth_clients_algorithms_check
    CHECK (client_type IN ('secret', 'aws_role') OR cardinality(allowed_algorithms) > 0);

ALTER TABLE oauth_clients ADD CONSTRAINT oauth_clients_aws_role_check
    CHECK (
        client_type <> 'aws_role'
        OR (
            aws_role_arn IS NOT NULL
            AND cardinality(allowed_algorithms) = 0
            AND jwks_url IS NULL
            AND workload_issuer IS NULL
            AND workload_audience IS NULL
            AND cardinality(workload_subject_patterns) = 0
        )
    );

ALTER TABLE oauth_clients ADD CONSTRAINT oauth_clients_non_aws_role_check
    CHECK (client_type = 'aws_role' OR aws_role_arn IS NULL);

CREATE UNIQUE INDEX oauth_clients_active_aws_role
    ON oauth_clients (aws_role_arn)
    WHERE client_type = 'aws_role' AND revoked_at IS NULL;
