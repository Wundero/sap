export interface TenantOidcConfig {
  providerId: "oidc";
  label: string;
  issuer: string;
  clientId: string;
  clientSecret?: string;
  discoveryUrl: string;
  scopes: string[];
}

export interface TenantEnv {
  baseUrl: string;
  databaseUrl: string;
  betterAuthSecret: string;
  encryptionKey: string;
  cookieSecure: boolean;
  sessionTtlSeconds: number;
  sapBaseUrl: string;
  oidc?: TenantOidcConfig;
  extraTrustedOrigins: string[];
}

function trimmed(value: string | undefined): string | undefined {
  const result = value?.trim();
  return result && result.length > 0 ? result : undefined;
}

function parseBool(value: string | undefined, fallback: boolean): boolean {
  const normalized = trimmed(value)?.toLowerCase();
  if (normalized === undefined) return fallback;
  if (["1", "true", "yes", "on"].includes(normalized)) return true;
  if (["0", "false", "no", "off"].includes(normalized)) return false;
  throw new Error(`Invalid boolean value "${value}"`);
}

function parsePositiveInt(
  name: string,
  value: string | undefined,
  fallback: number,
): number {
  const raw = trimmed(value);
  if (raw === undefined) return fallback;
  const parsed = Number(raw);
  if (!Number.isInteger(parsed) || parsed <= 0) {
    throw new Error(`${name} must be a positive integer`);
  }
  return parsed;
}

function stripTrailingSlash(value: string): string {
  return value.replace(/\/+$/, "");
}

function csvList(value: string | undefined): string[] {
  return (value ?? "")
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean);
}

export function readTenantEnv(
  source: NodeJS.ProcessEnv = process.env,
): TenantEnv {
  const baseUrl = stripTrailingSlash(
    trimmed(source.TENANT_BASE_URL) ?? "http://localhost:3002",
  );
  let parsedBaseUrl: URL;
  try {
    parsedBaseUrl = new URL(baseUrl);
  } catch {
    throw new Error(`TENANT_BASE_URL must be an absolute URL, got "${baseUrl}"`);
  }
  if (!["http:", "https:"].includes(parsedBaseUrl.protocol)) {
    throw new Error("TENANT_BASE_URL must use http or https");
  }

  const databaseUrl =
    trimmed(source.TENANT_DATABASE_URL) ??
    "postgres://tenant:tenant@localhost:55435/tenant";
  const betterAuthSecret = trimmed(source.TENANT_BETTER_AUTH_SECRET);
  if (!betterAuthSecret) {
    throw new Error("TENANT_BETTER_AUTH_SECRET is required");
  }
  if (betterAuthSecret.length < 32) {
    throw new Error(
      "TENANT_BETTER_AUTH_SECRET must be at least 32 characters",
    );
  }
  const encryptionKey = trimmed(source.TENANT_ENCRYPTION_KEY);
  if (!encryptionKey) {
    throw new Error("TENANT_ENCRYPTION_KEY is required");
  }
  if (encryptionKey.length < 32) {
    throw new Error("TENANT_ENCRYPTION_KEY must be at least 32 characters");
  }

  const cookieSecure = parseBool(
    source.TENANT_COOKIE_SECURE,
    parsedBaseUrl.protocol === "https:" || source.NODE_ENV === "production",
  );

  const oidcIssuer = trimmed(source.TENANT_OIDC_ISSUER);
  const oidcClientId = trimmed(source.TENANT_OIDC_CLIENT_ID);
  if (Boolean(oidcIssuer) !== Boolean(oidcClientId)) {
    throw new Error(
      "TENANT_OIDC_ISSUER and TENANT_OIDC_CLIENT_ID must be set together",
    );
  }
  const oidc: TenantOidcConfig | undefined =
    oidcIssuer && oidcClientId
      ? {
          providerId: "oidc",
          label: trimmed(source.TENANT_OIDC_LABEL) ?? "Company sign-in",
          issuer: stripTrailingSlash(oidcIssuer),
          clientId: oidcClientId,
          clientSecret: trimmed(source.TENANT_OIDC_CLIENT_SECRET),
          discoveryUrl:
            trimmed(source.TENANT_OIDC_DISCOVERY_URL) ??
            `${stripTrailingSlash(oidcIssuer)}/.well-known/openid-configuration`,
          scopes: csvList(
            source.TENANT_OIDC_SCOPES || "openid,profile,email",
          ),
        }
      : undefined;

  return {
    baseUrl,
    databaseUrl,
    betterAuthSecret,
    encryptionKey,
    cookieSecure,
    sessionTtlSeconds: parsePositiveInt(
      "TENANT_SESSION_TTL_SECONDS",
      source.TENANT_SESSION_TTL_SECONDS,
      28_800,
    ),
    sapBaseUrl: stripTrailingSlash(
      trimmed(source.SAP_BASE_URL) ?? "http://localhost:8080",
    ),
    oidc,
    extraTrustedOrigins: csvList(source.TENANT_TRUSTED_ORIGINS),
  };
}

export function providerOrigins(env: TenantEnv): string[] {
  const origins = new Set<string>();
  const add = (value: string | undefined) => {
    if (!value) return;
    try {
      origins.add(new URL(value).origin);
    } catch {
      // Configuration validation rejects malformed URLs where required.
    }
  };
  if (env.oidc) {
    add(env.oidc.issuer);
    add(env.oidc.discoveryUrl);
  }
  for (const origin of env.extraTrustedOrigins) add(origin);
  return [...origins];
}

export function configuredOidcProvider(
  env: TenantEnv,
): { providerId: "oidc"; label: string } | null {
  return env.oidc
    ? { providerId: env.oidc.providerId, label: env.oidc.label }
    : null;
}
