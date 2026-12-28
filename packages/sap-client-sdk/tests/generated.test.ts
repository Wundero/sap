import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

import * as generatedZod from "../src/zod";

const snapshot = JSON.parse(
  readFileSync(
    fileURLToPath(new URL("../../sap-server-sdk/openapi/public.json", import.meta.url)),
    "utf8",
  ),
) as { components?: { schemas?: Record<string, unknown> } };

test("every public OpenAPI schema has a shipped Zod schema", () => {
  const names = Object.keys(snapshot.components?.schemas ?? {});
  expect(names.length).toBeGreaterThan(0);
  const schemas = generatedZod as Record<string, unknown>;
  for (const name of names) {
    expect(schemas[`${name}Schema`]).toBeDefined();
  }
});

test("generated Zod schemas enforce request shapes", () => {
  expect(generatedZod.CreateRecordingSchema.safeParse({ source: "upload", extra: true }).success).toBe(false);
  expect(
    generatedZod.CreateLiveTicketSchema.safeParse({
      resource_kind: "recording",
      resource_id: "11111111-1111-4111-8111-111111111111",
      operation: "stream",
      extra: true,
    }).success,
  ).toBe(false);
  expect(
    generatedZod.CreateLiveTicketSchema.safeParse({
      resource_kind: "conversation",
      resource_id: "11111111-1111-4111-8111-111111111111",
      operation: "events",
    }).success,
  ).toBe(false);
});

test("generated Zod source is up to date with the public spec", () => {
  const sdkRoot = fileURLToPath(new URL("..", import.meta.url));
  const result = Bun.spawnSync(
    [
      "bun",
      "../sap-server-sdk/scripts/generate-zod.mjs",
      "--input",
      "../sap-server-sdk/openapi/public.json",
      "--output",
      "src/zod.ts",
      "--check",
    ],
    { cwd: sdkRoot, stdout: "pipe", stderr: "pipe" },
  );
  expect(result.exitCode).toBe(0);
});

test("generated API types match the server SDK copy", () => {
  const sdkRoot = fileURLToPath(new URL("..", import.meta.url));
  const serverTypes = readFileSync(
    fileURLToPath(new URL("../../sap-server-sdk/src/api-types.ts", import.meta.url)),
    "utf8",
  );
  const clientTypes = readFileSync(`${sdkRoot}/src/api-types.ts`, "utf8");
  expect(clientTypes).toBe(serverTypes);
});
