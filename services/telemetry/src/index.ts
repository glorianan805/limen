// Limen's anonymous session-summary service.
// Nothing here logs or stores the caller's address, user agent or cookies. The
// address is a transient rate-limiter key and the input of a keyed, daily
// sender tag (src/abuse.ts); only the tag reaches D1, for at most two days.
import { and, desc, eq, gte, lt, notInArray, sql } from "drizzle-orm";
import { union } from "drizzle-orm/sqlite-core";
import { type Context, Hono } from "hono";
import { createMiddleware } from "hono/factory";
import { MIN_SECRET_LENGTH, PROOF_HEADER, proofValid, sourceTag } from "./abuse";
import { dayNumber, type Limits, sessionOutcome, sessionStatements, statementCount } from "./aggregate";
import { type Database, database } from "./db";
import {
  configs, controls, dailyAppSources, dailyExceptions, dailyRejects, dailyReports, dailySources, dailyStats,
  seenEvents, sourceCaps, sourceConfigs,
} from "./db/schema";
import { RAW_VERSION, type RawLine } from "./rebuild";
import { MAX_REPORT, REPORT_ID, report, reportKey, reportMetadata } from "./reports";
import { titleDetail, titleList, titleSummary } from "./titles";
import { recommendations, type Recommendations } from "./recommendations";
import { type UploadBatch, validateBatch } from "./validate";
import { communityRoutes, refreshAntiCheat } from "./community";
import { shaderRoutes } from "./shaders";
import { dashboardRoutes } from "./dashboard";
import { detectAlerts } from "./alerts";

/** Bindings that a misconfigured deploy may lack; every use fails closed. */
type Optional = "UPLOAD_LIMIT" | "GLOBAL_UPLOAD_LIMIT" | "READ_LIMIT" | "REPORT_LIMIT" | "ADMIN_TOKEN" | "SOURCE_TAG_SECRET";
/** The Worker's bindings, generated from wrangler.jsonc into worker-configuration.d.ts. */
export type Env = Omit<Cloudflare.Env, Optional> & Partial<Pick<Cloudflare.Env, Optional>> & { ALERT_WEBHOOK_URL?: string };
export type App = { Bindings: Env; Variables: { now: number; db: Database } };

const MAX_BODY = 1024 * 1024;

const NO_STORE = { "content-type": "application/json; charset=utf-8", "cache-control": "no-store" };
const PUBLIC = { ...NO_STORE, "access-control-allow-origin": "*", "cache-control": "public, max-age=3600" };
const UNAVAILABLE = { ...NO_STORE, "retry-after": "3600" };
const retryAfter = (seconds: number) => ({ ...NO_STORE, "retry-after": String(seconds) });

export async function readBody(request: Request, max = MAX_BODY): Promise<Uint8Array | null> {
  const declared = Number(request.headers.get("content-length") ?? "0");
  if (declared > max || !request.body) return declared > max ? null : new Uint8Array();
  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    size += value.byteLength;
    if (size > max) {
      await reader.cancel();
      return null;
    }
    chunks.push(value);
  }
  const all = new Uint8Array(size);
  let offset = 0;
  for (const chunk of chunks) {
    all.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return all;
}

function setting(value: string | undefined, fallback: number, floor = 1): number {
  const n = Number(value);
  return Math.max(floor, Number.isFinite(n) && n > 0 ? Math.floor(n) : fallback);
}

function limits(env: Env): Limits {
  return {
    sourceSessions: setting(env.SOURCE_DAILY_SESSIONS, 10),
    dailyRows: setting(env.MAX_DAILY_ROWS, 5000),
    dailyTitles: setting(env.MAX_DAILY_TITLES, 2000),
    dailyExceptionKeys: setting(env.MAX_DAILY_EXCEPTION_KEYS, 1000),
  };
}

/** Rejected uploads/sessions per day and reason, for the daily report. */
async function countRejects(db: Database, day: number, reasons: Record<string, number>): Promise<void> {
  const [first, ...rest] = Object.entries(reasons).filter(([, n]) => n > 0).map(([reason, n]) => db.insert(dailyRejects)
    .values({ day, reason, count: n })
    .onConflictDoUpdate({ target: [dailyRejects.day, dailyRejects.reason], set: { count: sql`${dailyRejects.count} + excluded.count` } }));
  if (first) await db.batch([first, ...rest]);
}

