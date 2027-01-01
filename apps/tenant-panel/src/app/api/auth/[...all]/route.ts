import { getAuth } from "@/lib/server/auth";

export const dynamic = "force-dynamic";

export async function GET(request: Request): Promise<Response> {
  const auth = await getAuth();
  return auth.handler(request);
}

export async function POST(request: Request): Promise<Response> {
  const auth = await getAuth();
  return auth.handler(request);
}
