#!/usr/bin/env bun
/**
 * Generate the client SDK model catalog from config/on-device-models.json,
 * config/tts-models.json, and config/tinyasr-models.json. Use --check in
 * tests/CI to detect drift.
 */
import { readFile, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const scriptRoot = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = resolve(scriptRoot, "..", "..");
const check = process.argv.includes("--check");
const outputPath = resolve(scriptRoot, "src/model-catalog.generated.ts");

const SHA256 = /^[0-9a-f]{64}$/;
const SAFE_NAME = /^[A-Za-z0-9._+-]{1,128}$/;
const SAFE_LICENSE = new Set(["Apache-2.0", "MIT"]);
const FORBIDDEN_HOSTS = ["raw.githubusercontent.com", "cdn.jsdelivr.net"];
const HUGGING_FACE_COMMIT = /^\/[^/]+\/[^/]+\/resolve\/([0-9a-f]{40})\//;

function fail(message) {
  throw new Error(message);
}

function nonEmptyString(value, label) {
  if (typeof value !== "string" || value.trim().length === 0) {
    fail(`${label} must be a non-empty string`);
  }
  return value;
}

function safeName(value, label) {
  if (typeof value !== "string" || !SAFE_NAME.test(value) || value === "." || value === "..") {
    fail(`${label} must be a single safe file name, got ${JSON.stringify(value)}`);
  }
  return value;
}

function safeAssetName(value, label) {
  const raw = nonEmptyString(value, label);
  if (raw.startsWith("/") || raw.includes("\\")) {
    fail(`${label} must be a relative asset path, got ${JSON.stringify(raw)}`);
  }
  for (const segment of raw.split("/")) {
    if (!SAFE_NAME.test(segment) || segment === "." || segment === "..") {
      fail(`${label} must use safe path segments, got ${JSON.stringify(raw)}`);
    }
  }
  return raw;
}

function digest(value, label) {
  if (typeof value !== "string" || !SHA256.test(value)) {
    fail(`${label} must be 64 lowercase hexadecimal characters`);
  }
  return value;
}

function size(value, label) {
  if (!Number.isInteger(value) || value <= 0) {
    fail(`${label} must be a positive integer`);
  }
  return value;
}

function pinnedUrl(value, label) {
  const raw = nonEmptyString(value, label);
  let url;
  try {
    url = new URL(raw);
  } catch {
    fail(`${label} must be a valid URL, got ${JSON.stringify(raw)}`);
  }
  if (url.protocol !== "https:") fail(`${label} must use https, got ${raw}`);
  if (FORBIDDEN_HOSTS.some((host) => url.hostname === host || url.hostname.endsWith(`.${host}`))) {
    fail(`${label} must not use ${url.hostname}`);
  }
  if (/(^|\/)(main|master)(\/|$)/i.test(url.pathname)) {
    fail(`${label} must pin an immutable revision, not ${url.pathname}`);
  }
  if (/^\/[^/]+\/[^/]+\/raw\//i.test(url.pathname)) {
    fail(`${label} must use an immutable resolve URL, not raw file paths`);
  }
  if (url.hostname === "huggingface.co" && !HUGGING_FACE_COMMIT.test(url.pathname)) {
    fail(`${label} must pin a Hugging Face commit SHA in /resolve/<40-hex>/`);
  }
  return raw;
}

function readLicenseFields(source, label, fallback = {}) {
  const fields = {};
  if (source.license !== undefined) {
    fields.license = nonEmptyString(source.license, `${label}.license`);
  }
  if (source.attribution !== undefined) {
    fields.attribution = nonEmptyString(source.attribution, `${label}.attribution`);
  }
  if (source.license_url !== undefined) {
    fields.licenseUrl = nonEmptyString(source.license_url, `${label}.license_url`);
  }
  if (source.source !== undefined) {
    fields.source = nonEmptyString(source.source, `${label}.source`);
  } else if (fallback.source !== undefined) {
    fields.source = fallback.source;
  }
  return fields;
}

function onDeviceModels(config) {
  if (!Array.isArray(config?.models)) fail("on-device-models.json must contain models[]");
  const seen = new Set();
  return config.models.map((model, index) => {
    const label = `on-device models[${index}]`;
    const id = safeName(model?.id, `${label}.id`);
    if (seen.has(id)) fail(`duplicate model id '${id}'`);
    seen.add(id);
    const license = nonEmptyString(model.license, `${label}.license`);
    const attribution = nonEmptyString(model.attribution, `${label}.attribution`);
    const modelSource =
      model.source === undefined ? undefined : nonEmptyString(model.source, `${label}.source`);
    const fallback = modelSource === undefined ? {} : { source: modelSource };
    const files = Array.isArray(model.files) ? model.files : [];
    if (files.length === 0) fail(`${label} (${id}) has no files`);
    const seenFiles = new Set();
    const parsedFiles = files.map((file, fileIndex) => {
      const fileLabel = `${label}.files[${fileIndex}]`;
      const name = safeAssetName(file?.name, `${fileLabel}.name`);
      if (seenFiles.has(name)) fail(`${id} repeats file '${name}'`);
      seenFiles.add(name);
      const url = pinnedUrl(file.url, `${fileLabel}.url`);
      const basename = new URL(url).pathname.split("/").pop();
      if (basename !== name.split("/").pop()) {
        fail(`${fileLabel}.url must end with the pinned file name '${name}'`);
      }
      return {
        name,
        url,
        sha256: digest(file.sha256, `${fileLabel}.sha256`),
        sizeBytes: size(file.size_bytes, `${fileLabel}.size_bytes`),
        mediaType: nonEmptyString(
          file.media_type ?? "application/octet-stream",
          `${fileLabel}.media_type`,
        ),
        ...(file.role === undefined
          ? {}
          : { role: nonEmptyString(file.role, `${fileLabel}.role`) }),
        ...(file.language === undefined
          ? {}
          : { language: nonEmptyString(file.language, `${fileLabel}.language`) }),
        ...readLicenseFields(file, fileLabel, fallback),
      };
    });
    let voices;
    if (model.voices !== undefined) {
      if (!Array.isArray(model.voices) || model.voices.length === 0) {
        fail(`${label}.voices must be a non-empty array`);
      }
      const seenVoices = new Set();
      voices = model.voices.map((voice, voiceIndex) => {
        const voiceLabel = `${label}.voices[${voiceIndex}]`;
        const voiceId = nonEmptyString(voice?.id, `${voiceLabel}.id`);
        if (seenVoices.has(voiceId)) fail(`${id} repeats voice '${voiceId}'`);
        seenVoices.add(voiceId);
        const file =
          voice.file === undefined ? undefined : safeAssetName(voice.file, `${voiceLabel}.file`);
        if (file !== undefined && !seenFiles.has(file)) {
          fail(`${voiceLabel}.file '${file}' is not one of ${id}'s files`);
        }
        return {
          id: voiceId,
          name: nonEmptyString(voice.name, `${voiceLabel}.name`),
          language: nonEmptyString(voice.language, `${voiceLabel}.language`),
          ...(file === undefined ? {} : { file }),
          license: nonEmptyString(voice.license ?? license, `${voiceLabel}.license`),
          attribution: nonEmptyString(voice.attribution ?? attribution, `${voiceLabel}.attribution`),
          ...(typeof voice.license_url === "string"
            ? { licenseUrl: nonEmptyString(voice.license_url, `${voiceLabel}.license_url`) }
            : {}),
          ...(typeof voice.source === "string"
            ? { source: nonEmptyString(voice.source, `${voiceLabel}.source`) }
            : modelSource === undefined
              ? {}
              : { source: modelSource }),
          ...(typeof voice.provisional === "boolean"
            ? { provisional: voice.provisional }
            : {}),
        };
      });
    }
    const defaultVoice =
      model.default_voice === undefined
        ? undefined
        : nonEmptyString(model.default_voice, `${label}.default_voice`);
    if (defaultVoice !== undefined && voices?.some((voice) => voice.id === defaultVoice) !== true) {
      fail(`${label}.default_voice '${defaultVoice}' is not one of the model's voices`);
    }
    return {
      id,
      name: nonEmptyString(model.name, `${label}.name`),
      version: nonEmptyString(model.version, `${label}.version`),
      ...(Array.isArray(model.languages) ? { languages: model.languages } : {}),
      ...(typeof model.detects_language === "boolean"
        ? { detectsLanguage: model.detects_language }
        : {}),
      license,
      attribution,
      ...(typeof model.license_url === "string"
        ? { licenseUrl: nonEmptyString(model.license_url, `${label}.license_url`) }
        : {}),
      ...(modelSource === undefined ? {} : { source: modelSource }),
      ...(typeof model.provisional === "boolean" ? { provisional: model.provisional } : {}),
      ...(defaultVoice === undefined ? {} : { defaultVoice }),
      ...(voices === undefined ? {} : { voices }),
      files: parsedFiles,
    };
  });
}

function tinyAsrModel(config) {
  if (config?.schema !== 1) fail("tinyasr-models.json must use schema 1");
  const source = config.source ?? {};
  nonEmptyString(source.repository, "tinyasr source.repository");
  const modelRepository = nonEmptyString(
    source.model_repository,
    "tinyasr source.model_repository",
  );
  const modelCommit = nonEmptyString(source.model_commit, "tinyasr source.model_commit");
  if (!/^[0-9a-f]{40}$/.test(modelCommit)) {
    fail("tinyasr source.model_commit must be a 40-character commit SHA");
  }
  const modelUrl = new URL(modelRepository);
  if (modelUrl.hostname !== "huggingface.co") {
    fail("tinyasr source.model_repository must be on huggingface.co");
  }
  const modelPrefix = `${modelRepository.replace(/\/+$/, "")}/resolve/${modelCommit}/models/`;
  const packs = Array.isArray(config.packs) ? config.packs : [];
  const shared = Array.isArray(config.shared) ? config.shared : [];
  if (packs.length === 0) fail("tinyasr-models.json has no packs");
  if (shared.length === 0) fail("tinyasr-models.json has no shared assets");
  const seen = new Set();
  const seenFiles = new Set();
  const languages = [];
  const packEntries = [];
  const toAsset = (entry, label, runtimeName) => {
    const name = safeName(runtimeName, `${label}.name`);
    if (seenFiles.has(name)) fail(`tinyasr repeats file '${name}'`);
    seenFiles.add(name);
    const archive = safeName(entry.archive, `${label}.archive`);
    const url = pinnedUrl(entry.url, `${label}.url`);
    if (!url.startsWith(modelPrefix) || !url.endsWith(`/${archive}`)) {
      fail(`${label}.url must pin ${modelRepository} at ${modelCommit} under models/${archive}`);
    }
    if (!name.includes(".") || !archive.endsWith(".gz")) {
      fail(`${label} must describe a gzipped runtime file`);
    }
    return {
      name,
      downloadName: archive,
      url,
      sha256: digest(entry.sha256, `${label}.sha256`),
      sizeBytes: size(entry.size_bytes, `${label}.size_bytes`),
      mediaType: "application/octet-stream",
      compression: "gzip",
      runtimeSha256: digest(entry.runtime_sha256, `${label}.runtime_sha256`),
      runtimeSizeBytes: size(entry.runtime_size_bytes, `${label}.runtime_size_bytes`),
      ...readLicenseFields(entry, label),
    };
  };
  const files = [
    ...shared.map((entry, index) =>
      toAsset(entry, `tinyasr shared[${index}]`, entry?.name),
    ),
    ...packs.map((entry, index) => {
      const label = `tinyasr packs[${index}]`;
      const id = safeName(entry?.id, `${label}.id`);
      if (seen.has(id)) fail(`duplicate tinyasr pack id '${id}'`);
      seen.add(id);
      const packLanguages = Array.isArray(entry.languages) ? entry.languages : [];
      if (packLanguages.length === 0) fail(`${label} has no languages`);
      for (const language of packLanguages) {
        nonEmptyString(language, `${label}.languages[]`);
        if (!languages.includes(language)) languages.push(language);
      }
      packEntries.push({ id, file: safeName(entry?.file, `${label}.file`), languages: packLanguages });
      return toAsset(entry, label, entry?.file);
    }),
  ];
  const aliases = {};
  if (config.aliases !== undefined) {
    if (typeof config.aliases !== "object" || config.aliases === null || Array.isArray(config.aliases)) {
      fail("tinyasr aliases must be an object");
    }
    for (const [alias, target] of Object.entries(config.aliases)) {
      nonEmptyString(alias, "tinyasr aliases key");
      nonEmptyString(target, `tinyasr aliases.${alias}`);
      aliases[alias] = target;
    }
  }
  const repoName = modelUrl.pathname.replace(/^\/+/, "");
  return {
    id: "tinyasr",
    name: "tinyasr",
    version: `${repoName}@${modelCommit}`,
    languages,
    ...(Object.keys(aliases).length === 0 ? {} : { aliases }),
    packs: packEntries,
    license: nonEmptyString(source.license, "tinyasr source.license"),
    attribution: nonEmptyString(source.attribution, "tinyasr source.attribution"),
    ...(typeof source.license_url === "string"
      ? { licenseUrl: nonEmptyString(source.license_url, "tinyasr source.license_url") }
      : {}),
    files,
  };
}

const onDevice = JSON.parse(
  await readFile(resolve(repoRoot, "config/on-device-models.json"), "utf8"),
);
const tts = JSON.parse(
  await readFile(resolve(repoRoot, "config/tts-models.json"), "utf8"),
);
const tinyasr = JSON.parse(
  await readFile(resolve(repoRoot, "config/tinyasr-models.json"), "utf8"),
);
for (const model of onDeviceModels(tts)) {
  if (model.voices === undefined || model.voices.length === 0) {
    fail(`TTS model '${model.id}' must declare at least one voice`);
  }
  if (model.defaultVoice !== undefined) {
    const voice = model.voices.find((entry) => entry.id === model.defaultVoice);
    if (voice === undefined) fail(`TTS model '${model.id}' has no default voice`);
  }
  if (model.source === undefined) fail(`TTS model '${model.id}' must record a source`);
  for (const voice of model.voices) {
    if (!voice.license || !voice.attribution || !voice.source) {
      fail(`TTS voice '${model.id}/${voice.id}' must record license, attribution, and source`);
    }
    if (model.id === "moonshine" && !SAFE_LICENSE.has(voice.license)) {
      fail(`Moonshine voice '${voice.id}' must use an Apache-2.0 or MIT license`);
    }
  }
  for (const file of model.files) {
    const fileLicense = file.license ?? model.license;
    const fileAttribution = file.attribution ?? model.attribution;
    const fileSource = file.source ?? model.source;
    if (!fileLicense || !fileAttribution || !fileSource) {
      fail(`TTS asset '${model.id}/${file.name}' must record license, attribution, and source`);
    }
    if (model.id === "moonshine" && !SAFE_LICENSE.has(fileLicense)) {
      fail(`Moonshine asset '${file.name}' must use an Apache-2.0 or MIT license`);
    }
    if (file.role === "pronunciation" && file.language === undefined) {
      fail(`TTS pronunciation asset '${model.id}/${file.name}' must declare a language`);
    }
  }
}
const models = [...onDeviceModels(onDevice), ...onDeviceModels(tts), tinyAsrModel(tinyasr)];
const ids = new Set();
for (const model of models) {
  if (ids.has(model.id)) fail(`duplicate catalog model id '${model.id}'`);
  ids.add(model.id);
}

const output = `// Generated by scripts/generate-model-catalog.mjs from config/*.json. Do not edit.
import type { ModelCatalogEntry } from "./model-catalog";

export const MODEL_CATALOG: readonly ModelCatalogEntry[] = ${JSON.stringify(models, null, 2)};
`;

if (check) {
  let existing = "";
  try {
    existing = await readFile(outputPath, "utf8");
  } catch {
    // Missing generated output is stale.
  }
  if (existing !== output) {
    console.error(
      "src/model-catalog.generated.ts is out of date; run `bun run generate:models`",
    );
    process.exit(1);
  }
  console.log("model catalog is up to date");
} else {
  await writeFile(outputPath, output, "utf8");
  console.log(`wrote ${outputPath}`);
}
