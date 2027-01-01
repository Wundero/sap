import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const appRoot = join(import.meta.dir, "..", "..");
const srcRoot = join(appRoot, "src");

function walk(dir: string, extensionPattern = /\.(?:ts|tsx|js|mjs)$/): string[] {
  const files: string[] = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) {
      files.push(...walk(full, extensionPattern));
    } else if (extensionPattern.test(entry)) {
      files.push(full);
    }
  }
  return files;
}

const DIRECT_DB_FILES = new Set([
  "src/lib/server/db.ts",
  "src/lib/server/schema.ts",
  "src/lib/server/migrate.ts",
]);
const QUERY_FILES = new Set([
  "src/lib/server/db.ts",
  "src/lib/server/schema.ts",
  "src/lib/server/migrate.ts",
  "src/lib/server/teams.ts",
  "src/lib/server/signup.ts",
]);

describe("tenant panel public-API-only guard", () => {
  const files = walk(srcRoot);

  test("blocks admin clients, admin app code and sap database/store imports", () => {
    const forbiddenImports = [
      /from\s+["']@sam-audio\/admin-sdk["']/,
      /from\s+["']@sam-audio\/admin["']/,
      /from\s+["'][^"']*apps\/admin/,
      /from\s+["'][^"']*crates\//,
      /from\s+["'][^"']*sap-store/,
      /from\s+["'][^"']*sap_store/,
      /from\s+["'][^"']*\/admin\/src\//,
      /SAP_ADMIN_CREDENTIAL/,
      /ADMIN_DATABASE_URL/,
      /ADMIN_BETTER_AUTH_SECRET/,
      /@sam-audio\/admin-sdk/,
      /sap-admin-client/,
    ];
    for (const file of files) {
      const source = readFileSync(file, "utf8");
      for (const pattern of forbiddenImports) {
        expect(source, relative(appRoot, file)).not.toMatch(pattern);
      }
    }
  });

  test("limits direct database packages to the panel database seam and schema", () => {
    for (const file of files) {
      const rel = relative(appRoot, file).replaceAll("\\", "/");
      const source = readFileSync(file, "utf8");
      if (/from\s+["']postgres["']/.test(source)) {
        expect(DIRECT_DB_FILES.has(rel), `${rel} imports postgres directly`).toBe(
          true,
        );
      }
      if (/from\s+["']drizzle-orm(?:-pg-core|\/postgres-js)?["']/.test(source)) {
        expect(QUERY_FILES.has(rel), `${rel} imports drizzle-orm`).toBe(true);
      }
      if (/from\s+["'][^"']*\/(?:sap|admin)-store/.test(source)) {
        throw new Error(`${rel} imports another app's database code`);
      }
    }
  });

  test("uses only the published server SDK and shared UI package", () => {
    const pkg = JSON.parse(
      readFileSync(join(appRoot, "package.json"), "utf8"),
    ) as { dependencies?: Record<string, string> };
    const deps = Object.keys(pkg.dependencies ?? {});
    expect(deps).toContain("@sam-audio/server-sdk");
    expect(deps).toContain("@sam-audio/ui");
    expect(deps).not.toContain("@sam-audio/admin-sdk");
    expect(deps.some((name) => name.includes("admin"))).toBe(false);
    expect(deps).not.toContain("pg");
    const sdkImports = files.filter((file) =>
      readFileSync(file, "utf8").includes("@sam-audio/server-sdk"),
    );
    expect(sdkImports.length).toBeGreaterThan(0);
  });

  test("marks secret-bearing server modules as server-only", () => {
    for (const file of [
      "src/lib/server/auth.ts",
      "src/lib/server/crypto.ts",
      "src/lib/server/sap.ts",
      "src/lib/server/session.ts",
      "src/lib/server/teams.ts",
      "src/lib/server/signup.ts",
      "src/lib/server/panel-api.ts",
      "src/lib/server/reporting.ts",
    ]) {
      const source = readFileSync(join(appRoot, file), "utf8");
      expect(source, file).toContain('import "server-only"');
    }
  });
});
