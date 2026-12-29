import { describe, expect, test } from "bun:test";
import { buildPolicy, validateRunConfig, type RunConfig } from "./domain";

const base: RunConfig = {
  mode: "live",
  draftSource: "server",
  speakerIds: [],
};

describe("validateRunConfig", () => {
  test("accepts a server-drafted live run with no optional settings", () => {
    const result = validateRunConfig(base, []);
    expect(result).toEqual({ ok: true, value: base });
  });

  test("rejects local drafts on async modes", () => {
    const result = validateRunConfig(
      {
        ...base,
        mode: "file-upload",
        draftSource: "local",
        localModelId: "moonshine-tiny",
      },
      [],
    );
    expect(result.ok).toBe(false);
    if (!result.ok) expect(result.errors.draftSource).toContain("live");
  });

  test("requires a draft source for live and no draft source for async", () => {
    expect(validateRunConfig({ ...base, draftSource: "none" }, []).ok).toBe(
      false,
    );
    expect(
      validateRunConfig({ ...base, mode: "live", draftSource: "none" }, []).ok,
    ).toBe(false);
    expect(
      validateRunConfig(
        { ...base, mode: "record-upload", draftSource: "none" },
        [],
      ).ok,
    ).toBe(true);
  });

  test("requires a model id for local drafts", () => {
    const result = validateRunConfig({ ...base, draftSource: "local" }, []);
    expect(result.ok).toBe(false);
    if (!result.ok) expect(result.errors.localModelId).toBeDefined();
  });

  test("rejects unknown speakers and inverted bounds", () => {
    const result = validateRunConfig(
      { ...base, speakerIds: ["missing"], minSpeakers: 4, maxSpeakers: 2 },
      ["known"],
    );
    expect(result.ok).toBe(false);
    if (!result.ok) {
      expect(result.errors.speakerIds).toBeDefined();
      expect(result.errors.maxSpeakers).toBeDefined();
    }
  });

  test("trims text and drops blank optional values", () => {
    const result = validateRunConfig(
      {
        ...base,
        language: " en ",
        speakerIds: ["known"],
        speakerMatchThreshold: 0.7,
      },
      ["known"],
    );
    expect(result.ok).toBe(true);
    if (result.ok) {
      expect(result.value.language).toBe("en");
      expect(result.value.speakerMatchThreshold).toBe(0.7);
    }
  });
});

describe("buildPolicy", () => {
  test("omits unspecified fields", () => {
    expect(buildPolicy(base)).toEqual({});
  });

  test("maps language, speaker bounds, selected speakers and threshold", () => {
    expect(
      buildPolicy({
        mode: "live",
        draftSource: "server",
        language: "en",
        minSpeakers: 1,
        maxSpeakers: 3,
        speakerIds: ["s1", "s2"],
        speakerMatchThreshold: 0.65,
      }),
    ).toEqual({
      language: "en",
      min_speakers: 1,
      max_speakers: 3,
      speaker_ids: ["s1", "s2"],
      speaker_match_threshold: 0.65,
    });
  });

  test("does not send a threshold without selected speakers", () => {
    expect(buildPolicy({ ...base, speakerMatchThreshold: 0.5 })).toEqual({});
  });
});
