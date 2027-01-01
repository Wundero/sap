import { browserTestCredentials, fakeSapPort } from "./credentials";
import {
  handleFakeOperations,
  resetFakeOperations,
} from "./fake-sap-operations";

const IDS = {
  tenant: "11111111-1111-1111-1111-111111111111",
  otherTenant: "22222222-2222-2222-2222-222222222222",
  emptyTenant: "00000000-0000-0000-0000-000000000000",
  app: "33333333-3333-3333-3333-333333333333",
  user: "44444444-4444-4444-4444-444444444444",
  recording: "55555555-5555-5555-5555-555555555555",
  session: "66666666-6666-6666-6666-666666666666",
  job: "77777777-7777-7777-7777-777777777777",
  actor: "88888888-8888-8888-8888-888888888888",
  key: "99999999-9999-9999-9999-999999999999",
};

const SENTINELS = {
  tenantName: "Secret Tenant Name",
  appName: "Secret App Name",
  userReference: "secret-user-reference",
  transcript: "secret transcript content",
  audio: "https://audio.example.test/secret-audio",
  draftHint: "secret draft hint",
  reason: "secret free text reason",
  email: "patient-secret@example.test",
};

type Role = keyof typeof browserTestCredentials;
const expectedActors: Record<Role, string> = {
  viewer: "viewer-1",
  billing: "billing-1",
  operator: "operator-1",
  owner: "owner-1",
};

interface SeenRequest {
  path: string;
  query: string;
  role: Role | null;
  actor: string | null;
  authorized: boolean;
}

const seen: SeenRequest[] = [];

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "content-type": "application/json", "cache-control": "no-store" },
  });
}

function csv(filename: string, text: string): Response {
  return new Response(text, {
    status: 200,
    headers: {
      "content-type": "text/csv; charset=utf-8",
      "content-disposition": `attachment; filename="${filename}"`,
      "cache-control": "no-store",
    },
  });
}

function indicators(overrides: Record<string, unknown> = {}) {
  return {
    estimated: true,
    unpriced: true,
    settling: true,
    estimated_records: 2,
    unpriced_records: 1,
    provisional_records: 1,
    ...overrides,
  };
}

function sentinelFields() {
  return {
    name: SENTINELS.tenantName,
    tenant_name: SENTINELS.tenantName,
    app_name: SENTINELS.appName,
    user_reference: SENTINELS.userReference,
    transcript: SENTINELS.transcript,
    audio_url: SENTINELS.audio,
    draft_hints: [SENTINELS.draftHint],
    reason: SENTINELS.reason,
    email: SENTINELS.email,
  };
}

function emptyResult(kind: string) {
  if (kind === "usage") {
    return {
      from: null,
      to: null,
      step: "day",
      group_by: [],
      rows: [],
      next_cursor: null,
      indicators: indicators({
        estimated: false,
        unpriced: false,
        settling: false,
        estimated_records: 0,
        unpriced_records: 0,
        provisional_records: 0,
      }),
    };
  }
  const zeroTotals = {
    raw_cost_usd: "0",
    markup_usd: "0",
    tenant_price_usd: "0",
    attributed_raw_cost_usd: "0",
    overhead_raw_cost_usd: "0",
    idle_raw_cost_usd: "0",
    record_count: 0,
    unpriced_records: 0,
    provisional_records: 0,
    estimated_records: 0,
  };
  const zeroIndicators = indicators({
    estimated: false,
    unpriced: false,
    settling: false,
    estimated_records: 0,
    unpriced_records: 0,
    provisional_records: 0,
  });
  if (kind === "costs") {
    return {
      from: null,
      to: null,
      step: "day",
      group_by: [],
      rows: [],
      next_cursor: null,
      totals: zeroTotals,
      indicators: zeroIndicators,
    };
  }
  if (kind === "machines") {
    return {
      from: null,
      to: null,
      rows: [],
      next_cursor: null,
      totals: zeroTotals,
      indicators: zeroIndicators,
    };
  }
  if (kind === "overhead") {
    return {
      from: null,
      to: null,
      rows: [],
      next_cursor: null,
      totals: zeroTotals,
      indicators: zeroIndicators,
    };
  }
  return { items: [], next_cursor: null };
}

