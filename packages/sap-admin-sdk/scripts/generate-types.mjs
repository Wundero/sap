import { readFile, writeFile } from "node:fs/promises";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const snapshotPath = resolve(root, "openapi/admin.json");
const outputPath = resolve(root, "src/api-types.ts");
const document = JSON.parse(await readFile(snapshotPath, "utf8"));
const schemas = document.components?.schemas ?? {};

function key(name) {
  return /^[A-Za-z_$][A-Za-z0-9_$]*$/.test(name) ? name : JSON.stringify(name);
}

function typeOf(schema) {
  if (!schema || typeof schema !== "object" || Object.keys(schema).length === 0) return "unknown";
  if (schema.$ref) {
    const name = schema.$ref.replace("#/components/schemas/", "");
    return `components["schemas"][${JSON.stringify(name)}]`;
  }
  if (Object.hasOwn(schema, "const")) return JSON.stringify(schema.const);
  if (Array.isArray(schema.enum)) {
    return schema.enum.map((value) => JSON.stringify(value)).join(" | ");
  }
  if (schema.oneOf) return schema.oneOf.map(typeOf).join(" | ");
  if (schema.anyOf) return schema.anyOf.map(typeOf).join(" | ");
  if (schema.allOf) return schema.allOf.map(typeOf).join(" & ");
  let type = schema.type;
  let nullable = false;
  if (Array.isArray(type)) {
    nullable = type.includes("null");
    const nonNull = type.filter((entry) => entry !== "null");
    type = nonNull.length === 1 ? nonNull[0] : nonNull;
  }
  let result;
  if (Array.isArray(type)) {
    result = type.map((entry) => typeOf({ ...schema, type: entry })).join(" | ");
  } else if (type === "string") {
    result = "string";
  } else if (type === "integer" || type === "number") {
    result = "number";
  } else if (type === "boolean") {
    result = "boolean";
  } else if (type === "null") {
    result = "null";
  } else if (type === "array") {
    result = `Array<${typeOf(schema.items)}>`;
  } else if (type === "object" || schema.properties) {
    const properties = schema.properties ?? {};
    const required = new Set(schema.required ?? []);
    const names = Object.keys(properties);
    if (names.length > 0) {
      const fields = names
        .map((name) => `${key(name)}${required.has(name) ? "" : "?"}: ${typeOf(properties[name])};`)
        .join(" ");
      result = `{ ${fields} }`;
    } else if (schema.additionalProperties && typeof schema.additionalProperties === "object") {
      result = `Record<string, ${typeOf(schema.additionalProperties)}>`;
    } else {
      result = schema.additionalProperties === false ? "Record<string, never>" : "Record<string, unknown>";
    }
  } else {
    result = "unknown";
  }
  return nullable ? `${result} | null` : result;
}

const schemaLines = Object.entries(schemas)
  .sort(([left], [right]) => left.localeCompare(right))
  .map(([name, schema]) => `    ${key(name)}: ${typeOf(schema)};`)
  .join("\n");

const operationEntries = [];
for (const [path, item] of Object.entries(document.paths ?? {})) {
  for (const method of ["get", "put", "post", "delete", "options", "head", "patch", "trace"]) {
    const operation = item[method];
    if (!operation?.operationId) continue;
    const parameters = operation.parameters ?? [];
    const byLocation = (location) => parameters.filter((parameter) => parameter.in === location);
    const paramType = (location) => {
      const entries = byLocation(location);
      if (entries.length === 0) return "never";
      const required = new Set(entries.filter((p) => p.required).map((p) => p.name));
      return `{ ${entries
        .map((parameter) => `${key(parameter.name)}${required.has(parameter.name) ? "" : "?"}: ${typeOf(parameter.schema)};`)
        .join(" ")} }`;
    };
    const requestSchema =
      operation.requestBody?.content?.["application/json"]?.schema;
    const requestBody = requestSchema
      ? `{ content: { "application/json": ${typeOf(requestSchema)} } }`
      : "never";
    const responses = Object.entries(operation.responses ?? {})
      .filter(([status]) => /^2\d\d$/.test(status))
      .map(([status, response]) => {
        const schema = response.content?.["application/json"]?.schema;
        return `        ${status}: ${schema ? `{ content: { "application/json": ${typeOf(schema)} } }` : "{ content?: never }"};`;
      })
      .join("\n");
    operationEntries.push(`    ${operation.operationId}: {
        parameters: {
            query?: ${paramType("query")};
            header?: ${paramType("header")};
            path?: ${paramType("path")};
            cookie?: never;
        };
        requestBody?: ${requestBody};
        responses: {
${responses}
        };
    };`);
  }
}

const source = `/**
 * Generated from openapi/admin.json. Run \`bun run generate:api\` to regenerate.
 * Do not edit directly.
 */
export interface components {
    schemas: {
${schemaLines}
    };
}

export interface operations {
${operationEntries.join("\n")}
}
`;
await writeFile(outputPath, source);
console.log(`Wrote ${outputPath}`);
