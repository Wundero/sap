import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";

const appRoot = join(import.meta.dir, "..", "..");
const srcRoot = join(appRoot, "src");
const nextStaticRoot = join(appRoot, ".next", "static");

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

const SECRET_MARKERS = [
  "TENANT_ENCRYPTION_KEY",
  "TENANT_BETTER_AUTH_SECRET",
  "sapk" + "_",
  "Bearer" + " ",
  "credentialEncrypted",
  "credential_encrypted",
];

describe("tenant panel credential browser boundary", () => {
  test("client components do not import server modules or read credentials", () => {
    const files = walk(srcRoot);
    const clientFiles = files.filter((file) =>
      readFileSync(file, "utf8").includes('"use client"'),
    );
    expect(clientFiles.length).toBeGreaterThan(0);
    for (const file of clientFiles) {
      const source = readFileSync(file, "utf8");
      expect(source, relative(appRoot, file)).not.toMatch(
        /from\s+["'](?:@\/lib\/server\/|\.\.\/.*server)/,
      );
      expect(source, relative(appRoot, file)).not.toContain("process.env");
      expect(source, relative(appRoot, file)).not.toContain("Authorization");
      for (const marker of [
        "TENANT_ENCRYPTION_KEY",
        "TENANT_BETTER_AUTH_SECRET",
        "credentialEncrypted",
      ]) {
        expect(source, relative(appRoot, file)).not.toContain(marker);
      }
    }
  });

  test("client bundles contain no tenant credential markers", () => {
    let files: string[] = [];
    try {
      files = walk(nextStaticRoot, /\.(?:js|mjs|css)$/);
    } catch {
      // Runs after `next build` in CI; source checks above still run.
      files = [];
    }
    if (files.length === 0) return;
    for (const file of files) {
      const source = readFileSync(file, "utf8");
      for (const marker of SECRET_MARKERS) {
        expect(
          source,
          `${relative(appRoot, file)} contains ${marker}`,
        ).not.toContain(marker);
      }
    }
  });
});
