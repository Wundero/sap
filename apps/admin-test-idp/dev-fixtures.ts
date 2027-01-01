import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

export interface DevCredentials {
  privateKey: string;
  certificate: string;
}

/** Generate an ephemeral self-signed key pair for the local test IdP only. */
export function generateDevCredentials(): DevCredentials {
  const directory = mkdtempSync(join(tmpdir(), "sap-admin-test-idp-"));
  const keyPath = join(directory, "dev-test-idp.key");
  const certPath = join(directory, "dev-test-idp.crt");
  try {
    execFileSync(
      "openssl",
      [
        "req",
        "-x509",
        "-newkey",
        "rsa:2048",
        "-nodes",
        "-keyout",
        keyPath,
        "-out",
        certPath,
        "-days",
        "30",
        "-subj",
        "/CN=sap-admin-test-idp",
      ],
      { stdio: "ignore" },
    );
    return {
      privateKey: readFileSync(keyPath, "utf8"),
      certificate: readFileSync(certPath, "utf8"),
    };
  } catch (error) {
    throw new Error(
      "Could not generate test IdP credentials with openssl; install openssl or set IDP_KEY_FILE and IDP_CERT_FILE",
      { cause: error },
    );
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}

/** Load pre-generated test files or generate ephemeral credentials at startup. */
export function loadDevCredentials(): DevCredentials {
  const keyFile = process.env.IDP_KEY_FILE?.trim();
  const certFile = process.env.IDP_CERT_FILE?.trim();
  if (keyFile && certFile) {
    return {
      privateKey: readFileSync(keyFile, "utf8"),
      certificate: readFileSync(certFile, "utf8"),
    };
  }
  return generateDevCredentials();
}
