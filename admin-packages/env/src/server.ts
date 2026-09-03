import { z } from "zod";
import { existsSync, readFileSync } from "node:fs";

function resolveSecret(): string | undefined {
  if (process.env.BETTER_AUTH_SECRET) return process.env.BETTER_AUTH_SECRET;
  const file = process.env.BETTER_AUTH_SECRET_FILE;
  if (file && existsSync(file)) return readFileSync(file, "utf8").trim();
  return undefined;
}

const serverSchema = z.object({
  NODE_ENV: z
    .enum(["development", "test", "production"])
    .default("development"),
  DATABASE_URL: z.string().min(1),
  BETTER_AUTH_SECRET: z.string().min(16),
  BETTER_AUTH_URL: z.string().min(1).default("http://localhost:3001"),
  CORS_ORIGIN: z.string().min(1).default("http://localhost:3001"),
});

const secret = resolveSecret();
const baseEnv = secret
  ? { ...process.env, BETTER_AUTH_SECRET: secret }
  : process.env;

const skipValidation = process.env.SKIP_ENV_VALIDATION === "1";

// Build-time only: `SKIP_ENV_VALIDATION=1` is set by the Dockerfile builder so
// `next build` can run without real credentials. These placeholders are never
// used at runtime (the runner stage does not set SKIP_ENV_VALIDATION).
const buildDefaults = {
  DATABASE_URL: "postgresql://build:build@localhost/build",
  BETTER_AUTH_SECRET: "build-only-secret-not-used-at-runtime",
};

const input = skipValidation ? { ...baseEnv, ...buildDefaults } : baseEnv;
const parsed = serverSchema.safeParse(input);

if (!parsed.success) {
  console.error(
    "❌ Invalid server environment variables:",
    parsed.error.flatten().fieldErrors,
  );
  throw new Error("Invalid server environment variables");
}

export const env = parsed.data;

export type ServerEnv = typeof env;