/** The upload's body type for clients; the handler reads and checks the raw bytes itself. */
type UploadInput = { in: { json: UploadBatch }; out: { json: UploadBatch } };

async function acceptEvents(c: Context<App, "/v1/events", UploadInput>) {
  const { env } = c;
  const { db, now } = c.var;
  if (!(c.req.header("content-type") ?? "").startsWith("application/json")) {
    return c.json({ error: "expected application/json" }, 415, NO_STORE);
  }
  if (env.UPLOADS_ENABLED === "false") return c.json({ error: "uploads paused" }, 503, UNAVAILABLE);
  const secret = env.SOURCE_TAG_SECRET;
  if (!env.UPLOAD_LIMIT || !env.GLOBAL_UPLOAD_LIMIT || !secret || secret.length < MIN_SECRET_LENGTH) {
    return c.json({ error: "uploads unavailable" }, 503, UNAVAILABLE);
  }
  // Cloudflare always sets this at the edge; without it there is no sender to limit.
  const address = c.req.header("cf-connecting-ip");
  if (!address) return c.json({ error: "forbidden" }, 403, NO_STORE);
  // Not counted in D1: a flood must not turn into database writes.
  if (!(await env.UPLOAD_LIMIT.limit({ key: address })).success) {
    return c.json({ error: "too many uploads" }, 429, retryAfter(60));
  }
  const day = dayNumber(now);
  if (!(await env.GLOBAL_UPLOAD_LIMIT.limit({ key: "all" })).success) {
    await countRejects(db, day, { "global-limit": 1 });
    return c.json({ error: "too many uploads" }, 429, retryAfter(300));
  }
  const paused = await db.select({ value: controls.value }).from(controls).where(eq(controls.name, "uploads")).get();
  if (paused?.value === "paused") return c.json({ error: "uploads paused" }, 503, UNAVAILABLE);
  let bytes: Uint8Array | null;
  let text: string;
  try {
    bytes = await readBody(c.req.raw);
    text = bytes === null ? "" : new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(bytes);
  } catch {
    await countRejects(db, day, { invalid: 1 });
    return c.json({ error: "body is not UTF-8" }, 400, NO_STORE);
  }
  if (bytes === null) {
    await countRejects(db, day, { "too-large": 1 });
    return c.json({ error: "batch too large" }, 413, NO_STORE);
  }
  let parsed: { events?: unknown[] };
  try {
    parsed = JSON.parse(text);
  } catch {
    parsed = {};
  }
  const sessions = validateBatch(parsed);
  if (!sessions) {
    await countRejects(db, day, { invalid: 1 });
    return c.json({ error: "invalid batch" }, 400, NO_STORE);
  }
  const events = parsed.events!;
  const proof = c.req.header(PROOF_HEADER) ?? null;
  if ((proof !== null || env.REQUIRE_PROOF_OF_WORK === "true")
      && !(await proofValid(proof, bytes, now, setting(env.PROOF_OF_WORK_BITS, 20)))) {
    await countRejects(db, day, { proof: 1 });
    return c.json({ error: "proof of work required" }, 400, NO_STORE);
  }
  const source = await sourceTag(secret, address, day);
  const limit = limits(env);
  // One D1 batch is one transaction; src/aggregate.ts explains the statements.
  const results = await env.DB.batch(
    (await Promise.all(sessions.map((s) => sessionStatements(env.DB, s, day, source, limit)))).flat(),
  );
  const tally = { accepted: 0, duplicate: 0, capped: 0, "over-limit": 0 };
  let exceptionsDropped = 0;
  const raw: string[] = [];
  let offset = 0;
  sessions.forEach((session, index) => {
    const outcome = sessionOutcome(session, results, offset);
    offset += statementCount(session);
    tally[outcome.state] += 1;
    if (outcome.state !== "accepted") return;
    if (session.windows_exception && !outcome.exception_recorded) exceptionsDropped += 1;
    const { state: _state, ...decisions } = outcome;
    const line: RawLine = { raw_version: RAW_VERSION, day, outcome: decisions, session, event: events[index] };
    raw.push(JSON.stringify(line));
  });
  const rejects: Record<string, number> = {
    "source-cap": tally.capped, "over-limit": tally["over-limit"], "exception-keys": exceptionsDropped,
  };
  // Only accepted sessions are kept raw, in validated form with the decisions
  // above, so totals can be rebuilt without double counting (src/rebuild.ts).
  // A failed write is counted; the totals are already committed.
  if (raw.length) {
    const key = `raw/${new Date(now).toISOString().slice(0, 10)}/${crypto.randomUUID()}.ndjson`;
    const put = () => env.RAW.put(key, raw.join("\n") + "\n", { httpMetadata: { contentType: "application/x-ndjson" } });
    try {
      await put().catch(put);
    } catch {
      rejects["raw-write-failed"] = raw.length;
    }
  }
  await countRejects(db, day, rejects);
  return c.json(
    { accepted: tally.accepted, duplicates: tally.duplicate, limited: tally.capped + tally["over-limit"] }, 200, NO_STORE,
  );
}

