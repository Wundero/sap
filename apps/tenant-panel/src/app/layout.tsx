import type { Metadata } from "next";
import Link from "next/link";
import { panelConfig, panelThemeStyle } from "@/config/panel";
import "./globals.css";

export const metadata: Metadata = {
  title: panelConfig.name,
  description: `Tenant control panel for ${panelConfig.name}.`,
};

export default function RootLayout({ children }: LayoutProps<"/">) {
  return (
    <html lang="en" className="font-sans">
      <body
        className="min-h-screen bg-background text-foreground antialiased"
        style={panelThemeStyle()}
      >
        <header className="border-b border-border bg-card">
          <div className="mx-auto flex w-full max-w-5xl flex-wrap items-center justify-between gap-4 px-4 py-3 sm:px-6">
            <Link href="/" className="flex items-center gap-2 font-semibold">
              {panelConfig.logoUrl ? (
                // eslint-disable-next-line @next/next/no-img-element
                <img
                  src={panelConfig.logoUrl}
                  alt=""
                  className="h-7 w-7 rounded object-contain"
                />
              ) : (
                <span className="flex h-7 w-7 items-center justify-center rounded bg-primary text-xs font-bold text-primary-foreground">
                  {panelConfig.shortName.slice(0, 2)}
                </span>
              )}
              <span>{panelConfig.name}</span>
            </Link>
            <nav aria-label="Primary" className="flex items-center gap-4 text-sm">
              {panelConfig.nav.map((item) => (
                <Link
                  key={item.href}
                  href={item.href}
                  className="text-muted-foreground hover:text-foreground"
                >
                  {item.label}
                </Link>
              ))}
            </nav>
          </div>
        </header>
        <main className="mx-auto w-full max-w-5xl px-4 py-8 sm:px-6">
          {children}
        </main>
        <footer className="mx-auto flex w-full max-w-5xl flex-wrap gap-4 px-4 pb-8 text-xs text-muted-foreground sm:px-6">
          {Object.entries(panelConfig.links).map(([label, href]) =>
            href ? (
              <a key={label} href={href} className="underline-offset-4 hover:underline">
                {label}
              </a>
            ) : null,
          )}
        </footer>
      </body>
    </html>
  );
}
