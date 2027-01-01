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

test("generated policy and transcript schemas include expected languages and evidence", () => {
  expect(
    generatedZod.TranscribePolicySchema.safeParse({ expected_languages: ["en", "es"] }).success,
  ).toBe(true);
  expect(
    generatedZod.TranscribePolicySchema.safeParse({ expected_languages: [] }).success,
  ).toBe(false);
  expect(
    generatedZod.TranscriptSchema.safeParse({
      status: "final",
      language: "en",
      language_evidence: { allowed_mass: 0.4, fallback_used: false, low_score: true },
      utterances: [],
      model_provenance: [],
    }).success,
  ).toBe(true);
  expect(
    generatedZod.TranscriptSchema.safeParse({
      status: "final",
      language: "en",
      utterances: [],
      model_provenance: [],
    }).success,
  ).toBe(true);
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
test("alignment schema fields are generated", () => {
  expect(generatedZod.ModelPurposeSchema.safeParse("alignment").success).toBe(true);
  expect(
    generatedZod.TranscribePolicySchema.safeParse({ align_words: false }).success,
  ).toBe(true);
});

test("TranscriptSchema parses legacy and language-tagged transcripts", () => {
  const base = {
    status: "final",
    language: "en",
    model_provenance: [],
    utterances: [
      {
        id: "11111111-1111-4111-8111-111111111111",
        start_ms: 0,
        end_ms: 1000,
        text: "hello",
        speaker: null,
        words: [],
        agreement_score: null,
        confidence_score: null,
        flagged_for_review: false,
        flag_reasons: [],
        contested_spans: [],
      },
    ],
  };
  const legacy = generatedZod.TranscriptSchema.safeParse(base);
  expect(legacy.success).toBe(true);
  if (legacy.success) {
    expect(legacy.data.languages).toBeUndefined();
    expect(legacy.data.utterances[0]?.language).toBeUndefined();
  }
  const modern = generatedZod.TranscriptSchema.safeParse({
    ...base,
    languages: ["en", "fr"],
    utterances: [
      {
        ...base.utterances[0],
        language: "fr",
        language_confidence: 0.9,
        language_source: "inherited",
      },
    ],
  });
  expect(modern.success).toBe(true);
  if (modern.success) {
    expect(modern.data.languages).toEqual(["en", "fr"]);
    expect(modern.data.utterances[0]?.language_source).toBe("inherited");
  }
});

test("invented text removal schema fields are generated", () => {
  expect(generatedZod.FlagReasonSchema.safeParse("prompt_echo").success).toBe(true);
  expect(generatedZod.FlagReasonSchema.safeParse("subtitle_credit").success).toBe(true);
  expect(
    generatedZod.InventedTextRemovalsSchema.safeParse({
      prompt_echo: 1,
      subtitle_credit: 2,
    }).success,
  ).toBe(true);
});
