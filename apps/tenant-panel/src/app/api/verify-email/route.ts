import { NextResponse } from "next/server";
import { getAuth } from "@/lib/server/auth";
import { readTenantEnv } from "@/lib/server/env";
import { assertSameOrigin } from "@/lib/server/origin";
import { SIGNUP_INTENT_COOKIE } from "@/lib/server/cookies";
import { signPendingTeamClaim, verifySignupEmailToken } from "@/lib/server/signup";

export const dynamic = "force-dynamic";

function redirect(url: URL, status = 303): NextResponse {
  return NextResponse.redirect(url, status);
}

function clearIntent(response: NextResponse): NextResponse {
  response.cookies.set(SIGNUP_INTENT_COOKIE, "", {
    httpOnly: true,
    sameSite: "lax",
    path: "/",
    maxAge: 0,
  });
  return response;
}

export async function POST(request: Request) {
  const env = readTenantEnv();
  try {
    assertSameOrigin(request, env.baseUrl);
  } catch {
    return NextResponse.json({ error: "Cross-site request rejected" }, { status: 403 });
  }
  const form = await request.formData();
  const token = String(form.get("token") ?? "").trim();
  if (!token) {
    return redirect(new URL("/verify-email?error=invalid", env.baseUrl));
  }

  if (token.startsWith("ml_")) {
    const auth = await getAuth();
    const inviteCookie = request.headers
      .get("cookie")
      ?.split(";")
      .map((part) => part.trim())
      .find((part) => part.startsWith("tenant_invite_token="))
      ?.slice("tenant_invite_token=".length);
    const callbackPath = inviteCookie
      ? `/team/invites?token=${encodeURIComponent(decodeURIComponent(inviteCookie))}`
      : "/";
    const verifyUrl = new URL(
      `${env.baseUrl}/api/auth/magic-link/verify`,
    );
    verifyUrl.searchParams.set("token", token);
    verifyUrl.searchParams.set("callbackURL", callbackPath);
    verifyUrl.searchParams.set("errorCallbackURL", "/sign-in");
    const headers = new Headers(request.headers);
    headers.delete("content-type");
    headers.delete("content-length");
    const verifyRequest = new Request(verifyUrl, { method: "GET", headers });
    return auth.handler(verifyRequest);
  }

  const intentId = request.headers
    .get("cookie")
    ?.split(";")
    .map((part) => part.trim())
    .find((part) => part.startsWith(`${SIGNUP_INTENT_COOKIE}=`))
    ?.slice(SIGNUP_INTENT_COOKIE.length + 1);

  const result = await verifySignupEmailToken(token, { intentId });
  if (result.kind === "active" && result.email) {
    const target = new URL("/sign-in", env.baseUrl);
    target.searchParams.set("verified", "1");
    target.searchParams.set("email", result.email);
    return clearIntent(redirect(target));
  }
  if (result.kind === "active" && result.pendingTeamId) {
    const target = new URL("/verify-email", env.baseUrl);
    target.searchParams.set(
      "claim",
      signPendingTeamClaim(result.pendingTeamId, env.encryptionKey),
    );
    return clearIntent(redirect(target));
  }
  if (result.kind === "contact") {
    const target = new URL("/verify-email", env.baseUrl);
    target.searchParams.set("status", "contact_verified");
    return redirect(target);
  }
  if (result.kind === "pending") {
    const target = new URL("/verify-email", env.baseUrl);
    target.searchParams.set("status", "pending");
    return redirect(target);
  }
  if (result.kind === "unavailable") {
    const target = new URL("/verify-email", env.baseUrl);
    target.searchParams.set("status", "unavailable");
    return redirect(target);
  }
  const target = new URL("/verify-email", env.baseUrl);
  target.searchParams.set("error", "invalid");
  return redirect(target);
}
