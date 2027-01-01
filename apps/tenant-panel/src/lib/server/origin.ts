const UNSAFE_METHODS = new Set(["POST", "PUT", "PATCH", "DELETE"]);

export class CrossSiteRequestError extends Error {
  constructor(message = "Cross-site request rejected") {
    super(message);
    this.name = "CrossSiteRequestError";
  }
}

function normalizedOrigin(value: string | null): string | null {
  if (!value) return null;
  try {
    return new URL(value).origin;
  } catch {
    return null;
  }
}

export function isSameOriginRequest(
  request: Pick<Request, "method" | "headers">,
  expectedBaseUrl: string,
): boolean {
  if (!UNSAFE_METHODS.has(request.method.toUpperCase())) return true;
  let expected: string;
  try {
    expected = new URL(expectedBaseUrl).origin;
  } catch {
    return false;
  }
  const origin = normalizedOrigin(request.headers.get("origin"));
  if (origin !== null) return origin === expected;
  const referer = normalizedOrigin(request.headers.get("referer"));
  if (referer !== null) return referer === expected;
  return false;
}

export function assertSameOrigin(
  request: Pick<Request, "method" | "headers">,
  expectedBaseUrl: string,
): void {
  if (!isSameOriginRequest(request, expectedBaseUrl)) {
    throw new CrossSiteRequestError();
  }
}
