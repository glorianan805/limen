// Strict mirror of limen-app's UploadEvent (crates/limen-app/src/telemetry.rs).
// Unknown fields are rejected, as serde's deny_unknown_fields does in the app.
// test/fixtures/upload-event-full.json is checked against both sides.
// `UploadBatch` is the upload's input type for clients (src/client.ts).
import * as z from "zod/mini";

export const OUTCOMES = [
  "clean-exit", "game-crash", "launch-failure", "hang", "renderer-failure",
  "compile-worker-crash", "out-of-memory", "vm-failure", "interrupted",
] as const;
export type Outcome = (typeof OUTCOMES)[number];

const WAIT_REASONS = [
  "ready", "compute", "meta", "occlusion-precise", "occlusion-boolean", "pipeline-statistics",
  "xfb", "bounded-timeout", "skip-disabled", "target-not-repeated", "skip-pending",
  "other-caller", "unknown",
] as const;

// zod/mini keeps the bundle small; z.int() stops at the safe-integer range
// (JSON numbers past 2^53 lose precision anyway).
const range = (low: number, high?: number) =>
  high === undefined ? z.int().check(z.minimum(low)) : z.int().check(z.minimum(low), z.maximum(high));
const count = range(0);
const small = range(0, 255);
const rate = z.number().check(z.minimum(0), z.maximum(1_000_000));
const pattern = (re: RegExp) => z.string().check(z.regex(re));

// A route or profile ID from the graphics catalogue: short lowercase words.
const routeId = pattern(/^[a-z0-9][a-z0-9-]{0,63}$/);
const version = pattern(/^[A-Za-z0-9._+-]{1,96}$/);

const timing = z.strictObject({
  samples: count,
  total_us: count,
  p50_us: count,
  p95_us: count,
  p99_us: count,
  maximum_us: count,
  one_percent_low_fps: rate,
  point_one_percent_low_fps: rate,
  hitch_count: count,
}).check(
  z.refine((t) => t.p50_us <= t.p95_us && t.p95_us <= t.p99_us && t.p99_us <= t.maximum_us, "unordered timing quantiles"),
  z.refine((t) => t.hitch_count <= t.samples, "invalid hitch count"),
);

const waitCounts = z.strictObject({
  count, total_ns: count, max_ns: count, over_50_ms: count, over_100_ms: count,
});

const compileCounts = z.strictObject({
  msc: count,
  msl: count,
  meta_msl: count,
  failed: count,
  worker_fallback: count,
  transform_feedback_fallback: count,
  unsupported_fallback: count,
  other_fallback: count,
  first_use_waits: z.optional(z.partialRecord(z.enum(WAIT_REASONS), waitCounts)),
  first_uses_ready: z.optional(count),
});

// ColdDrawPolicy uses serde(default): every field may be omitted.
const coldDraws = z.strictObject({
  mode: z._default(z.enum(["off", "skip-until-ready", "bounded"]), "off"),
  wait_ms: z._default(small, 10),
  repeated_targets_only: z._default(z.boolean(), false),
  skip_occlusion: z._default(z.boolean(), false),
});
export type ColdDraws = z.output<typeof coldDraws>;

const flag = z.optional(z.boolean());
const compilerPolicy = z.strictObject({
  compiler: z.enum(["msc", "msl"]),
  workers: small,
  lean: z.boolean(),
  maximize_compilation: z.boolean(),
  flexible_pipelines: flag,
  warm_workers: flag,
  prune_emulation: flag,
  observed_emulation: flag,
  compile_qos: flag,
  query_audit: flag,
  compute_at_load: flag,
  faster_shader_preparation: flag,
  pipeline_futures: z.optional(z.strictObject({
    enabled: z.boolean(),
    threads: small,
    promote: z.boolean(),
    dedupe: z.boolean(),
    guest_creation: z.optional(z.enum(["sync", "upstream-async", "tracked"])),
  })),
  metal_tasks: z.optional(z.strictObject({ asynchronous: z.boolean(), inflight: small })),
  background_shader_mode: z.optional(z.enum(["off", "on", "auto"])),
  cold_draws: z.optional(coldDraws),
});

const maybeTiming = z.nullable(timing);
const maybeCount = z.nullable(count);
export const CHIPS = ["M1","M1 Pro","M1 Max","M1 Ultra","M2","M2 Pro","M2 Max","M2 Ultra","M3","M3 Pro","M3 Max","M3 Ultra","M4","M4 Pro","M4 Max","M4 Ultra","M5","M5 Pro","M5 Max","M5 Ultra","other"] as const;
const macClass=z.strictObject({chip:z.enum(CHIPS),memory_gb:z.union([z.literal(8),z.literal(16),z.literal(18),z.literal(24),z.literal(32),z.literal(36),z.literal(48),z.literal(64),z.literal(96),z.literal(128)]),macos_major:range(0,255)});
const health=z.strictObject({vm_start_ms:maybeCount,limen_failed:z.nullable(z.boolean()),vm_failed:z.nullable(z.boolean()),force_stopped:z.nullable(z.boolean()),memory_pressure_events:maybeCount,out_of_memory_events:maybeCount,shader_wait_us:maybeCount});
const conditions=z.strictObject({resolution:z.nullable(z.enum(["up-to1080p","p1440","k4-or-more"])),refresh:z.nullable(z.enum(["up-to60","up-to120","over120"])),window:z.nullable(z.enum(["fullscreen","windowed"])),power:z.nullable(z.enum(["battery","plugged-in"])),low_power_mode:z.nullable(z.boolean()),thermal_pressure:z.nullable(z.boolean())});
const performance = z.strictObject({
  game_frame_times: maybeTiming,
  present_call_durations: maybeTiming,
  present_to_display: maybeTiming,
  compile_conversion: maybeTiming,
  compile_metal_build: maybeTiming,
  present_calls: maybeCount,
  present_successes: maybeCount,
  present_errors: maybeCount,
  frames_presented: maybeCount,
  frames_shown: maybeCount,
  time_to_first_frame_ms: maybeCount,
  pipeline_creations: maybeCount,
  pipeline_cache_hits: maybeCount,
  pipeline_cache_misses: maybeCount,
  msl_fallbacks: maybeCount,
  frame_time_source: z.nullable(z.enum(["venus-queue-present-call", "neptune-wsi-present-call", "game-present"])),
});

