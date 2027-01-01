import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { generateDevCredentials } from "../dev-fixtures";

const args = process.argv.slice(2);
const outFlag = args.indexOf("--out");
const outDir = resolve(
  outFlag >= 0 ? (args[outFlag + 1] ?? "") : ".generated",
);
if (outFlag >= 0 && !args[outFlag + 1]) {
  console.error("Usage: bun run scripts/generate-dev-fixtures.ts [--out <dir>]");
  process.exit(2);
}

mkdirSync(outDir, { recursive: true });
const { privateKey, certificate } = generateDevCredentials();
const keyPath = join(outDir, "dev-test-idp.key");
const certPath = join(outDir, "dev-test-idp.crt");
writeFileSync(keyPath, privateKey, { mode: 0o600 });
writeFileSync(certPath, certificate);
console.log(`Wrote ephemeral test IdP credentials to ${outDir}`);
console.log("Test-only files; do not commit them.");
