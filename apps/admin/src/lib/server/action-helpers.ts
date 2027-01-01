import "server-only";

import { revalidatePath } from "next/cache";
import { headers } from "next/headers";
import type {
  ActionState,
  SettingsValidation,
} from "../operations";
import {
  parseKeyValueNumbers,
  sanitizeReturnPath,
  splitList,
  withMessage,
} from "../operations";
import type { PanelRole } from "../roles";
import { readAdminEnv } from "./env";
import {
  CrossSiteRequestError,
  assertSameOrigin,
} from "./origin";
import {
  PanelForbiddenError,
  PanelSensitiveActionError,
  PanelUnauthenticatedError,
  requireSensitiveAction,
  type AuthorizedPanelSession,
} from "./session";

export class ActionInputError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ActionInputError";
  }
}

export async function actionContext(
  capability?: (role: PanelRole) => boolean,
): Promise<
  | { ok: true; session: AuthorizedPanelSession }
  | { ok: false; state: ActionState }
> {
  const requestHeaders = await headers();
  try {
    const originHeaders = new Headers();
    const origin = requestHeaders.get("origin");
    const referer = requestHeaders.get("referer");
    if (origin) originHeaders.set("origin", origin);
    if (referer) originHeaders.set("referer", referer);
    assertSameOrigin(
      { method: "POST", headers: originHeaders },
      readAdminEnv().baseUrl,
    );
    const session = await requireSensitiveAction();
    if (capability && !capability(session.role)) {
      return {
        ok: false,
        state: {
          ok: false,
          error: "Your panel role is not authorized for this action. The admin API also enforces access.",
        },
      };
    }
    return { ok: true, session };
  } catch (error) {
    if (error instanceof CrossSiteRequestError) {
      return {
        ok: false,
        state: {
          ok: false,
          error: "The request origin could not be verified.",
        },
      };
    }
    if (error instanceof PanelSensitiveActionError) {
      return {
        ok: false,
        state: {
          ok: false,
          error: "Recent sign-in required for this sensitive action. Sign in again to continue.",
          reauth: true,
        },
      };
    }
    if (error instanceof PanelUnauthenticatedError) {
      return {
        ok: false,
        state: { ok: false, error: "Sign in required.", reauth: true },
      };
    }
    if (error instanceof PanelForbiddenError) {
      return {
        ok: false,
        state: {
          ok: false,
          error: "Your panel role is not authorized for this action. The admin API also enforces access.",
        },
      };
    }
    throw error;
  }
}

export function actionError(error: unknown): ActionState {
  if (error instanceof ActionInputError) {
    return { ok: false, error: error.message };
  }
  const message = error instanceof Error ? error.message : String(error);
  const status = /HTTP (\d{3})/.exec(message)?.[1];
  if (status === "401" || status === "403") {
    return {
      ok: false,
      error: "Your panel role is not authorized for this action. The admin API enforces access.",
    };
  }
  if (status === "404") {
    return { ok: false, error: "The admin API could not find that resource." };
  }
  if (status === "409") {
    return {
      ok: false,
      conflict: true,
      error: "Conflict: the admin API rejected this change because the resource or version changed. Reload and try again.",
    };
  }
  if (status === "400" || status === "422") {
    return {
      ok: false,
      error: "The admin API rejected these values. Check the form and try again.",
    };
  }
  if (/fetch failed|ECONNREFUSED|ENOTFOUND/i.test(message)) {
    return { ok: false, error: "Could not reach the SAP admin API. Try again." };
  }
  return { ok: false, error: "The admin API rejected this action. Try again." };
}

export function returnTo(formData: FormData, fallback = "/"): string {
  return sanitizeReturnPath(formData.get("return_to"), fallback);
}

export function confirmed(formData: FormData): boolean {
  return formData.get("confirmed") === "1";
}

export function requireConfirmed(formData: FormData): void {
  if (!confirmed(formData)) {
    throw new ActionInputError("Confirm this action before submitting.");
  }
}

export function textField(
  formData: FormData,
  name: string,
  options: { required?: boolean; max?: number } = {},
): string {
  const value = formData.get(name);
  const text = typeof value === "string" ? value.trim() : "";
  const max = options.max ?? 2048;
  if (text.length > max) {
    throw new ActionInputError(`${name} is too long`);
  }
  if (options.required && !text) {
    throw new ActionInputError(`${name} is required`);
  }
  return text;
}

export function optionalTextField(
  formData: FormData,
  name: string,
  max = 2048,
): string | undefined {
  const value = textField(formData, name, { max });
  return value || undefined;
}

export function numberField(
  formData: FormData,
  name: string,
  options: { required?: boolean; min?: number; max?: number; fallback?: number } = {},
): number | undefined {
  const raw = textField(formData, name, { max: 100 });
  if (!raw) {
    if (options.required) throw new ActionInputError(`${name} is required`);
    return options.fallback;
  }
  if (!/^-?\d+$/.test(raw)) {
    throw new ActionInputError(`${name} must be an integer`);
  }
  const value = Number(raw);
  if (!Number.isSafeInteger(value)) {
    throw new ActionInputError(`${name} is out of range`);
  }
  if (options.min !== undefined && value < options.min) {
    throw new ActionInputError(`${name} must be at least ${options.min}`);
  }
  if (options.max !== undefined && value > options.max) {
    throw new ActionInputError(`${name} must be at most ${options.max}`);
  }
  return value;
}

export function boolField(formData: FormData, name: string): boolean {
  const value = formData.get(name);
  return value === "1" || value === "true" || value === "on";
}

export function listField(formData: FormData, name: string): string[] {
  return splitList(textField(formData, name, { max: 8192 }));
}

export function keyValuesField(
  formData: FormData,
  name: string,
): Record<string, number> {
  const raw = textField(formData, name, { max: 8192 });
  try {
    return parseKeyValueNumbers(raw);
  } catch (error) {
    throw new ActionInputError(
      error instanceof Error ? error.message : `Invalid ${name}`,
    );
  }
}

export function validationOf(value: unknown): SettingsValidation | undefined {
  if (!value || typeof value !== "object") return undefined;
  const candidate = value as Partial<SettingsValidation>;
  if (
    typeof candidate.valid !== "boolean" ||
    !Array.isArray(candidate.errors) ||
    !Array.isArray(candidate.warnings) ||
    !Array.isArray(candidate.changes) ||
    !candidate.dangerous ||
    typeof candidate.dangerous !== "object"
  ) {
    return undefined;
  }
  return candidate as SettingsValidation;
}

export function revalidatePanel(): void {
  revalidatePath("/", "layout");
}

export function redirectPathWithNotice(
  path: string,
  message: string,
): string {
  return withMessage(path, "notice", message);
}

export function redirectPathWithError(path: string, message: string): string {
  return withMessage(path, "error", message);
}
