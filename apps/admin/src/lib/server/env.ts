import { parseAllowedGroups } from "../access-policy";
import type { PanelRole } from "../roles";

export interface OidcProviderConfig {
  providerId: "oidc";
  label: string;
  issuer: string;
  clientId: string;
  clientSecret?: string;
  discoveryUrl?: string;
  scopes: string[];
  authorizationEndpoint?: string;
  tokenEndpoint?: string;
  userInfoEndpoint?: string;
  jwksEndpoint?: string;
}

export interface SamlProviderConfig {
  providerId: "saml";
  label: string;
  spEntityId: string;
  entryPoint?: string;
  metadataUrl?: string;
  metadataXml?: string;
  idpEntityId?: string;
  idpCert?: string;
  domain?: string;
}

export interface AdminEnv {
  baseUrl: string;
  databaseUrl: string;
  betterAuthSecret: string;
  cookieSecure: boolean;
  recentAuthSeconds: number;
  sessionTtlSeconds: number;
  requireMfa: boolean;
  mfaAmrValues: string[];
  mfaAcrValues: string[];
  mfaClaim?: string;
  groupClaim: string;
  groupRoles: Record<string, PanelRole>;
  oidc?: OidcProviderConfig;
  saml?: SamlProviderConfig;
  extraTrustedOrigins: string[];
  sapBaseUrl: string;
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

export function readAdminEnv(source: NodeJS.ProcessEnv = process.env): AdminEnv {
  const baseUrl = stripTrailingSlash(
    trimmed(source.ADMIN_BASE_URL) ?? "http://localhost:3001",
  );
  let parsedBaseUrl: URL;
  try {
    parsedBaseUrl = new URL(baseUrl);
  } catch {
    throw new Error(`ADMIN_BASE_URL must be an absolute URL, got "${baseUrl}"`);
  }
  if (!["http:", "https:"].includes(parsedBaseUrl.protocol)) {
    throw new Error("ADMIN_BASE_URL must use http or https");
  }

  const databaseUrl =
    trimmed(source.ADMIN_DATABASE_URL) ??
    "postgres://admin:admin@localhost:55434/admin";
  const betterAuthSecret = trimmed(source.ADMIN_BETTER_AUTH_SECRET);
  if (!betterAuthSecret) {
    throw new Error("ADMIN_BETTER_AUTH_SECRET is required");
  }
  if (betterAuthSecret.length < 32) {
    throw new Error("ADMIN_BETTER_AUTH_SECRET must be at least 32 characters");
  }

  const cookieSecure = parseBool(
    source.ADMIN_COOKIE_SECURE,
    parsedBaseUrl.protocol === "https:" || source.NODE_ENV === "production",
  );

  const oidcIssuer = trimmed(source.ADMIN_OIDC_ISSUER);
  const oidcClientId = trimmed(source.ADMIN_OIDC_CLIENT_ID);
  if (Boolean(oidcIssuer) !== Boolean(oidcClientId)) {
    throw new Error("ADMIN_OIDC_ISSUER and ADMIN_OIDC_CLIENT_ID must be set together");
  }
  const oidc: OidcProviderConfig | undefined =
    oidcIssuer && oidcClientId
      ? {
          providerId: "oidc",
          label: trimmed(source.ADMIN_OIDC_LABEL) ?? "Company sign-in (OIDC)",
          issuer: stripTrailingSlash(oidcIssuer),
          clientId: oidcClientId,
          clientSecret: trimmed(source.ADMIN_OIDC_CLIENT_SECRET),
          discoveryUrl: trimmed(source.ADMIN_OIDC_DISCOVERY_URL),
          scopes: csvList(source.ADMIN_OIDC_SCOPES || "openid,profile,email"),
          authorizationEndpoint: trimmed(source.ADMIN_OIDC_AUTHORIZATION_ENDPOINT),
          tokenEndpoint: trimmed(source.ADMIN_OIDC_TOKEN_ENDPOINT),
          userInfoEndpoint: trimmed(source.ADMIN_OIDC_USERINFO_ENDPOINT),
          jwksEndpoint: trimmed(source.ADMIN_OIDC_JWKS_URL),
        }
      : undefined;

  const samlMetadataUrl = trimmed(source.ADMIN_SAML_METADATA_URL);
  const samlMetadataXml = trimmed(source.ADMIN_SAML_METADATA_XML);
  const samlIdpEntityId = trimmed(source.ADMIN_SAML_IDP_ENTITY_ID);
  const samlIdpCert = trimmed(source.ADMIN_SAML_IDP_CERT);
  const samlEnabled =
    Boolean(samlMetadataUrl) ||
    Boolean(samlMetadataXml) ||
    Boolean(samlIdpEntityId && samlIdpCert);
  const saml: SamlProviderConfig | undefined = samlEnabled
    ? {
        providerId: "saml",
        label: trimmed(source.ADMIN_SAML_LABEL) ?? "Company sign-in (SAML)",
        spEntityId:
          trimmed(source.ADMIN_SAML_SP_ENTITY_ID) ?? `${baseUrl}/saml/metadata`,
        entryPoint: trimmed(source.ADMIN_SAML_ENTRY_POINT),
        metadataUrl: samlMetadataUrl,
        metadataXml: samlMetadataXml,
        idpEntityId: samlIdpEntityId,
        idpCert: samlIdpCert,
        domain: trimmed(source.ADMIN_SAML_DOMAIN),
      }
    : undefined;

  const extraTrustedOrigins = csvList(source.ADMIN_TRUSTED_IDP_ORIGINS);
  const sapBaseUrl = stripTrailingSlash(
    trimmed(source.SAP_BASE_URL) ?? "http://localhost:8080",
  );

  return {
    baseUrl,
    databaseUrl,
    betterAuthSecret,
    cookieSecure,
    recentAuthSeconds: parsePositiveInt(
      "ADMIN_RECENT_AUTH_SECONDS",
      source.ADMIN_RECENT_AUTH_SECONDS,
      300,
    ),
    sessionTtlSeconds: parsePositiveInt(
      "ADMIN_SESSION_TTL_SECONDS",
      source.ADMIN_SESSION_TTL_SECONDS,
      28_800,
    ),
    requireMfa: parseBool(source.ADMIN_REQUIRE_MFA, false),
    mfaAmrValues: csvList(
      source.ADMIN_MFA_AMR_VALUES || "mfa,otp,hwk,sms,totp",
    ),
    mfaAcrValues: csvList(source.ADMIN_MFA_ACR_VALUES),
    mfaClaim: trimmed(source.ADMIN_MFA_CLAIM),
    groupClaim: trimmed(source.ADMIN_GROUP_CLAIM) ?? "groups",
    groupRoles: parseAllowedGroups(source.ADMIN_ALLOWED_GROUPS),
    oidc,
    saml,
    extraTrustedOrigins,
    sapBaseUrl,
  };
}

export function providerOrigins(env: AdminEnv): string[] {
  const origins = new Set<string>();
  const add = (value: string | undefined) => {
    if (!value) return;
    try {
      origins.add(new URL(value).origin);
    } catch {
      // Configuration validation rejects malformed URLs where they are required.
    }
  };
  if (env.oidc) {
    add(env.oidc.issuer);
    add(env.oidc.discoveryUrl);
    add(env.oidc.authorizationEndpoint);
    add(env.oidc.tokenEndpoint);
    add(env.oidc.userInfoEndpoint);
    add(env.oidc.jwksEndpoint);
  }
  if (env.saml) {
    add(env.saml.entryPoint);
    add(env.saml.metadataUrl);
  }
  for (const origin of env.extraTrustedOrigins) add(origin);
  return [...origins];
}

export function configuredProviderLabels(env: AdminEnv): Array<{
  providerId: "oidc" | "saml";
  label: string;
}> {
  const providers: Array<{ providerId: "oidc" | "saml"; label: string }> = [];
  if (env.oidc) providers.push({ providerId: "oidc", label: env.oidc.label });
  if (env.saml) providers.push({ providerId: "saml", label: env.saml.label });
  return providers;
}
