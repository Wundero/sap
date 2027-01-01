export class RecentAuthRequiredError extends Error {
  constructor() {
    super("Recent sign-in required");
    this.name = "RecentAuthRequiredError";
  }
}

export class SecondFactorRequiredError extends Error {
  constructor() {
    super("Second-factor sign-in required");
    this.name = "SecondFactorRequiredError";
  }
}

export function isRecentAuth(
  authenticatedAt: Date | string | number,
  maxAgeSeconds: number,
  now: number = Date.now(),
): boolean {
  const timestamp =
    authenticatedAt instanceof Date
      ? authenticatedAt.getTime()
      : typeof authenticatedAt === "number"
        ? authenticatedAt
        : new Date(authenticatedAt).getTime();
  if (!Number.isFinite(timestamp)) return false;
  return now - timestamp < maxAgeSeconds * 1000 && now >= timestamp - 5000;
}

export function requireRecentAuth(
  authenticatedAt: Date | string | number,
  maxAgeSeconds: number,
  now: number = Date.now(),
): void {
  if (!isRecentAuth(authenticatedAt, maxAgeSeconds, now)) {
    throw new RecentAuthRequiredError();
  }
}

export interface SecondFactorSession {
  mfaVerified: boolean;
  mfaVerifiedAt: Date | string | null;
  sessionCreatedAt: Date | string;
}

export function requireSecondFactor(
  session: SecondFactorSession,
  required: boolean,
  toleranceMs: number = 5000,
): void {
  if (!required) return;
  if (!session.mfaVerified || !session.mfaVerifiedAt) {
    throw new SecondFactorRequiredError();
  }
  const verifiedAt = new Date(session.mfaVerifiedAt).getTime();
  const createdAt = new Date(session.sessionCreatedAt).getTime();
  if (
    !Number.isFinite(verifiedAt) ||
    !Number.isFinite(createdAt) ||
    createdAt < verifiedAt - toleranceMs
  ) {
    throw new SecondFactorRequiredError();
  }
}
