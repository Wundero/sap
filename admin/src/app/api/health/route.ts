import { ping } from "@sap-admin/db";

const DB_TIMEOUT_MS = 2000;

export async function GET() {
  try {
    await Promise.race([
      ping(),
      new Promise<never>((_, reject) =>
        setTimeout(() => reject(new Error("db timeout")), DB_TIMEOUT_MS),
      ),
    ]);
    return Response.json({ status: "ok", timestamp: new Date().toISOString() });
  } catch {
    return Response.json(
      { status: "error", timestamp: new Date().toISOString() },
      { status: 503 },
    );
  }
}
