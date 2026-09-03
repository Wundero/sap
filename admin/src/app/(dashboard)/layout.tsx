import { auth } from "@sap-admin/auth";
import { headers } from "next/headers";
import { redirect } from "next/navigation";

import Header from "@/components/header";

export default async function DashboardLayout({
  children,
}: {
  children: React.ReactNode;
}) {
  const session = await auth.api.getSession({ headers: await headers() });

  if (!session?.user) {
    redirect("/login");
  }

  return (
    <div className="min-h-svh">
      <Header />
      <main className="container mx-auto px-4 py-6">{children}</main>
    </div>
  );
}
