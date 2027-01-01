export const APP_SCOPES = [
  "audio:write",
  "jobs:read",
  "live:use",
  "snippets:write",
  "tts:use",
  "conversation:use",
  "webhooks:manage",
  "metrics:read",
  "grants:manage",
  "compliance:override",
  "privacy:manage",
] as const;

export const OAUTH_CLIENT_TYPES = [
  "secret",
  "private_key_jwt",
  "workload",
  "aws_role",
] as const;

export type OAuthClientType = (typeof OAUTH_CLIENT_TYPES)[number];

export const OAUTH_ALGORITHMS = [
  "RS256",
  "RS384",
  "RS512",
  "ES256",
  "ES384",
  "PS256",
  "PS384",
  "PS512",
  "EdDSA",
] as const;

export const CONTACT_PURPOSES = ["billing", "security", "general"] as const;

export const REPORT_GROUPS = [
  "time",
  "app",
  "user",
  "recording",
  "resource_type",
] as const;

export const REPORT_STEPS = ["hour", "day", "month"] as const;
