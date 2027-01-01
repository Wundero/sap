import { defineConfig } from "drizzle-kit";

export default defineConfig({
  schema: "./src/lib/server/schema.ts",
  out: "./drizzle",
  dialect: "postgresql",
  dbCredentials: {
    url:
      process.env.ADMIN_DATABASE_URL ??
      "postgres://admin:admin@localhost:55434/admin",
  },
});