/** One tester's report, stored whole in R2 for developers; see src/reports.ts. */
async function acceptReport(c: Context<App>) {
  const { env } = c;
  const { db, now } = c.var;
  if (!(c.req.header("content-type") ?? "").startsWith("application/json")) {
    return c.json({ error: "expected application/json" }, 415, NO_STORE);
  }
  if (env.REPORTS_ENABLED === "false") return c.json({ error: "reports paused" }, 503, UNAVAILABLE);
  if (!env.REPORT_LIMIT || !env.GLOBAL_UPLOAD_LIMIT) return c.json({ error: "reports unavailable" }, 503, UNAVAILABLE);
  const address = c.req.header("cf-connecting-ip");
  if (!address) return c.json({ error: "forbidden" }, 403, NO_STORE);
  if (!(await env.REPORT_LIMIT.limit({ key: address })).success) {
    return c.json({ error: "too many reports" }, 429, retryAfter(60));
  }
  const day = dayNumber(now);
  if (!(await env.GLOBAL_UPLOAD_LIMIT.limit({ key: "all" })).success) {
    await countRejects(db, day, { "report-global-limit": 1 });
    return c.json({ error: "too many reports" }, 429, retryAfter(300));
  }
  const paused = await db.select({ value: controls.value }).from(controls).where(eq(controls.name, "reports")).get();
  if (paused?.value === "paused") return c.json({ error: "reports paused" }, 503, UNAVAILABLE);
  let parsed: unknown;
  try {
    const bytes = await readBody(c.req.raw, MAX_REPORT);
    if (bytes === null) {
      await countRejects(db, day, { "report-too-large": 1 });
      return c.json({ error: "report too large" }, 413, NO_STORE);
    }
    parsed = JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(bytes));
  } catch {
    parsed = null;
  }
  const checked = report.safeParse(parsed);
  if (!checked.success) {
    await countRejects(db, day, { "report-invalid": 1 });
    return c.json({ error: "invalid report" }, 400, NO_STORE);
  }
  const value = checked.data;
  // The ID is the app's; a second report under it is refused, never replaced.
  const stored = await env.RAW.put(reportKey(value.report_id), JSON.stringify(value), {
    onlyIf: new Headers({ "if-none-match": "*" }),
    httpMetadata: { contentType: "application/json" },
    customMetadata: reportMetadata(value),
  });
  if (!stored) return c.json({ error: "report already sent" }, 409, NO_STORE);
  return c.json({ id: value.report_id }, 201, NO_STORE);
}

export function authorized(header: string | undefined, env: Env): boolean {
  const token = env.ADMIN_TOKEN;
  if (!token || token.length < 32 || !header?.startsWith("Bearer ")) return false;
  const given = new TextEncoder().encode(header.slice(7));
  const expected = new TextEncoder().encode(token);
  if (given.byteLength !== expected.byteLength) return false;
  return crypto.subtle.timingSafeEqual(given, expected);
}

function appId(text: string): number | null {
  if (!/^[1-9][0-9]{0,9}$/.test(text)) return null;
  const id = Number(text);
  return id <= 0xffffffff ? id : null;
}

/** Every read queries D1, so reads are limited per address before that. */
const readLimit = createMiddleware<App>(async (c, next) => {
  const address = c.req.header("cf-connecting-ip");
  if (!c.env.READ_LIMIT || !address) return c.json({ error: "unavailable" }, 503, UNAVAILABLE);
  if (!(await c.env.READ_LIMIT.limit({ key: address })).success) {
    return c.json({ error: "too many requests" }, 429, retryAfter(60));
  }
  await next();
});

