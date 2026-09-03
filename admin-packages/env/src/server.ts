import { z } from "zod";

const serverSchema = z.object({
  NODE_ENV: z
    .enum(["development", "test", "production"])
    .default("development"),
  DATABASE_URL: z
    .string()
    .min(1)
    .default("postgresql://postgres:password@localhost:5432/postgres"),
  BETTER_AUTH_SECRET: z.string().min(1).default("dev-secret"),
  BETTER_AUTH_URL: z.string().min(1).default("http://localhost:3001"),
  CORS_ORIGIN: z.string().min(1).default("http://localhost:3001"),
});

const skipValidation = process.env.SKIP_ENV_VALIDATION === "1";

const parsed = serverSchema.safeParse(process.env);

if (!parsed.success) {
  if (skipValidation) {
    console.warn(
      "⚠️ Skipping server env validation (SKIP_ENV_VALIDATION=1). Using defaults for missing/invalid vars.",
    );
  } else {
    console.error(
      "❌ Invalid server environment variables:",
      parsed.error.flatten().fieldErrors,
    );
    throw new Error("Invalid server environment variables");
  }
}

export const env = parsed.success ? parsed.data : serverSchema.parse({});

export type ServerEnv = typeof env;
