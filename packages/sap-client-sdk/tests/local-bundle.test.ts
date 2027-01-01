import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";

test("/local bundle and import guard stay within the checked budget", () => {
  const packageRoot = new URL("..", import.meta.url).pathname;
  const result = Bun.spawnSync(["bun", "scripts/check-local-bundle.mjs", "--check"], {
    cwd: packageRoot,
  });
  expect(result.stderr.toString()).toBe("");
  expect(result.exitCode).toBe(0);
  expect(result.stdout.toString()).toContain("/local bundle ok");
});

test("package exports /local and ships the tinyasr WebAssembly assets", () => {
  const packageRoot = new URL("..", import.meta.url);
  const pkg = JSON.parse(readFileSync(new URL("./package.json", packageRoot), "utf8")) as {
    exports: Record<string, unknown>;
    files?: string[];
    scripts?: Record<string, string>;
  };
  expect(pkg.exports["./local"]).toMatchObject({
    types: "./src/local-entry.ts",
    import: "./dist/local-entry.js",
  });
  expect(pkg.files).toContain("assets");
  expect(pkg.scripts?.["check:bundle"]).toBeDefined();
});
