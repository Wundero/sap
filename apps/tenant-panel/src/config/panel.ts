import type { CSSProperties } from "react";

export interface PanelConfig {
  name: string;
  shortName: string;
  logoUrl: string | null;
  colors: {
    primary: string;
    background: string;
    foreground: string;
    muted: string;
  };
  links: {
    docs?: string;
    support?: string;
    privacy?: string;
    terms?: string;
  };
  nav: Array<{ href: string; label: string }>;
  teamNav: Array<{ slug: string; label: string }>;
}

export const panelConfig: PanelConfig = {
  name: "SAP Tenant Panel",
  shortName: "SAP",
  logoUrl: null,
  colors: {
    primary: "#0f766e",
    background: "#f8fafc",
    foreground: "#111827",
    muted: "#64748b",
  },
  links: {
    docs: "https://github.com/Wundero/sap/tree/main/docs",
    support: "mailto:support@example.invalid",
  },
  nav: [
    { href: "/", label: "Teams" },
    { href: "/quick-start", label: "Quick start" },
  ],
  teamNav: [
    { slug: "apps", label: "Apps" },
    { slug: "budget", label: "Budget" },
    { slug: "contacts", label: "Contacts" },
    { slug: "usage", label: "Usage & costs" },
  ],
};

export function panelThemeStyle(config: PanelConfig = panelConfig): CSSProperties {
  return {
    "--background": config.colors.background,
    "--foreground": config.colors.foreground,
    "--primary": config.colors.primary,
    "--primary-foreground": "#ffffff",
    "--ring": config.colors.primary,
    "--muted-foreground": config.colors.muted,
  } as CSSProperties;
}
