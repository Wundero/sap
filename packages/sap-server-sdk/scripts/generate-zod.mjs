import { readFile, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const args = process.argv.slice(2);
const check = args.includes("--check");
const flagValue = (name) => {
  const index = args.indexOf(name);
  return index === -1 ? undefined : args[index + 1];
};
const inputArg = flagValue("--input");
const outputArg = flagValue("--output");
const snapshotPath = inputArg ? resolve(process.cwd(), inputArg) : resolve(root, "openapi/public.json");
const outputPath = outputArg ? resolve(process.cwd(), outputArg) : resolve(root, "src/zod.ts");

const document = JSON.parse(await readFile(snapshotPath, "utf8"));
const schemas = document.components?.schemas ?? {};

function outputName(name) {
  return `${name}Schema`;
}

function refName(ref) {
  const prefix = "#/components/schemas/";
  if (!ref.startsWith(prefix)) throw new Error(`Unsupported schema ref: ${ref}`);
  const name = ref.slice(prefix.length);
  if (!(name in schemas)) throw new Error(`Unknown schema ref: ${ref}`);
  return outputName(name);
}

function propertyKey(name) {
  return /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(name) ? name : JSON.stringify(name);
}

function isNullSchema(schema) {
  return schema?.type === "null";
}

function applyBounds(expression, schema) {
  let result = expression;
  if (schema.minimum !== undefined) result += `.min(${schema.minimum})`;
  if (schema.maximum !== undefined) result += `.max(${schema.maximum})`;
  return result;
}

function convert(schema, depth = 0) {
  if (schema === true || schema === undefined) return "z.unknown()";
  if (schema === false) return "z.never()";
  if (schema.$ref) return refName(schema.$ref);
  if (Object.hasOwn(schema, "const")) return `z.literal(${JSON.stringify(schema.const)})`;
  if (schema.enum) {
    if (schema.enum.every((value) => typeof value === "string")) {
      return `z.enum(${JSON.stringify(schema.enum)})`;
    }
    return `z.union([${schema.enum.map((value) => `z.literal(${JSON.stringify(value)})`).join(", ")}])`;
  }
  if (schema.oneOf) return union(schema.oneOf, depth);
  if (schema.anyOf) return union(schema.anyOf, depth);
  if (schema.allOf) {
    return schema.allOf
      .map((entry) => convert(entry, depth))
      .reduce((left, right) => `z.intersection(${left}, ${right})`);
  }

  let nullable = false;
  let type = schema.type;
  if (Array.isArray(type)) {
    nullable = type.includes("null");
    const nonNull = type.filter((entry) => entry !== "null");
    if (nonNull.length === 1) {
      type = nonNull[0];
    } else {
      const variants = nonNull.map((entry) => convert({ ...schema, type: entry }, depth));
      return `${variants.length === 1 ? variants[0] : `z.union([${variants.join(", ")}])`}${nullable ? ".nullable()" : ""}`;
    }
  }

  let expression;
  switch (type) {
    case "string": {
      if (schema.format === "uuid") expression = "z.uuid()";
      else if (schema.format === "uri") expression = "z.url()";
      else if (schema.format === "date-time") expression = "z.iso.datetime()";
      else expression = "z.string()";
      if (schema.minLength !== undefined) expression += `.min(${schema.minLength})`;
      if (schema.maxLength !== undefined) expression += `.max(${schema.maxLength})`;
      if (schema.pattern !== undefined) {
        expression += `.regex(new RegExp(${JSON.stringify(schema.pattern)}))`;
      }
      break;
    }
    case "integer":
      expression = applyBounds("z.number().int()", schema);
      break;
    case "number":
      expression = applyBounds("z.number()", schema);
      break;
    case "boolean":
      expression = "z.boolean()";
      break;
    case "null":
      expression = "z.null()";
      break;
    case "array": {
      expression = `z.array(${convert(schema.items, depth)})`;
      if (schema.minItems !== undefined) expression += `.min(${schema.minItems})`;
      if (schema.maxItems !== undefined) expression += `.max(${schema.maxItems})`;
      break;
    }
    case "object":
      expression = convertObject(schema, depth);
      break;
    case undefined:
      if (schema.properties) expression = convertObject(schema, depth);
      else if (schema.additionalProperties === true) {
        expression = "z.record(z.string(), z.unknown())";
      } else if (schema.additionalProperties && typeof schema.additionalProperties === "object") {
        expression = `z.record(z.string(), ${convert(schema.additionalProperties, depth)})`;
      } else expression = "z.unknown()";
      break;
    default:
      throw new Error(`Unsupported schema type: ${JSON.stringify(type)}`);
  }

  return nullable ? `${expression}.nullable()` : expression;
}

function union(variants, depth) {
  const nonNull = variants.filter((variant) => !isNullSchema(variant));
  if (variants.length === 2 && nonNull.length === 1) {
    return `${convert(nonNull[0], depth)}.nullable()`;
  }
  const rendered = variants.map((variant) => convert(variant, depth));
  return rendered.length === 1 ? rendered[0] : `z.union([${rendered.join(", ")}])`;
}

function convertObject(schema, depth) {
  const properties = schema.properties ?? {};
  const names = Object.keys(properties);
  if (names.length === 0) {
    if (schema.additionalProperties === false) return "z.object({}).strict()";
    if (schema.additionalProperties && typeof schema.additionalProperties === "object") {
      const key =
        schema.propertyNames?.maxLength !== undefined
          ? `z.string().max(${schema.propertyNames.maxLength})`
          : "z.string()";
      return `z.record(${key}, ${convert(schema.additionalProperties, depth)})`;
    }
    return "z.record(z.string(), z.unknown())";
  }

  const required = new Set(schema.required ?? []);
  const indent = "  ".repeat(depth + 1);
  const closing = "  ".repeat(depth);
  const entries = names.map((name) => {
    const value = convert(properties[name], depth + 1);
    return `${indent}${propertyKey(name)}: ${required.has(name) ? value : `${value}.optional()`}`;
  });
  let expression = `z.object({\n${entries.join(",\n")}\n${closing}})`;
  if (schema.additionalProperties === false) {
    expression += ".strict()";
  } else if (schema.additionalProperties && typeof schema.additionalProperties === "object") {
    expression += `.catchall(${convert(schema.additionalProperties, depth)})`;
  } else {
    expression += ".loose()";
  }
  return expression;
}

function referencedNames(value, found = new Set()) {
  if (Array.isArray(value)) {
    for (const entry of value) referencedNames(entry, found);
  } else if (value && typeof value === "object") {
    if (typeof value.$ref === "string") {
      const prefix = "#/components/schemas/";
      if (!value.$ref.startsWith(prefix)) throw new Error(`Unsupported schema ref: ${value.$ref}`);
      const name = value.$ref.slice(prefix.length);
      if (!(name in schemas)) throw new Error(`Unknown schema ref: ${value.$ref}`);
      found.add(name);
    }
    for (const entry of Object.values(value)) referencedNames(entry, found);
  }
  return found;
}

const ordered = [];
const visited = new Set();
const visiting = new Set();
function visit(name) {
  if (visited.has(name)) return;
  if (visiting.has(name)) throw new Error(`Circular schema reference involving ${name}`);
  visiting.add(name);
  for (const dependency of [...referencedNames(schemas[name])].sort()) {
    visit(dependency);
  }
  visiting.delete(name);
  visited.add(name);
  ordered.push(name);
}
for (const name of Object.keys(schemas).sort()) visit(name);

const declarations = ordered.map(
  (name) => `export const ${outputName(name)} = ${convert(schemas[name])};`,
);

const source = `/**
 * Generated Zod schemas from openapi/public.json.
 * Run \`bun run generate:zod\` to regenerate. Do not edit directly.
 */
import { z } from "zod";

${declarations.join("\n\n")}
`;

if (check) {
  let current = "";
  try {
    current = await readFile(outputPath, "utf8");
  } catch {
    // Missing generated file is reported as out of date.
  }
  if (current !== source) {
    console.error(`${outputPath} is out of date; run \`bun run generate:zod\``);
    process.exit(1);
  }
  console.log(`${outputPath} is up to date`);
} else {
  await writeFile(outputPath, source);
  console.log(`Wrote ${outputPath} with ${declarations.length} schemas`);
}
