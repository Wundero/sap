import "server-only";

import {
  sso,
  deriveSAMLIdentityProviderEntityID,
  type OIDCConfig,
  type SAMLConfig,
} from "@better-auth/sso";
import { betterAuth } from "better-auth";
import { drizzleAdapter } from "better-auth/adapters/drizzle";
import {
  extractGroups,
  hasSecondFactor,
  type MfaPolicy,
} from "../access-policy";
import {
  authorizeSignIn,
  findLinkableUserId,
  linkPanelMemberUser,
} from "./access";
import { getDb, schema } from "./db";
import {
  providerOrigins,
  readAdminEnv,
  type AdminEnv,
  type SamlProviderConfig,
} from "./env";

let authPromise: Promise<AdminAuth> | null = null;

async function loadSamlMetadata(saml: SamlProviderConfig): Promise<string | undefined> {
  if (saml.metadataXml) return saml.metadataXml;
  if (!saml.metadataUrl) return undefined;
  const url = new URL(saml.metadataUrl);
  if (!["http:", "https:"].includes(url.protocol)) {
    throw new Error("ADMIN_SAML_METADATA_URL must use http or https");
  }
  const response = await fetch(url, {
    headers: { Accept: "application/samlmetadata+xml, application/xml, text/xml" },
    signal: AbortSignal.timeout(5000),
  });
  if (!response.ok) {
    throw new Error(`SAML metadata request failed with HTTP ${response.status}`);
  }
  const text = await response.text();
  if (text.length > 128 * 1024) {
    throw new Error("SAML metadata exceeds 128 KiB");
  }
  return text;
}

function providerDomain(value: string | undefined, fallback: string): string {
  if (value) return value;
  try {
    return new URL(fallback).hostname || "localhost";
  } catch {
    return "localhost";
  }
}

function disabledPaths(): string[] {
  return [
    "/sign-up/email",
    "/sign-in/email",
    "/sign-in/username",
    "/sign-in/magic-link",
    "/request-password-reset",
    "/send-verification-email",
    "/forget-password",
    "/reset-password",
    "/change-password",
    "/change-email",
    "/sso/register",
    "/sso/update-provider",
    "/sso/delete-provider",
    "/sso/request-domain-verification",
    "/sso/verify-domain",
  ];
}

export function buildMfaPolicy(env: AdminEnv): MfaPolicy {
  return {
    amrValues: env.mfaAmrValues,
    acrValues: env.mfaAcrValues,
    claim: env.mfaClaim,
  };
}