export const uploadEvent = z.strictObject({
  schema_version: z.literal(1),
  event_id: pattern(/^[0-9a-fA-F]{32,64}$/),
  steam_app_id: range(1, 0xffffffff).check(z.refine((id) => id !== 480, "Spacewar and unknown titles stay on the Mac")),
  duration_seconds: range(0, 31 * 24 * 3600),
  outcome: z.enum(OUTCOMES),
  outcomes: z.array(z.enum(OUTCOMES)).check(
    z.minLength(1), z.maxLength(OUTCOMES.length), z.refine((o) => new Set(o).size === o.length, "repeated outcome"),
  ),
  app_version: z.nullable(version),
  runtime_version: z.nullable(version),
  requested_route: z.nullable(routeId),
  actual_route: z.nullable(routeId),
  lean: z.nullable(z.boolean()),
  graphics_pipeline_library: z.nullable(z.boolean()),
  compiler: z.nullish(compileCounts),
  compiler_policy: z.nullish(compilerPolicy),
  windows_exception: z.nullable(pattern(/^[0-9a-fA-F]{8}$/)),
  performance,
  mac_class:z.nullish(macClass),
  health:z.nullish(health),
  conditions:z.nullish(conditions),
  route_mismatch:z.nullish(z.boolean()),
  setting_changes:z.nullish(z.strictObject({graphics:count,compilation:count,display:count})),
}).check(z.refine((e) => e.outcomes[0] === e.outcome, "invalid outcome"));
export type UploadEvent = z.input<typeof uploadEvent>;

export const uploadBatch = z.strictObject({
  schema_version: z.literal(1),
  events: z.array(uploadEvent).check(z.minLength(1), z.maxLength(32)),
});
/** What a client sends to `POST /v1/events`. */
export type UploadBatch = z.input<typeof uploadBatch>;

export interface Policy {
  background_shader_mode: string | null;
  faster_shader_preparation: boolean | null;
  compute_at_load: boolean | null;
  cold_draws: ColdDraws | null;
}

/** The anonymous facts the service keeps about one game session. */
export interface Session {
  event_id: string;
  app_id: number;
  duration_seconds: number;
  outcome: Outcome;
  outcomes: Outcome[];
  app_version: string | null;
  runtime_version: string | null;
  requested_route: string | null;
  actual_route: string | null;
  policy: Policy | null;
  windows_exception: string | null;
  frame_source: string | null;
  frame_p50_us: number | null;
  first_frame_ms: number | null;
  mac_class?: z.output<typeof macClass> | null;
  health?: z.output<typeof health> | null;
  conditions?: z.output<typeof conditions> | null;
  route_mismatch?: boolean | null;
  setting_changes?: {graphics:number;compilation:number;display:number} | null;
  converted?: number;
  fallback?: number;
}

function session(e: z.output<typeof uploadEvent>): Session {
  const p = e.compiler_policy;
  const frames = e.performance.game_frame_times;
  return {
    event_id: e.event_id.toLowerCase(),
    app_id: e.steam_app_id,
    duration_seconds: e.duration_seconds,
    outcome: e.outcome,
    outcomes: e.outcomes,
    app_version: e.app_version,
    runtime_version: e.runtime_version,
    requested_route: e.requested_route,
    actual_route: e.actual_route,
    policy: p
      ? {
          background_shader_mode: p.background_shader_mode ?? null,
          faster_shader_preparation: p.faster_shader_preparation ?? null,
          compute_at_load: p.compute_at_load ?? null,
          cold_draws: p.cold_draws ?? null,
        }
      : null,
    windows_exception: e.windows_exception?.toLowerCase() ?? null,
    frame_source: e.performance.frame_time_source,
    frame_p50_us: frames && frames.samples > 0 && frames.p50_us > 0 ? frames.p50_us : null,
    first_frame_ms: e.performance.time_to_first_frame_ms,
    mac_class:e.mac_class ?? null,health:e.health ?? null,conditions:e.conditions ?? null,route_mismatch:e.route_mismatch ?? null,setting_changes:e.setting_changes ?? null,
    converted:e.compiler?.msc ?? 0,fallback:e.compiler?.msl ?? 0,
  };
}

/** The batch's sessions, or null when anything is outside the app's schema. */
export function validateBatch(value: unknown): Session[] | null {
  const parsed = uploadBatch.safeParse(value);
  return parsed.success ? parsed.data.events.map(session) : null;
}
