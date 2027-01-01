export const PANEL_ROLES = ["viewer", "billing", "operator", "owner"] as const;
export type PanelRole = (typeof PANEL_ROLES)[number];

export const ADMIN_SCOPES = [
  "read_only",
  "billing",
  "tenants",
  "settings",
  "full",
] as const;
export type AdminScope = (typeof ADMIN_SCOPES)[number];

export const ROLE_SCOPES: Record<PanelRole, readonly AdminScope[]> = {
  viewer: ["read_only"],
  billing: ["read_only", "billing"],
  operator: ["read_only", "tenants", "settings"],
  owner: ["full"],
};

export const ROLE_RANK: Record<PanelRole, number> = {
  viewer: 1,
  billing: 2,
  operator: 3,
  owner: 4,
};

export function isPanelRole(value: string): value is PanelRole {
  return (PANEL_ROLES as readonly string[]).includes(value);
}

export function highestRole(
  roles: readonly (PanelRole | null | undefined)[],
): PanelRole | null {
  let best: PanelRole | null = null;
  for (const role of roles) {
    if (!role) continue;
    if (best === null || ROLE_RANK[role] > ROLE_RANK[best]) best = role;
  }
  return best;
}

export function scopesForRole(role: PanelRole): readonly AdminScope[] {
  return ROLE_SCOPES[role];
}
