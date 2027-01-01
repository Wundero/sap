import { NextResponse } from "next/server";
import { readTenantEnv } from "@/lib/server/env";
import { SIGNUP_INTENT_COOKIE } from "@/lib/server/cookies";
import { assertSameOrigin } from "@/lib/server/origin";
import { SignupError, startSignup } from "@/lib/server/signup";

export const dynamic = "force-dynamic";

export async function POST(request: Request) {
  const env = readTenantEnv();
  try {
    assertSameOrigin(request, env.baseUrl);
  } catch {
    return NextResponse.json(
      { accepted: false, error: "Cross-site request rejected" },
      { status: 403 },
    );
  }
  let body: { tenantName?: unknown; email?: unknown; inviteToken?: unknown };
  try {
    body = (await request.json()) as typeof body;
  } catch {
    return NextResponse.json(
      { accepted: false, error: "Invalid request" },
      { status: 400 },
    );
  }
  try {
    const result = await startSignup({
      tenantName: typeof body.tenantName === "string" ? body.tenantName : "",
      email: typeof body.email === "string" ? body.email : "",
      inviteToken: typeof body.inviteToken === "string" ? body.inviteToken : null,
    });
    const response = NextResponse.json({ accepted: true }, { status: 202 });
    response.cookies.set(SIGNUP_INTENT_COOKIE, result.intentId, {
      httpOnly: true,
      sameSite: "lax",
      secure: env.cookieSecure,
      path: "/",
      maxAge: 3600,
    });
    return response;
  } catch (error) {
    if (error instanceof SignupError) {
      return NextResponse.json(
        { accepted: false, error: error.message },
        { status: error.code === "signup_closed" ? 403 : 400 },
      );
    }
    return NextResponse.json(
      { accepted: false, error: "Sign-up failed" },
      { status: 502 },
    );
  }
}
