import { defineConfig } from "drizzle-kit";

export default defineConfig({
  schema: "./src/lib/server/schema.ts",
  out: "./drizzle",
  dialect: "postgresql",
  dbCredentials: {
    url:
      process.env.TENANT_DATABASE_URL ??
      "postgres://tenant:tenant@localhost:55435/tenant",
  },
});
