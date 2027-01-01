import "server-only";

import type { PanelRole } from "../roles";
import {
  readCredentialMap,
  selectAdminCredential,
} from "./credentials-policy";

export function adminCredentialForRole(role: PanelRole): string {
  return selectAdminCredential(role, readCredentialMap());
}

export function configuredCredentialRoles(): PanelRole[] {
  return Object.keys(readCredentialMap()) as PanelRole[];
}
