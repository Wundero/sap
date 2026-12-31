import { NextResponse } from "next/server";
import { readVoiceAsset } from "@/lib/server/voice-assets";

export const dynamic = "force-dynamic";

export async function GET(
  _request: Request,
  context: { params: Promise<{ name: string }> },
) {
  const { name } = await context.params;
  const bytes = await readVoiceAsset(name);
  if (bytes === null) {
    return NextResponse.json({ error: "Voice asset not found" }, { status: 404 });
  }
  const body = new ArrayBuffer(bytes.byteLength);
  new Uint8Array(body).set(bytes);
  return new NextResponse(body, {
    headers: {
      "Content-Type": "application/wasm",
      "Cache-Control": "public, max-age=31536000, immutable",
    },
  });
}
