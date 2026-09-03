import { createAuthClient } from "better-auth/react";

export const authClient = createAuthClient({});

export type AuthSessionUser = typeof authClient.$Infer.Session.user & {
  role?: string;
};
