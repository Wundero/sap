import { z } from "zod";

const webSchema = z.object({
  NEXT_PUBLIC_APP_URL: z
    .string()
    .min(1)
    .default("http://localhost:3001"),
});

export const env = webSchema.parse({});

export type WebEnv = typeof env;
