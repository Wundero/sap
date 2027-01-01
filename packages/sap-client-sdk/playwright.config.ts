import { defineConfig, devices } from "@playwright/test";
import { existsSync } from "node:fs";
import { join } from "node:path";

const PORT = 4000;
const BASE_URL = `http://localhost:${PORT}`;

/**
 * Minimal CI images ship the Chromium binary but not its X11/ATK/ALSA runtime
 * libraries. If a pre-extracted set exists (`SAP_CHROMIUM_LIBS` env var, or a
 * `/tmp/chromium-deps` directory), prepend its library dirs to
 * `LD_LIBRARY_PATH` so Chromium can launch. No-op on hosts with system libs.
 */
function applyChromiumLibraryPath(): void {
  const candidates = [process.env.SAP_CHROMIUM_LIBS, "/tmp/chromium-deps"].filter(
    (p): p is string => typeof p === "string" && p.length > 0,
  );
  const found = candidates.find((p) => existsSync(join(p, "usr", "lib", "x86_64-linux-gnu")));
  if (found === undefined) return;
  const extra = [
    join(found, "usr", "lib", "x86_64-linux-gnu"),
    join(found, "lib", "x86_64-linux-gnu"),
    join(found, "usr", "lib"),
    join(found, "lib"),
  ];
  process.env.LD_LIBRARY_PATH = [...extra, process.env.LD_LIBRARY_PATH ?? ""].filter(Boolean).join(":");
}

applyChromiumLibraryPath();

/**
 * Browser compatibility-matrix suite for the SAP client SDK.
 *
 * Chromium runs the full suite. Firefox and WebKit run the recordings
 * end-to-end suite, which avoids MediaRecorder and exercises WebSocket,
 * fetch, crypto, durable storage, event observation, and local providers.
 */
export default defineConfig({
  testDir: "./tests/browser",
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: 0,
  reporter: [["list"]],
  timeout: 30_000,
  expect: { timeout: 10_000 },
  use: {
    baseURL: BASE_URL,
    trace: "retain-on-failure",
  },
  projects: [
    {
      name: "chromium",
      use: {
        ...devices["Desktop Chrome"],
        // A real microphone is unavailable in headless CI. These flags let
        // `getUserMedia` succeed with a synthetic device; the tests themselves
        // prefer a WebAudio-derived fake stream so they never depend on device
        // enumeration (see COMPAT.md "capture approach"). `--no-sandbox` is
        // required on Ubuntu 24.04 (unprivileged user namespaces disabled).
        launchOptions: {
          args: [
            "--no-sandbox",
            "--autoplay-policy=no-user-gesture-required",
            "--use-fake-ui-for-media-stream",
            "--use-fake-device-for-media-stream",
          ],
        },
        permissions: ["microphone"],
      },
    },
    {
      name: "firefox",
      testMatch: ["**/recordings.spec.ts", "**/direct-assets.spec.ts", "**/local.spec.ts"],
      use: { ...devices["Desktop Firefox"] },
    },
    {
      name: "webkit",
      testMatch: ["**/recordings.spec.ts", "**/direct-assets.spec.ts", "**/local.spec.ts"],
      use: { ...devices["Desktop Safari"] },
    },
  ],
  webServer: {
    command: "bun run ./tests/browser/mock-server.ts",
    url: `${BASE_URL}/__health`,
    reuseExistingServer: !process.env.CI,
    timeout: 60_000,
  },
});
