import type { Metadata } from "next";
import "./globals.css";

export const metadata: Metadata = {
  title: "SAP Admin",
  description: "Control panel for a SAP deployment.",
};

export default function RootLayout({ children }: LayoutProps<"/">) {
  return (
    <html lang="en" className="font-sans">
      <body className="min-h-screen bg-background text-foreground antialiased">
        <main className="mx-auto w-full max-w-5xl px-4 py-8 sm:px-6">
          {children}
        </main>
      </body>
    </html>
  );
}