function minimum(env: Env) {
  return { sessions: setting(env.PUBLIC_MINIMUM_SESSIONS, 5, 5), sources: setting(env.PUBLIC_MINIMUM_SOURCES, 3, 3) };
}

const preflight = (c: Context<App>) => c.body(null, 204, { ...PUBLIC, "access-control-allow-methods": "GET" });

/** The service's routes. `AppType` gives clients its typed contract (src/client.ts). */
export function createApp(clock: () => number = Date.now) {
  const app = new Hono<App>()
    .use(async (c, next) => {
      c.set("now", clock());
      c.set("db", database(c.env.DB));
      await next();
    })
    .post("/v1/events", acceptEvents)
    .options("/v1/recommendations", preflight)
    .get("/v1/recommendations", readLimit, async (c) => {
      // Ignore query strings and caller headers: everyone gets one document.
      // Include floors in the internal key so a policy change cannot reuse a
      // document produced with lower floors from an earlier deploy.
      const floor = minimum(c.env);
      const key = new Request(new URL(`/cache/recommendations-v1/${floor.sessions}/${floor.sources}`, c.req.url));
      const cached = await caches.default.match(key);
      if (cached) return c.json(await cached.json() as Recommendations, 200, {
        ...PUBLIC, "cache-control": "public, max-age=3600",
      });
      const document = await recommendations(c.var.db, c.var.now, floor);
      const response = c.json(document, 200, { ...PUBLIC, "cache-control": "public, max-age=3600" });
      await caches.default.put(key, response.clone());
      return response;
    })
    .get("/v1/admin/recommendations", readLimit, async (c) => {
      if (!authorized(c.req.header("authorization"), c.env)) return c.json({ error: "not found" }, 404, NO_STORE);
      return c.json(await recommendations(c.var.db, c.var.now, { sessions: 1, sources: 1 }), 200, NO_STORE);
    })
    .options("/v1/titles", preflight)
    .options("/v1/titles/*", preflight)
    .get("/v1/titles", readLimit, async (c) => c.json(
      await titleList(c.var.db, dayNumber(c.var.now), minimum(c.env)), 200, PUBLIC,
    ))
    .get("/v1/titles/:id{[0-9]+}", readLimit, async (c) => {
      const id = appId(c.req.param("id"));
      if (!id) return c.json({ error: "not found" }, 404, NO_STORE);
      return c.json(await titleSummary(c.var.db, id, dayNumber(c.var.now), minimum(c.env)), 200, PUBLIC);
    })
    .get("/v1/admin/titles/:id{[0-9]+}", readLimit, async (c) => {
      const id = appId(c.req.param("id"));
      if (!authorized(c.req.header("authorization"), c.env) || !id) return c.json({ error: "not found" }, 404, NO_STORE);
      return c.json(await titleDetail(c.var.db, id, dayNumber(c.var.now)), 200, NO_STORE);
    })
    .post("/v1/reports", acceptReport)
    .get("/v1/admin/reports", readLimit, async (c) => {
      if (!authorized(c.req.header("authorization"), c.env)) return c.json({ error: "not found" }, 404, NO_STORE);
      const reports = [];
      let cursor: string | undefined;
      do {
        const listing = await c.env.RAW.list({ prefix: "reports/", cursor, limit: 1000, include: ["customMetadata"] });
        for (const o of listing.objects) {
          reports.push({ id: o.key.slice(8, -5), sent: o.uploaded.toISOString(), bytes: o.size, ...o.customMetadata });
        }
        cursor = listing.truncated ? listing.cursor : undefined;
      } while (cursor);
      reports.sort((a, b) => b.sent.localeCompare(a.sent));
      return c.json({ reports }, 200, NO_STORE);
    })
    .get("/v1/admin/reports/:id", readLimit, async (c) => {
      const id = c.req.param("id").replaceAll("-", "").toUpperCase();
      const object = authorized(c.req.header("authorization"), c.env) && REPORT_ID.test(id)
        ? await c.env.RAW.get(reportKey(id)) : null;
      if (!object) return c.json({ error: "not found" }, 404, NO_STORE);
      return c.body(object.body, 200, NO_STORE);
    })
    .route("/", communityRoutes())
    .route("/", shaderRoutes())
    .route("/", dashboardRoutes());
  // Outside the typed chain: an `all` route would hide `$post` from clients.
  app.all("/v1/events", (c) => c.json({ error: "use POST" }, 405, NO_STORE));
  app.all("/v1/reports", (c) => c.json({ error: "use POST" }, 405, NO_STORE));
  app.notFound((c) => c.json({ error: "not found" }, 404, NO_STORE));
  return app;
}

