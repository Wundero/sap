import type { PanelRole } from "../roles";

export const ADMIN_CREDENTIAL_ENV: Record<PanelRole, string> = {
  viewer: "SAP_ADMIN_CREDENTIAL_VIEWER",
  billing: "SAP_ADMIN_CREDENTIAL_BILLING",
  operator: "SAP_ADMIN_CREDENTIAL_OPERATOR",
  owner: "SAP_ADMIN_CREDENTIAL_OWNER",
};

export class AdminCredentialMissingError extends Error {
  readonly role: PanelRole;

  constructor(role: PanelRole) {
    super(`No SAP admin credential configured for role "${role}"`);
    this.name = "AdminCredentialMissingError";
    this.role = role;
  }
}

export type CredentialMap = Partial<Record<PanelRole, string>>;

export function readCredentialMap(
  source: NodeJS.ProcessEnv = process.env,
): CredentialMap {
  const credentials: CredentialMap = {};
  for (const [role, envName] of Object.entries(ADMIN_CREDENTIAL_ENV) as Array<
    [PanelRole, string]
  >) {
    const value = source[envName]?.trim();
    if (value) credentials[role] = value;
  }
  return credentials;
}

export function selectAdminCredential(
  role: PanelRole,
  credentials: CredentialMap = readCredentialMap(),
): string {
  const credential = credentials[role]?.trim();
  if (!credential) throw new AdminCredentialMissingError(role);
  return credential;
}
