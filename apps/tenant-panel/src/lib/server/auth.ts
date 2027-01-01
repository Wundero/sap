import "server-only";

import { randomBytes } from "node:crypto";
import { betterAuth, type BetterAuthPlugin } from "better-auth";
import { drizzleAdapter } from "better-auth/adapters/drizzle";
import { genericOAuth, magicLink } from "better-auth/plugins";
import { panelConfig } from "../../config/panel";
import { getDb, schema } from "./db";
import { providerOrigins, readTenantEnv, type TenantEnv } from "./env";
import { sendSignInLinkForEmail } from "./teams";

let authPromise: Promise<TenantAuth> | null = null;

function disabledPaths(): string[] {
  return [
    "/sign-up/email",
    "/sign-in/email",
    "/sign-in/username",
    "/request-password-reset",
    "/send-verification-email",
    "/forget-password",
    "/reset-password",
    "/change-password",
    "/change-email",
  ];
}

export function buildPlugins(env: TenantEnv): BetterAuthPlugin[] {
  const plugins: BetterAuthPlugin[] = [
    magicLink({
      expiresIn: 600,
      storeToken: "hashed",
      disableSignUp: false,
      generateToken: async () => `ml_${randomBytes(32).toString("hex")}`,
      sendMagicLink: async ({ email, token }) => {
        // No-op for unknown addresses keeps the sign-in endpoint uniform.
        await sendSignInLinkForEmail(email, token, { env: process.env });
      },
    }),
  ];
  if (env.oidc) {
    const oidc = env.oidc;
    plugins.push(
      genericOAuth({
        config: [
          {
            providerId: oidc.providerId,
            name: oidc.label,
            discoveryUrl: oidc.discoveryUrl,
            clientId: oidc.clientId,
            clientSecret: oidc.clientSecret,
            scopes: oidc.scopes,
            pkce: true,
            requireIdTokenVerification: true,
          },
        ],
      }),
    );
  }
  return plugins;
}

async function createAuthImpl() {
  const env = readTenantEnv();
  const db = getDb();
  const trustedOrigins = [...new Set([env.baseUrl, ...providerOrigins(env)])];

  return betterAuth({
    appName: panelConfig.name,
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
      cookieCache: { enabled: false },
    },
    rateLimit: {
      enabled: true,
      storage: "database",
      window: 60,
      max: 100,
      customRules: {
        "/sign-in/magic-link": { window: 60, max: 5 },
        "/magic-link/verify": { window: 60, max: 10 },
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
    plugins: buildPlugins(env),
  });
}

export type TenantAuth = Awaited<ReturnType<typeof createAuthImpl>>;

export function getAuth(): Promise<TenantAuth> {
  authPromise ??= createAuthImpl();
  return authPromise;
}

export async function resetAuthForTests(): Promise<void> {
  authPromise = null;
}
