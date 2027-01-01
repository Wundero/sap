import { NextResponse } from "next/server";
import { resolvePanelSession } from "@/lib/server/session";

export const dynamic = "force-dynamic";

export async function GET(request: Request) {
  const state = await resolvePanelSession(request.headers);
  const headers = { "Cache-Control": "no-store" };
  if (state.status === "unauthenticated") {
    return NextResponse.json({ status: "unauthenticated" }, { status: 401, headers });
  }
  if (state.status === "denied") {
    return NextResponse.json(
      {
        status: "denied",
        reason: state.reason,
        user: { email: state.user.email, name: state.user.name },
      },
      { status: 403, headers },
    );
  }
  return NextResponse.json(
    {
      status: "authorized",
      role: state.role,
      scopes: state.scopes,
      subject: state.subject,
      issuer: state.issuer,
      user: {
        id: state.user.id,
        email: state.user.email,
        name: state.user.name,
      },
      session: {
        createdAt: state.session.createdAt.toISOString(),
        expiresAt: state.session.expiresAt.toISOString(),
      },
    },
    { headers },
  );
}
