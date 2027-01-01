import { NextResponse } from "next/server";
import { readTenantEnv } from "@/lib/server/env";
import { assertSameOrigin } from "@/lib/server/origin";
import { recoverSignup, SignupError } from "@/lib/server/signup";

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
  let body: { email?: unknown };
  try {
    body = (await request.json()) as typeof body;
  } catch {
    return NextResponse.json(
      { accepted: false, error: "Invalid request" },
      { status: 400 },
    );
  }
  try {
    const result = await recoverSignup({
      email: typeof body.email === "string" ? body.email : "",
    });
    return NextResponse.json(result, { status: 202 });
  } catch (error) {
    if (error instanceof SignupError) {
      return NextResponse.json(
        { accepted: false, error: error.message },
        { status: 400 },
      );
    }
    return NextResponse.json(
      { accepted: false, error: "Recovery failed" },
      { status: 502 },
    );
  }
}
