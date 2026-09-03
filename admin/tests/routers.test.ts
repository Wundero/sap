import { describe, expect, test } from "bun:test";

import { appRouter } from "@sap-admin/api/routers/index";
import { createCallerFactory } from "@sap-admin/api/trpc";
import type { Context } from "@sap-admin/api/context";
import { db } from "@sap-admin/db";
import { serviceConfig } from "@sap-admin/db/schema";
import { eq } from "drizzle-orm";
import { TRPCError } from "@trpc/server";

const createCaller = createCallerFactory(appRouter);

const now = new Date();

const adminUser = {
  id: "u-admin",
  name: "Admin",
  email: "admin@test.local",
  emailVerified: true,
  image: null,
  role: "admin",
  createdAt: now,
  updatedAt: now,
};

const normalUser = {
  ...adminUser,
  id: "u-user",
  email: "user@test.local",
  role: "user",
};

function makeContext(user: Context["user"]): Context {
  return {
    db,
    user,
    session: null,
  };
}

describe("auth guards", () => {
  test("privateData rejects unauthenticated", async () => {
    const caller = createCaller(makeContext(null));
    expect(caller.privateData()).rejects.toBeInstanceOf(TRPCError);
    await expect(caller.privateData()).rejects.toMatchObject({
      code: "UNAUTHORIZED",
    });
  });

  test("config.set rejects non-admin", async () => {
    const caller = createCaller(makeContext(normalUser as Context["user"]));
    await expect(
      caller.config.set({ key: "test.reject", value: 1 }),
    ).rejects.toMatchObject({ code: "FORBIDDEN" });
  });
});

describe("config router", () => {
  test("admin can upsert and read back a value", async () => {
    const caller = createCaller(makeContext(adminUser as Context["user"]));
    const key = `test.config.${Date.now()}`;

    await caller.config.set({ key, value: { threshold: 0.42 } });

    const got = await caller.config.get({ key });
    expect(got?.key).toBe(key);
    expect((got?.value as { threshold: number }).threshold).toBe(0.42);

    await caller.config.set({ key, value: { threshold: 0.99 } });
    const updated = await caller.config.get({ key });
    expect((updated?.value as { threshold: number }).threshold).toBe(0.99);

    await db.delete(serviceConfig).where(eq(serviceConfig.key, key));
  });

  test("getAll returns an array", async () => {
    const caller = createCaller(makeContext(adminUser as Context["user"]));
    const all = await caller.config.getAll();
    expect(Array.isArray(all)).toBe(true);
  });
});

describe("jobs router", () => {
  test("list returns paginated shape", async () => {
    const caller = createCaller(makeContext(normalUser as Context["user"]));
    const result = await caller.jobs.list({ limit: 10, offset: 0 });
    expect(result).toHaveProperty("items");
    expect(result).toHaveProperty("total");
    expect(Array.isArray(result.items)).toBe(true);
  });
});