const server = Bun.serve({
  port: fakeSapPort,
  hostname: "127.0.0.1",
  async fetch(request) {
    const url = new URL(request.url);
    if (url.pathname === "/__health") return json({ status: "ok" });
    if (url.pathname === "/__seen") return json({ requests: seen.slice(-50) });
    if (url.pathname === "/__reset") {
      seen.length = 0;
      resetFakeOperations();
      return json({ reset: true });
    }

    const authorization = request.headers.get("authorization");
    const actor = request.headers.get("x-sap-actor");
    let role: Role | null = null;
    for (const candidate of Object.keys(browserTestCredentials) as Role[]) {
      if (authorization === `Bearer ${browserTestCredentials[candidate]}`) {
        role = candidate;
      }
    }
    const authorized = role !== null && actor === expectedActors[role];
    if (url.pathname.startsWith("/__")) return json({ error: "unknown" }, 404);
    seen.push({
      path: url.pathname,
      query: url.search,
      role,
      actor,
      authorized,
    });
    if (!authorized) return json({ error: "forbidden" }, 403);

    const query = url.searchParams;
    if (query.get("from") === "invalid" || query.get("after") === "invalid") {
      return json({ error: "invalid_timestamp" }, 400);
    }
    const tenantFilter = query.get("tenant_id");

    if (url.pathname === "/v1/admin/usage") {
      if (query.get("format") === "csv") {
        return csv(
          "admin-usage.csv",
          "bucket_start,tenant_id,app_id,user_id,recording_id,model,machine,resource_type,operation,dimension,billable,overhead_cause,amount,measured_amount,estimated_amount,record_count,estimated\n" +
            `2026-03-01T00:00:00Z,${IDS.tenant},${IDS.app},${IDS.user},${IDS.recording},whisper-large,gpu-1,gpu_seconds,transcribe,gpu_seconds,true,,31.5,20,11.5,12,true\n`,
        );
      }
      if (tenantFilter === IDS.emptyTenant || query.get("action") === "missing") {
        return json(emptyResult("usage"));
      }
      const cursor = query.get("cursor");
      return json({
        from: query.get("from"),
        to: query.get("to"),
        step: query.get("step") ?? "day",
        group_by: query.getAll("group_by"),
        rows: [
          {
            bucket_start: cursor ? "2026-03-02T00:00:00Z" : "2026-03-01T00:00:00Z",
            tenant_id: IDS.tenant,
            app_id: IDS.app,
            user_id: IDS.user,
            recording_id: IDS.recording,
            model: "whisper-large",
            machine: "gpu-1",
            resource_type: "gpu_seconds",
            operation: "transcribe",
            dimension: "gpu_seconds",
            billable: true,
            overhead_cause: null,
            amount: cursor ? 4 : 31.5,
            measured_amount: cursor ? 4 : 20,
            estimated_amount: cursor ? 0 : 11.5,
            record_count: cursor ? 1 : 12,
            estimated: !cursor,
            ...sentinelFields(),
          },
        ],
        next_cursor: cursor ? null : "usage-cursor-1",
        indicators: indicators({
          unpriced: false,
          unpriced_records: 0,
          provisional_records: 0,
        }),
        ...sentinelFields(),
      });
    }

    if (url.pathname === "/v1/admin/costs") {
      if (query.get("format") === "csv") {
        return csv(
          "admin-costs.csv",
          "bucket_start,tenant_id,app_id,user_id,recording_id,model,machine,resource_type,category,billing_class,overhead_cause,operation,dimension,raw_cost_usd,markup_usd,tenant_price_usd,attributed_raw_cost_usd,overhead_raw_cost_usd,idle_raw_cost_usd,record_count,unpriced_records,provisional_records,estimated_records,estimated,unpriced,settling\n" +
            `2026-03-01T00:00:00Z,${IDS.tenant},${IDS.app},${IDS.user},${IDS.recording},whisper-large,gpu-1,gpu_seconds,gpu,attributed,,transcribe,gpu_seconds,8.0000,0.8000,8.8000,8.0000,0.0000,0.0000,12,0,0,2,true,false,false\n`,
        );
      }
      if (tenantFilter === IDS.emptyTenant) return json(emptyResult("costs"));
      const cursor = query.get("cursor");
      const groups = query.getAll("group_by");
      const trend = groups.includes("cause") || groups.includes("overhead_cause");
      if (trend) {
        return json({
          from: query.get("from"),
          to: query.get("to"),
          step: query.get("step") ?? "day",
          group_by: ["overhead_cause", "billing_class"],
          rows: [
            {
              bucket_start: "2026-03-01T00:00:00Z",
              tenant_id: null,
              app_id: null,
              user_id: null,
              recording_id: null,
              model: null,
              machine: null,
              resource_type: null,
              category: null,
              billing_class: "overhead",
              overhead_cause: "shadow_model",
              operation: null,
              dimension: null,
              raw_cost_usd: "2.0000",
              markup_usd: "0.0000",
              tenant_price_usd: "0.0000",
              attributed_raw_cost_usd: "0.0000",
              overhead_raw_cost_usd: "2.0000",
              idle_raw_cost_usd: "0.0000",
              record_count: 3,
              unpriced_records: 1,
              provisional_records: 1,
              estimated_records: 0,
              estimated: false,
              unpriced: true,
              settling: true,
              ...sentinelFields(),
            },
            {
              bucket_start: "2026-03-01T00:00:00Z",
              tenant_id: null,
              app_id: null,
              user_id: null,
              recording_id: null,
              model: null,
              machine: null,
              resource_type: null,
              category: null,
              billing_class: "idle",
              overhead_cause: null,
              operation: null,
              dimension: null,
              raw_cost_usd: "2.3400",
              markup_usd: "0.0000",
              tenant_price_usd: "0.0000",
              attributed_raw_cost_usd: "0.0000",
              overhead_raw_cost_usd: "0.0000",
              idle_raw_cost_usd: "2.3400",
              record_count: 6,
              unpriced_records: 0,
              provisional_records: 0,
              estimated_records: 1,
              estimated: true,
              unpriced: false,
              settling: false,
              ...sentinelFields(),
            },
            {
              bucket_start: "2026-03-01T00:00:00Z",
              tenant_id: IDS.tenant,
              app_id: IDS.app,
              user_id: IDS.user,
              recording_id: IDS.recording,
              model: "whisper-large",
              machine: "gpu-1",
              resource_type: "gpu_seconds",
              category: "gpu",
              billing_class: "attributed",
              overhead_cause: null,
              operation: "transcribe",
              dimension: "gpu_seconds",
              raw_cost_usd: "8.0000",
              markup_usd: "0.8000",
              tenant_price_usd: "8.8000",
              attributed_raw_cost_usd: "8.0000",
              overhead_raw_cost_usd: "0.0000",
              idle_raw_cost_usd: "0.0000",
              record_count: 12,
              unpriced_records: 0,
              provisional_records: 0,
              estimated_records: 2,
              estimated: true,
              unpriced: false,
              settling: false,
              ...sentinelFields(),
            },
          ],
          next_cursor: null,
          totals: {
            raw_cost_usd: "12.3400",
            markup_usd: "0.8000",
            tenant_price_usd: "8.8000",
            attributed_raw_cost_usd: "8.0000",
            overhead_raw_cost_usd: "2.0000",
            idle_raw_cost_usd: "2.3400",
            record_count: 21,
            unpriced_records: 1,
            provisional_records: 1,
            estimated_records: 3,
          },
          indicators: indicators({ estimated_records: 3 }),
          ...sentinelFields(),
        });
      }
      return json({
        from: query.get("from"),
        to: query.get("to"),
        step: query.get("step") ?? "day",
        group_by: groups,
        rows: [
          {
            bucket_start: cursor ? "2026-03-02T00:00:00Z" : "2026-03-01T00:00:00Z",
            tenant_id: IDS.tenant,
            app_id: IDS.app,
            user_id: IDS.user,
            recording_id: IDS.recording,
            model: "whisper-large",
            machine: "gpu-1",
            resource_type: "gpu_seconds",
            category: "gpu",
            billing_class: "attributed",
            overhead_cause: null,
            operation: "transcribe",
            dimension: "gpu_seconds",
            raw_cost_usd: cursor ? "1.0000" : "8.0000",
            markup_usd: "0.8000",
            tenant_price_usd: cursor ? "1.0000" : "8.8000",
            attributed_raw_cost_usd: "8.0000",
            overhead_raw_cost_usd: "0.0000",
            idle_raw_cost_usd: "0.0000",
            record_count: 12,
            unpriced_records: 0,
            provisional_records: 0,
            estimated_records: 2,
            estimated: true,
            unpriced: false,
            settling: false,
            ...sentinelFields(),
          },
          {
            bucket_start: "2026-03-01T00:00:00Z",
            tenant_id: null,
            app_id: null,
            user_id: null,
            recording_id: null,
            model: null,
            machine: "gpu-1",
            resource_type: null,
            category: "gpu",
            billing_class: "overhead",
            overhead_cause: "shadow_model",
            operation: null,
            dimension: null,
            raw_cost_usd: "2.0000",
            markup_usd: "0.0000",
            tenant_price_usd: "0.0000",
            attributed_raw_cost_usd: "0.0000",
            overhead_raw_cost_usd: "2.0000",
            idle_raw_cost_usd: "0.0000",
            record_count: 3,
            unpriced_records: 1,
            provisional_records: 1,
            estimated_records: 0,
            estimated: false,
            unpriced: true,
            settling: true,
            ...sentinelFields(),
          },
          {
            bucket_start: "2026-03-01T00:00:00Z",
            tenant_id: null,
            app_id: null,
            user_id: null,
            recording_id: null,
            model: null,
            machine: "gpu-1",
            resource_type: null,
            category: "gpu",
            billing_class: "idle",
            overhead_cause: null,
            operation: null,
            dimension: null,
            raw_cost_usd: "2.3400",
            markup_usd: "0.0000",
            tenant_price_usd: "0.0000",
            attributed_raw_cost_usd: "0.0000",
            overhead_raw_cost_usd: "0.0000",
            idle_raw_cost_usd: "2.3400",
            record_count: 6,
            unpriced_records: 0,
            provisional_records: 0,
            estimated_records: 0,
            estimated: false,
            unpriced: false,
            settling: false,
            ...sentinelFields(),
          },
        ],
        next_cursor: cursor ? null : "costs-cursor-1",
        totals: {
          raw_cost_usd: "12.3400",
          markup_usd: "0.8000",
          tenant_price_usd: "8.8000",
          attributed_raw_cost_usd: "8.0000",
          overhead_raw_cost_usd: "2.0000",
          idle_raw_cost_usd: "2.3400",
          record_count: 21,
          unpriced_records: 1,
          provisional_records: 1,
          estimated_records: 2,
        },
        indicators: indicators(),
        ...sentinelFields(),
      });
    }

    if (url.pathname === "/v1/admin/costs/overhead") {
      if (query.get("format") === "csv") {
        return csv(
          "admin-overhead.csv",
          "cause,tenant_id,raw_cost_usd,markup_usd,tenant_price_usd,record_count,unpriced_records,provisional_records,estimated_records,estimated,unpriced,settling\n" +
            `failed_attempt,${IDS.tenant},1.2000,0.0000,0.0000,2,0,0,1,true,false,false\n`,
        );
      }
      if (tenantFilter === IDS.emptyTenant) return json(emptyResult("overhead"));
      const cursor = query.get("cursor");
      return json({
        from: query.get("from"),
        to: query.get("to"),
        rows: [
          {
            cause: cursor ? "email" : "failed_attempt",
            tenant_id: cursor ? null : IDS.tenant,
            raw_cost_usd: cursor ? "0.1000" : "1.2000",
            markup_usd: "0.0000",
            tenant_price_usd: "0.0000",
            record_count: 2,
            unpriced_records: 0,
            provisional_records: 0,
            estimated_records: 1,
            estimated: true,
            unpriced: false,
            settling: false,
            ...sentinelFields(),
          },
          {
            cause: "shadow_model",
            tenant_id: null,
            raw_cost_usd: "2.0000",
            markup_usd: "0.0000",
            tenant_price_usd: "0.0000",
            record_count: 3,
            unpriced_records: 1,
            provisional_records: 1,
            estimated_records: 0,
            estimated: false,
            unpriced: true,
            settling: true,
            ...sentinelFields(),
          },
          {
            cause: "idle",
            tenant_id: null,
            raw_cost_usd: "2.3400",
            markup_usd: "0.0000",
            tenant_price_usd: "0.0000",
            record_count: 6,
            unpriced_records: 0,
            provisional_records: 0,
            estimated_records: 0,
            estimated: false,
            unpriced: false,
            settling: false,
            ...sentinelFields(),
          },
        ],
        next_cursor: cursor ? null : "overhead-cursor-1",
        totals: {
          raw_cost_usd: "5.6400",
          markup_usd: "0.0000",
          tenant_price_usd: "0.0000",
          attributed_raw_cost_usd: "0.0000",
          overhead_raw_cost_usd: "3.3000",
          idle_raw_cost_usd: "2.3400",
          record_count: 11,
          unpriced_records: 1,
          provisional_records: 1,
          estimated_records: 1,
        },
        indicators: indicators(),
        ...sentinelFields(),
      });
    }

    if (url.pathname === "/v1/admin/performance") {
      return json({
        from: query.get("from"),
        to: query.get("to"),
        step: query.get("step"),
        throughput: [
          {
            bucket_start: query.get("step") ? "2026-05-01T12:00:00Z" : null,
            metric: "sap.jobs.completed",
            service_name: "sap-server",
            service_role: "worker",
            operation: "transcribe",
            model: "whisper-large",
            queue: "default",
            work_kind: "transcribe",
            route: null,
            count: 5,
            total: 5,
            average: 1,
            ...sentinelFields(),
          },
        ],
        latency: [
          {
            bucket_start: query.get("step") ? "2026-05-01T12:00:00Z" : null,
            metric: "http.server.request.duration",
            service_name: "sap-server",
            service_role: "api",
            operation: "createJob",
            model: null,
            queue: null,
            work_kind: null,
            route: "/v1/jobs",
            stage: null,
            status: "200",
            count: 4,
            average_seconds: 0.2,
            p50_seconds: 0.15,
            p90_seconds: 0.4,
            p95_seconds: 0.5,
            p99_seconds: 0.6,
            max_seconds: 0.62,
            ...sentinelFields(),
          },
        ],
        queue_delay: [
          {
            bucket_start: query.get("step") ? "2026-05-01T12:00:00Z" : null,
            metric: "sap.jobs.queue.age",
            service_name: "sap-server",
            service_role: "worker",
            operation: null,
            model: null,
            queue: "default",
            work_kind: "transcribe",
            route: null,
            stage: null,
            status: null,
            count: 3,
            average_seconds: 1.5,
            p50_seconds: 1,
            p90_seconds: 2,
            p95_seconds: 2.5,
            p99_seconds: 3,
            max_seconds: 3,
            ...sentinelFields(),
          },
        ],
        errors: [
          {
            bucket_start: query.get("step") ? "2026-05-01T12:00:00Z" : null,
            metric: "sap.api.errors",
            service_name: "sap-server",
            service_role: "api",
            operation: null,
            model: null,
            queue: null,
            work_kind: null,
            route: "/v1/jobs",
            method: "POST",
            status_code: "500",
            error_type: "internal",
            count: 2,
            ...sentinelFields(),
          },
        ],
        capacity: {
          queues: [
            {
              queue: "default",
              work_kind: "transcribe",
              pending: 2,
              leased: 1,
              oldest_pending_seconds: 4,
            },
          ],
          machines: [
            {
              machine_id: "gpu-1",
              service_name: "sap-server",
              service_role: "worker",
              instance_type: "g5.xlarge",
              uptime_seconds: 3600,
              gpu_device_share: 1,
              cpu_count: 4,
              memory_bytes: 17179869184,
              gpu_count: 1,
              gpu_memory_mb: 24576,
              ...sentinelFields(),
            },
          ],
          active_workers: 2,
          active_leases: 3,
        },
        indicators: indicators({
          estimated: false,
          unpriced: false,
          estimated_records: 0,
          unpriced_records: 0,
          provisional_records: 0,
          settling: true,
        }),
        ...sentinelFields(),
      });
    }

    if (url.pathname === "/v1/admin/costs/machines") {
      if (query.get("format") === "csv") {
        return csv(
          "admin-machine-costs.csv",
          "machine,attributed_seconds,idle_seconds,uptime_seconds,utilization,raw_cost_usd,markup_usd,tenant_price_usd,attributed_raw_cost_usd,overhead_raw_cost_usd,idle_raw_cost_usd,record_count,unpriced_records,provisional_records,estimated_records,estimated,unpriced,settling\n" +
            "gpu-1,1800,1800,3600,0.5,6.0000,0.6000,6.6000,4.0000,0.5000,2.0000,20,0,0,1,true,false,false\n",
        );
      }
      if (tenantFilter === IDS.emptyTenant || query.get("machine") === "missing") {
        return json(emptyResult("machines"));
      }
      const cursor = query.get("cursor");
      const machineFilter = query.get("machine");
      const rows = [
        {
          machine: "gpu-1",
          attributed_seconds: 1800,
          idle_seconds: 1800,
          uptime_seconds: 3600,
          utilization: 0.5,
          raw_cost_usd: "6.0000",
          markup_usd: "0.6000",
          tenant_price_usd: "6.6000",
          attributed_raw_cost_usd: "4.0000",
          overhead_raw_cost_usd: "0.5000",
          idle_raw_cost_usd: "2.0000",
          record_count: 20,
          unpriced_records: 0,
          provisional_records: 0,
          estimated_records: 1,
          estimated: true,
          unpriced: false,
          settling: false,
          ...sentinelFields(),
        },
        {
          machine: "gpu-unpriced",
          attributed_seconds: 600,
          idle_seconds: 600,
          uptime_seconds: 1200,
          utilization: 0.5,
          raw_cost_usd: "0.0000",
          markup_usd: "0.0000",
          tenant_price_usd: "0.0000",
          attributed_raw_cost_usd: "0.0000",
          overhead_raw_cost_usd: "0.0000",
          idle_raw_cost_usd: "0.0000",
          record_count: 4,
          unpriced_records: 3,
          provisional_records: 1,
          estimated_records: 0,
          estimated: false,
          unpriced: true,
          settling: true,
          ...sentinelFields(),
        },
      ];
      const filtered = machineFilter
        ? rows.filter((row) => row.machine === machineFilter)
        : cursor
          ? [rows[1]]
          : [rows[0]];
      return json({
        from: query.get("from"),
        to: query.get("to"),
        rows: filtered,
        next_cursor: machineFilter || cursor ? null : "gpu-unpriced",
        totals: {
          raw_cost_usd: "6.0000",
          markup_usd: "0.6000",
          tenant_price_usd: "6.6000",
          attributed_raw_cost_usd: "4.0000",
          overhead_raw_cost_usd: "0.5000",
          idle_raw_cost_usd: "2.0000",
          record_count: 24,
          unpriced_records: 3,
          provisional_records: 1,
          estimated_records: 1,
        },
        indicators: indicators({ estimated_records: 1, unpriced_records: 3, provisional_records: 1 }),
        ...sentinelFields(),
      });
    }

    if (url.pathname === "/v1/admin/cluster") {
      return json({
        enabled: true,
        local_node: "node-1",
        nodes: [
          {
            node_id: "node-1",
            healthy: true,
            draining: false,
            cpu_cores: 8,
            memory_mb: 16384,
            gpus: [{ name: "NVIDIA L4", memory_mb: 24576 }],
            loaded_models: [{ model_id: "whisper-large", model_version: "v3" }],
            active_requests: 1,
            queued_requests: 2,
            zone: "us-east-1a",
            ...sentinelFields(),
          },
        ],
        models: [
          {
            model_id: "whisper-large",
            model_version: "v3",
            copies: 2,
            loaded_copies: 1,
            free_slots: [{ kind: "gpu", free: 1 }],
            moves: 1,
            refused_work: 0,
            ...sentinelFields(),
          },
        ],
        unplaced_models: [{ model_id: "diarization", model_version: "v1" }],
        ...sentinelFields(),
      });
    }

    if (url.pathname === "/v1/admin/audit") {
      if (tenantFilter === IDS.emptyTenant || query.get("action") === "missing") {
        return json(emptyResult("audit"));
      }
      const cursor = query.get("cursor");
      const items = [
        cursor
          ? {
              id: 100,
              action: "tenant.suspend",
              target_type: "tenant",
              target_id: IDS.otherTenant,
              tenant_id: IDS.otherTenant,
              actor_principal_id: IDS.actor,
              actor_key_id: IDS.key,
              reported_actor: "owner-1",
              before: { state: "active", ...sentinelFields() },
              after: { state: "suspended", ...sentinelFields() },
              created_at: "2026-03-01T00:01:00Z",
              ...sentinelFields(),
            }
          : {
              id: 101,
              action: "costs.price.set",
              target_type: "cost_price",
              target_id: "gpu_seconds",
              tenant_id: IDS.tenant,
              actor_principal_id: IDS.actor,
              actor_key_id: IDS.key,
              reported_actor: "owner-1",
              before: { limit_value: 1, scopes: ["read_only"], ...sentinelFields() },
              after: {
                limit_value: 2,
                scopes: ["read_only", "billing"],
                tenant_id: IDS.tenant,
                ...sentinelFields(),
              },
              created_at: "2026-03-01T00:00:00Z",
              ...sentinelFields(),
            },
      ];
      return json({ items, next_cursor: cursor ? null : 101 });
    }

    if (url.pathname === "/v1/admin/model-audit") {
      if (tenantFilter === IDS.emptyTenant || query.get("purpose") === "missing") {
        return json(emptyResult("model-audit"));
      }
      const cursor = query.get("cursor");
      return json({
        items: [
          cursor
            ? {
                seq: 9000,
                id: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaa2",
                event_id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbb2",
                tenant_id: IDS.tenant,
                app_id: IDS.app,
                session_id: IDS.session,
                job_id: IDS.job,
                model_id: "diarization",
                model_version: "v1",
                checksum: "checksum-page-2",
                purpose: "shadow",
                compliance: {
                  level: "standard",
                  zero_retention: true,
                  allow_foreign_residency: false,
                  overridden: false,
                },
                parameters: { language: "fr", draft_hints: [SENTINELS.draftHint] },
                prev_hash: "prev-page-2",
                record_hash: "record-page-2",
                created_at: "2026-03-01T00:01:00Z",
                ...sentinelFields(),
              }
            : {
                seq: 9001,
                id: "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaa1",
                event_id: "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbb1",
                tenant_id: IDS.tenant,
                app_id: IDS.app,
                session_id: IDS.session,
                job_id: IDS.job,
                model_id: "whisper-large",
                model_version: "v3",
                checksum: "abcdef0123456789",
                purpose: "asr",
                compliance: {
                  level: "standard",
                  zero_retention: false,
                  allow_foreign_residency: false,
                  overridden: true,
                },
                parameters: {
                  language: "en",
                  weight: 1,
                  draft_hints: [SENTINELS.draftHint],
                  invented_text_removed: {
                    prompt_echo: 2,
                    subtitle_credit: 0,
                    reasons: [SENTINELS.reason],
                  },
                },
                prev_hash: "prev-hash",
                record_hash: "record-hash",
                created_at: "2026-03-01T00:00:00Z",
                ...sentinelFields(),
              },
        ],
        next_cursor: cursor ? null : 9001,
      });
    }

    const operationResponse = await handleFakeOperations(
      request,
      url,
      role as Role,
    );
    if (operationResponse) return operationResponse;

    return json({ error: "not_found" }, 404);
  },
});

console.log(`fake SAP admin API listening on ${server.url.origin}`);
