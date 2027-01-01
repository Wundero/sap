import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const adminRoot = join(import.meta.dir, "..", "..");
const srcRoot = join(adminRoot, "src");
const nextStaticRoot = join(adminRoot, ".next", "static");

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

const CREDENTIAL_MARKERS = [
  "SAP_ADMIN_CREDENTIAL_",
  "SAP_ADMIN_CREDENTIAL",
  "ADMIN_BETTER_AUTH_SECRET",
  "sapk" + "_",
  "Bearer" + " ",
];

describe("admin credential browser boundary", () => {
  test("client components do not import server modules or read credentials", () => {
    const files = walk(srcRoot);
    const clientFiles = files.filter((file) =>
      readFileSync(file, "utf8").includes('"use client"'),
    );
    expect(clientFiles.length).toBeGreaterThan(0);
    for (const file of clientFiles) {
      const source = readFileSync(file, "utf8");
      expect(source, relative(adminRoot, file)).not.toMatch(
        /from\s+["'](?:@\/lib\/server\/|\.\.\/.*server)/,
      );
      expect(source, relative(adminRoot, file)).not.toContain("process.env");
      for (const marker of ["SAP_ADMIN_CREDENTIAL", "ADMIN_BETTER_AUTH_SECRET"]) {
        expect(source, relative(adminRoot, file)).not.toContain(marker);
      }
      expect(source, relative(adminRoot, file)).not.toContain("Authorization");
    }
  });

  test("server credential modules are marked server-only", () => {
    for (const file of [
      "src/lib/server/auth.ts",
      "src/lib/server/credentials.ts",
      "src/lib/server/admin-client-core.ts",
      "src/lib/server/admin-client.ts",
      "src/lib/server/page-session.ts",
      "src/lib/server/reporting.ts",
      "src/lib/server/session.ts",
    ]) {
      const source = readFileSync(join(adminRoot, file), "utf8");
      expect(source, file).toContain('import "server-only"');
    }
  });

  test("client bundles contain no admin credential markers", () => {
    let files: string[] = [];
    try {
      files = walk(nextStaticRoot, /\.(?:js|mjs|css)$/);
    } catch {
      // The check runs after `next build` in CI; source checks above still run.
      files = [];
    }
    if (files.length === 0) return;
    for (const file of files) {
      const source = readFileSync(file, "utf8");
      for (const marker of CREDENTIAL_MARKERS) {
        expect(source, `${relative(adminRoot, file)} contains ${marker}`).not.toContain(
          marker,
        );
      }
    }
  });
});