export type AppType = ReturnType<typeof createApp>;

const app = createApp();

export function handle(request: Request, env: Env, now?: number): Response | Promise<Response> {
  return (now === undefined ? app : createApp(() => now)).fetch(request, env);
}

const SOURCE_BUCKETS: [string, number][] = [["1", 1], ["2-3", 3], ["4-9", 9], ["10-31", 31], ["32+", Infinity]];
const sum = (column: typeof sourceCaps.sessions) => sql<number>`SUM(${column})`.mapWith(Number);
const most = (column: typeof sourceCaps.sessions) => sql<number>`MAX(${column})`.mapWith(Number);

/**
 * The anomaly summary for one finished day, from that day's tag rows before
 * they are deleted. It holds counts only: no tags, no event IDs.
 */
export async function dailyReport(env: Env, day: number) {
  const db = database(env.DB);
  const cap = limits(env).sourceSessions;
  const perSource = await db.select({ n: sum(sourceCaps.sessions) }).from(sourceCaps)
    .where(eq(sourceCaps.day, day)).groupBy(sourceCaps.source);
  const buckets = Object.fromEntries(SOURCE_BUCKETS.map(([name]) => [name, 0]));
  for (const { n } of perSource) buckets[SOURCE_BUCKETS.find(([, high]) => n <= high)![0]] += 1;
  // Games where one source supplied more than half of at least ten sessions.
  const concentrated = await db.select({
    app_id: sourceCaps.app_id, sessions: sum(sourceCaps.sessions), top: most(sourceCaps.sessions),
  }).from(sourceCaps).where(eq(sourceCaps.day, day)).groupBy(sourceCaps.app_id)
    .having(and(gte(sum(sourceCaps.sessions), 10), sql`${most(sourceCaps.sessions)} * 2 > ${sum(sourceCaps.sessions)}`))
    .orderBy(desc(sum(sourceCaps.sessions))).limit(20);
  const rejects = await db.select({ reason: dailyRejects.reason, count: dailyRejects.count }).from(dailyRejects)
    .where(eq(dailyRejects.day, day)).orderBy(dailyRejects.reason);
  const accepted = await db.select({ n: sql<number>`COALESCE(SUM(${dailyStats.sessions}), 0)`.mapWith(Number) })
    .from(dailyStats).where(eq(dailyStats.day, day)).get();
  return {
    day: new Date(day * 86_400_000).toISOString().slice(0, 10),
    accepted_sessions: accepted?.n ?? 0,
    sources: perSource.length,
    sessions_per_source: buckets,
    sources_at_game_cap: await db.$count(sourceCaps, and(eq(sourceCaps.day, day), gte(sourceCaps.sessions, cap))),
    concentrated_titles: concentrated,
    rejects: Object.fromEntries(rejects.map((r) => [r.reason, r.count])),
    size: {
      rows: await db.$count(dailyStats, eq(dailyStats.day, day)),
      titles: await db.$count(dailyAppSources, eq(dailyAppSources.day, day)),
      exception_keys: await db.$count(dailyExceptions, eq(dailyExceptions.day, day)),
    },
  };
}

