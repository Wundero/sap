import { NextResponse } from "next/server";
import { getDb } from "@/lib/server/db";
import { resolveSession } from "@/lib/server/session";
import { listTeamsForUser } from "@/lib/server/teams";

export const dynamic = "force-dynamic";

export async function GET(request: Request) {
  const headers = { "Cache-Control": "no-store" };
  const user = await resolveSession(request.headers);
  if (!user) {
    return NextResponse.json(
      { status: "unauthenticated" },
      { status: 401, headers },
    );
  }
  const teams = await listTeamsForUser(getDb(), user.id);
  return NextResponse.json(
    {
      status: "authenticated",
      user: { id: user.id, email: user.email, name: user.name },
      teams,
    },
    { headers },
  );
}
