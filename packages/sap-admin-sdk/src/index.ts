import {
  createGeneratedClient,
  type GeneratedClient,
  type GeneratedClientOptions,
} from "./generated";

export type * from "./api-types";
export {
  createGeneratedClient,
  operations,
  sendRaw,
  type AdminOperationId,
  type GeneratedClient,
  type GeneratedClientOptions,
  type OperationArgs,
  type OperationRequest,
  type OperationResponse,
  type PathParamsFor,
  type QueryParamsFor,
  type RequestBodyFor,
} from "./generated";

/** Server-side credential or a provider resolving it per request. */
export type AdminCredential = string | (() => string | Promise<string>);
/** Signed-in person identifier reported by the trusted admin panel. */
export type ReportedActor = string | (() => string | Promise<string>);

export interface AdminClientOptions extends GeneratedClientOptions {
  credential: AdminCredential;
  actor?: ReportedActor;
}

/**
 * Creates the typed admin API client with bearer authentication and optional
 * reported-actor headers. Keep this client and its credential on a server.
 */
export function createAdminClient(options: AdminClientOptions): GeneratedClient {
  const baseFetch = options.fetch ?? globalThis.fetch;
  if (!baseFetch) throw new Error("No fetch implementation available");
  const credential =
    typeof options.credential === "function"
      ? options.credential
      : () => options.credential as string;
  const actor =
    options.actor === undefined
      ? undefined
      : typeof options.actor === "function"
        ? options.actor
        : () => options.actor as string;
  return createGeneratedClient({
    ...options,
    fetch: async (input, init) => {
      const headers = new Headers(init?.headers);
      headers.set("authorization", `Bearer ${await credential()}`);
      if (actor) {
        const value = (await actor()).trim();
        if (!value || value.length > 512) throw new Error("invalid reported actor");
        headers.set("x-sap-actor", value);
      }
      return baseFetch(input, { ...init, headers });
    },
  });
}