/** Daily cron: reports finished days, drops their sender tags, then applies retention. */
export async function retain(env: Env, now: number): Promise<void> {
  const db = database(env.DB);
  const today = dayNumber(now);
  const aggregateDays = setting(env.AGGREGATE_RETENTION_DAYS, 730);
  const rawDays = setting(env.RAW_RETENTION_DAYS, 30);
  const reported = db.select({ day: dailyReports.day }).from(dailyReports);
  const pending = await union(
    db.select({ day: sourceCaps.day }).from(sourceCaps).where(and(lt(sourceCaps.day, today), notInArray(sourceCaps.day, reported))),
    db.select({ day: dailyRejects.day }).from(dailyRejects).where(and(lt(dailyRejects.day, today), notInArray(dailyRejects.day, reported))),
  );
  for (const { day } of pending.sort((a, b) => a.day - b.day)) {
    const report = JSON.stringify(await dailyReport(env, day));
    await db.insert(dailyReports).values({ day, report }).onConflictDoUpdate({ target: dailyReports.day, set: { report } });
  }
  const old = today - aggregateDays;
  await db.batch([
    db.delete(sourceCaps).where(lt(sourceCaps.day, today)),
    db.delete(sourceConfigs).where(lt(sourceConfigs.day, today)),
    // Event IDs outlive raw copies, so an event cannot be counted twice
    // while a rebuild could still see it.
    db.delete(seenEvents).where(lt(seenEvents.day, today - Math.max(14, rawDays))),
    db.delete(dailyStats).where(lt(dailyStats.day, old)),
    db.delete(dailyExceptions).where(lt(dailyExceptions.day, old)),
    db.delete(dailySources).where(lt(dailySources.day, old)),
    db.delete(dailyAppSources).where(lt(dailyAppSources.day, old)),
    db.delete(dailyRejects).where(lt(dailyRejects.day, old)),
    db.delete(dailyReports).where(lt(dailyReports.day, old)),
    db.delete(configs).where(notInArray(configs.config_id, db.selectDistinct({ id: dailyStats.config_id }).from(dailyStats))),
  ]);
  await env.DB.batch([
    env.DB.prepare("DELETE FROM rating_sessions WHERE day < ?").bind(today - 7),
    env.DB.prepare("DELETE FROM ratings WHERE day < ?").bind(today - 7),
    env.DB.prepare("DELETE FROM request_votes WHERE day < ?").bind(today),
    env.DB.prepare("DELETE FROM slice_sources WHERE day < ?").bind(today),
    env.DB.prepare("DELETE FROM setup_seen WHERE day < ?").bind(today-30),
    env.DB.prepare("DELETE FROM daily_shader_uploads WHERE day < ?").bind(today-30),
    ...["daily_ratings", "daily_requests", "daily_slices", "daily_setup", "alerts"].map((table) => env.DB.prepare(`DELETE FROM ${table} WHERE day < ?`).bind(old)),
  ]);
  const reportCutoff = now - setting(env.REPORT_RETENTION_DAYS, 30) * 86_400_000;
  let uploadCursor: string | undefined;
  do {
    const listing = await env.RAW.list({prefix:"shader-uploads/",cursor:uploadCursor,limit:1000});
    const expired=listing.objects.filter((o)=>o.uploaded.getTime()<now-30*86_400_000).map((o)=>o.key);
    if(expired.length)await env.RAW.delete(expired);
    uploadCursor=listing.truncated?listing.cursor:undefined;
  }while(uploadCursor);
  let reportCursor: string | undefined;
  do {
    const listing = await env.RAW.list({ prefix: "reports/", cursor: reportCursor, limit: 1000 });
    const expired = listing.objects.filter((o) => o.uploaded.getTime() < reportCutoff).map((o) => o.key);
    if (expired.length) await env.RAW.delete(expired);
    reportCursor = listing.truncated ? listing.cursor : undefined;
  } while (reportCursor);
  // Sweep a month of expired day prefixes, so a missed run is caught up later.
  for (let age = rawDays + 1; age <= rawDays + 31; age += 1) {
    const prefix = `raw/${new Date(now - age * 86_400_000).toISOString().slice(0, 10)}/`;
    let cursor: string | undefined;
    do {
      const listing = await env.RAW.list({ prefix, cursor, limit: 1000 });
      if (listing.objects.length) await env.RAW.delete(listing.objects.map((o) => o.key));
      cursor = listing.truncated ? listing.cursor : undefined;
    } while (cursor);
  }
}

export default {
  fetch: (request: Request, env: Env) => app.fetch(request, env),
  scheduled: (_controller: ScheduledController, env: Env, ctx: ExecutionContext) => {
    ctx.waitUntil(retain(env, Date.now()));
    ctx.waitUntil(refreshAntiCheat(env, Date.now()));
    ctx.waitUntil(detectAlerts(env, Date.now()));
  },
} satisfies ExportedHandler<Env>;
