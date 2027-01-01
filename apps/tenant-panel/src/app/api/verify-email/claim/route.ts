import { NextResponse } from "next/server";
import { getDb } from "@/lib/server/db";
import { readTenantEnv } from "@/lib/server/env";
import { assertSameOrigin } from "@/lib/server/origin";
import { claimPendingTeam, SignupError, verifyPendingTeamClaim } from "@/lib/server/signup";

export const dynamic = "force-dynamic";

export async function POST(request: Request) {
  const env = readTenantEnv();
  try {
    assertSameOrigin(request, env.baseUrl);
  } catch {
    return NextResponse.json({ error: "Cross-site request rejected" }, { status: 403 });
  }
  const form = await request.formData();
  const claim = String(form.get("claim_token") ?? "").trim();
  const pendingTeamId = verifyPendingTeamClaim(claim, env.encryptionKey);
  if (!pendingTeamId) {
    const target = new URL("/verify-email", env.baseUrl);
    target.searchParams.set("error", "invalid");
    return NextResponse.redirect(target, 303);
  }
  const email = String(form.get("email") ?? "").trim();
  const tenantName = String(form.get("tenantName") ?? "").trim();
  try {
    const result = await claimPendingTeam(getDb(), {
      pendingTeamId,
      email,
      tenantName: tenantName || null,
    });
    const target = new URL("/sign-in", env.baseUrl);
    target.searchParams.set("verified", "1");
    target.searchParams.set("email", result.email);
    return NextResponse.redirect(target, 303);
  } catch (error) {
    const target = new URL("/verify-email", env.baseUrl);
    if (error instanceof SignupError) {
      target.searchParams.set("error", "invalid");
    } else {
      target.searchParams.set("error", "failed");
    }
    return NextResponse.redirect(target, 303);
  }
}