async function createAuthImpl() {
  const env = readAdminEnv();
  const db = getDb();
  const mfaPolicy = buildMfaPolicy(env);

  const defaultSSO: Array<{
    providerId: string;
    domain: string;
    oidcConfig?: OIDCConfig;
    samlConfig?: SAMLConfig;
  }> = [];
  const providerIssuers: Record<string, string> = {};

  if (env.oidc) {
    const oidc = env.oidc;
    const oidcConfig: OIDCConfig = {
      issuer: oidc.issuer,
      clientId: oidc.clientId,
      clientSecret: oidc.clientSecret,
      pkce: true,
      discoveryEndpoint:
        oidc.discoveryUrl ??
        `${oidc.issuer}/.well-known/openid-configuration`,
      authorizationEndpoint: oidc.authorizationEndpoint,
      tokenEndpoint: oidc.tokenEndpoint,
      userInfoEndpoint: oidc.userInfoEndpoint,
      jwksEndpoint: oidc.jwksEndpoint,
      scopes: oidc.scopes,
      overrideUserInfo: true,
      mapping: {
        email: "email",
        emailVerified: "email_verified",
        name: "name",
        image: "picture",
      },
    };
    defaultSSO.push({
      providerId: oidc.providerId,
      domain: providerDomain(undefined, oidc.issuer),
      oidcConfig,
    });
    providerIssuers[oidc.providerId] = oidc.issuer;
  }

  if (env.saml) {
    const saml = env.saml;
    const metadata = await loadSamlMetadata(saml);
    if (!metadata && (!saml.idpEntityId || !saml.idpCert)) {
      throw new Error(
        "SAML requires ADMIN_SAML_METADATA_URL, ADMIN_SAML_METADATA_XML, or both ADMIN_SAML_IDP_ENTITY_ID and ADMIN_SAML_IDP_CERT",
      );
    }
    if (!metadata && !saml.entryPoint) {
      throw new Error(
        "ADMIN_SAML_ENTRY_POINT is required for manual SAML configuration",
      );
    }
    const extraFields: Record<string, string> = {
      [env.groupClaim]: env.groupClaim,
      mfa: "mfa",
      amr: "amr",
      acr: "acr",
    };
    if (env.mfaClaim) extraFields[env.mfaClaim] = env.mfaClaim;
    const samlConfig: SAMLConfig = {
      issuer: saml.spEntityId,
      entryPoint: saml.entryPoint ?? "https://metadata-provided.invalid/sso",
      cert: metadata ? undefined : saml.idpCert,
      idpMetadata: metadata
        ? { metadata }
        : {
            entityID: saml.idpEntityId ?? "",
            cert: saml.idpCert,
          },
      wantAssertionsSigned: true,
      authnRequestsSigned: false,
      mapping: {
        email: "email",
        name: "displayName",
        extraFields,
      },
    };
    let idpEntityId = env.saml.idpEntityId ?? "";
    try {
      idpEntityId = deriveSAMLIdentityProviderEntityID(samlConfig);
    } catch {
      // Keep the configured entity ID when metadata parsing is deferred to auth time.
    }
    providerIssuers[saml.providerId] = idpEntityId;
    defaultSSO.push({
      providerId: saml.providerId,
      domain: providerDomain(saml.domain, saml.entryPoint ?? env.baseUrl),
      samlConfig,
    });
  }

  const trustedOrigins = [
    ...new Set([env.baseUrl, ...providerOrigins(env)]),
  ];

  const auth = betterAuth({
    appName: "SAP Admin",
    baseURL: env.baseUrl,
    basePath: "/api/auth",
    secret: env.betterAuthSecret,
    trustedOrigins,
    database: drizzleAdapter(db, {
      provider: "pg",
      schema,
      transaction: true,
    }),
    emailAndPassword: {
      enabled: false,
    },
    session: {
      expiresIn: env.sessionTtlSeconds,
      updateAge: 900,
      freshAge: env.recentAuthSeconds,
      cookieCache: { enabled: false },
    },
    rateLimit: {
      enabled: true,
      storage: "database",
      window: 60,
      max: 100,
      customRules: {
        "/sign-in/sso": { window: 60, max: 10 },
        "/sso/callback/*": { window: 60, max: 20 },
        "/sso/saml2/sp/acs/*": { window: 60, max: 20 },
      },
    },
    advanced: {
      useSecureCookies: env.cookieSecure,
      defaultCookieAttributes: {
        httpOnly: true,
        sameSite: "lax",
        secure: env.cookieSecure,
        path: "/",
      },
      disableCSRFCheck: false,
      disableOriginCheck: false,
    },
    disabledPaths: disabledPaths(),
    telemetry: { enabled: false },
    databaseHooks: {
      account: {
        create: {
          after: async (account) => {
            const issuer = providerIssuers[account.providerId];
            if (!issuer) return;
            await linkPanelMemberUser(
              getDb(),
              issuer,
              account.accountId,
              account.userId,
            );
          },
        },
      },
    },
    plugins: [
      sso({
        defaultSSO,
        providersLimit: 0,
        disableImplicitSignUp: false,
        saml: {
          enableInResponseToValidation: true,
          allowIdpInitiated: false,
          clockSkew: 60_000,
          requireTimestamps: true,
          algorithms: { onDeprecated: "reject" },
        },
        resolveUser: async (input) => {
          const claims =
            input.protocol === "oidc"
              ? input.verifiedIdTokenClaims
              : input.providerAttributes;
          const emailVerified =
            input.protocol === "saml"
              ? true
              : input.providerUser.emailVerified === true;
          const groups = extractGroups(
            claims as Record<string, unknown>,
            env.groupClaim,
          );
          const mfa = hasSecondFactor(
            claims as Record<string, unknown>,
            mfaPolicy,
          );
          const decision = await authorizeSignIn(getDb(), {
            issuer: input.accountKey.issuer,
            subject: input.accountKey.accountId,
            email: input.providerUser.email,
            emailVerified,
            groups,
            mfa,
            requireMfa: env.requireMfa,
            groupRoles: env.groupRoles,
          });
          if (!decision.allowed) {
            return {
              action: "reject",
              code: decision.code,
              message:
                decision.code === "mfa_required"
                  ? "A multi-factor sign-in is required for this panel"
                  : decision.code === "access_revoked"
                    ? "Access to this panel has been removed"
                    : "This account is not authorized for the admin panel",
            };
          }
          if (emailVerified) {
            const linkUserId = await findLinkableUserId(
              getDb(),
              input.providerUser.email,
            );
            if (linkUserId) {
              return { action: "link", userId: linkUserId, profile: "update" };
            }
          }
          return { action: "continue" };
        },
      }),
    ],
  });
  return auth;
}

export type AdminAuth = Awaited<ReturnType<typeof createAuthImpl>>;

async function createAuth(): Promise<AdminAuth> {
  return createAuthImpl();
}

export function getAuth(): Promise<AdminAuth> {
  authPromise ??= createAuth();
  return authPromise;
}

export async function resetAuthForTests(): Promise<void> {
  authPromise = null;
}
