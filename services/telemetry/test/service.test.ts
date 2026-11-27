import { env } from "cloudflare:test";
import { beforeEach, describe, expect, it } from "vitest";
import fixture from "./fixtures/upload-event-full.json";
import { handle, retain, type Env } from "../src/index";
import { leadingZeroBits, proofDigest } from "../src/abuse";
import { rebuild, rebuildSql } from "../src/rebuild";

const NOW = Date.UTC(2026, 10, 1, 12);
const DAY = 86_400_000;

type Event = typeof fixture & Record<string, unknown>;

beforeEach(async () => {
  await caches.default.delete(new Request("https://telemetry.example/cache/recommendations-v1/5/3"));
  await env.DB.batch(["seen_events", "configs", "daily_stats", "daily_exceptions", "source_caps", "source_configs",
    "daily_app_sources", "daily_sources", "daily_rejects", "daily_reports", "controls", "rating_sessions", "ratings", "daily_ratings", "request_votes", "daily_requests", "anti_cheat", "alerts", "slice_sources", "daily_slices"]
    .map((table) => env.DB.prepare(`DELETE FROM ${table}`)));
  const listing = await env.RAW.list();
  if (listing.objects.length) await env.RAW.delete(listing.objects.map((o) => o.key));
});

function event(overrides: Record<string, unknown> = {}): Event {
  const id = crypto.randomUUID().replaceAll("-", "");
  return { ...structuredClone(fixture), event_id: id, ...overrides } as Event;
}

let addresses = 0;
/** A fresh sender address, so tests don't share rate limits or source caps by accident. */
function address(): string {
  addresses += 1;
  return `198.51.${addresses >> 8}.${addresses & 255}`;
}

interface PostOptions { headers?: Record<string, string>; body?: string; now?: number; ip?: string; env?: Env }

function post(events: unknown[], options: PostOptions = {}) {
  return handle(new Request("https://telemetry.example/v1/events", {
    method: "POST",
    headers: { "content-type": "application/json", "cf-connecting-ip": options.ip ?? address(), ...options.headers },
    body: options.body ?? JSON.stringify({ schema_version: 1, events }),
  }), options.env ?? env, options.now ?? NOW);
}

async function get(path: string, headers: Record<string, string> = {}) {
  const request = new Request(`https://telemetry.example${path}`, { headers: { "cf-connecting-ip": address(), ...headers } });
  const response = await handle(request, env, NOW);
  return { status: response.status, body: await response.json() as any, headers: response.headers };
}

describe("uploads", () => {
  it("accepts the app's own upload event and counts it once", async () => {
    const one = event();
    const first = await post([one, one]);
    expect(first.status).toBe(200);
    expect(await first.json()).toEqual({ accepted: 1, duplicates: 1, limited: 0 });
    const retry = await post([one]);
    expect(await retry.json()).toEqual({ accepted: 0, duplicates: 1, limited: 0 });
    const row = await env.DB.prepare("SELECT * FROM daily_stats WHERE app_id = 570").first<any>();
    expect(row).toMatchObject({ sessions: 1, worked: 1, clean_exit: 1, fps_90_up: 1, played_seconds: 1834 });
    const exception = await env.DB.prepare("SELECT * FROM daily_exceptions").first<any>();
    expect(exception).toMatchObject({ app_id: 570, exception: "c0000005", count: 1 });
  });

  it("keeps an anonymous raw copy and nothing about the caller", async () => {
    const response = await post([event()], { ip: "203.0.113.9", headers: { "user-agent": "curl/8" } });
    expect(response.status).toBe(200);
    const listing = await env.RAW.list({ prefix: "raw/2026-11-01/" });
    expect(listing.objects).toHaveLength(1);
    const text = await (await env.RAW.get(listing.objects[0].key))!.text();
    expect(text).not.toContain("203.0.113.9");
    expect(text).not.toContain("curl");
    const line = JSON.parse(text.trim());
    expect(line.event.steam_app_id).toBe(570);
    expect(line.session.app_id).toBe(570);
    const tag = await env.DB.prepare("SELECT source FROM source_caps").first<string>("source");
    expect(tag).toMatch(/^[0-9a-f]{16}$/);
    expect(text).not.toContain(tag);
  });

  it("rejects anything outside the app's schema", async () => {
    expect((await post([event({ extra: true })])).status).toBe(400);
    expect((await post([event({ steam_app_id: 480 })])).status).toBe(400);
    expect((await post([event({ outcomes: ["hang"] })])).status).toBe(400);
    const performance = { ...fixture.performance, fps_from_desktop: 1 };
    expect((await post([event({ performance })])).status).toBe(400);
    expect((await post([], {})).status).toBe(400);
    expect((await post(Array.from({ length: 33 }, () => event()))).status).toBe(400);
    expect((await post([event()], { headers: { "content-type": "text/plain" } })).status).toBe(415);
    expect(await env.DB.prepare("SELECT count FROM daily_rejects WHERE reason = 'invalid'").first("count")).toBe(6);
    const huge = "x".repeat(1024 * 1024 + 1);
    expect((await post([event({ app_version: huge })])).status).toBe(413);
    expect(await env.DB.prepare("SELECT COUNT(*) AS n FROM daily_stats").first("n")).toBe(0);
  });

  it("accepts older apps that omit the compiler fields", async () => {
    const old = event();
    delete (old as any).compiler;
    delete (old as any).compiler_policy;
    expect((await post([old])).status).toBe(200);
  });
});

describe("public answers", () => {
  // One sender each, so only the session minimum is under test here.
  async function sessions(count: number, overrides: Record<string, unknown>) {
    for (let i = 0; i < count; i += 1) await post([event(overrides)]);
  }

  it("publishes one cached all-game document, with private below-floor developer results", async () => {
    await sessions(1, { steam_app_id: 12210, requested_route: "dxmt" });
    expect((await get("/v1/admin/recommendations")).status).toBe(404);
    const admin = await get("/v1/admin/recommendations", { authorization: `Bearer ${env.ADMIN_TOKEN}` });
    expect(admin.headers.get("cache-control")).toBe("no-store");
    expect(admin.body.games[0].working).toMatchObject({ sessions: 1, worked: 1, median: "90-up", settings: { route: "dxmt" } });
    let publicDoc = await get("/v1/recommendations");
    expect(publicDoc.status).toBe(200);
    expect(publicDoc.headers.get("cache-control")).toBe("public, max-age=3600");
    expect(publicDoc.body.games).toEqual([]);
    await sessions(4, { steam_app_id: 12210, requested_route: "dxmt" });
    // A cache hit remains unchanged even after D1 changes, including query strings.
    expect((await get("/v1/recommendations?ignored=1")).body).toEqual(publicDoc.body);
    await caches.default.delete(new Request("https://telemetry.example/cache/recommendations-v1/5/3"));
    publicDoc = await get("/v1/recommendations");
    expect(publicDoc.body.games[0].working.sessions).toBe(5);
    await sessions(7, { steam_app_id: 12210, requested_route: "dxvk-kosmickrisp", outcome: "game-crash", outcomes: ["game-crash"] });
    const uncached = await get("/v1/admin/recommendations", { authorization: `Bearer ${env.ADMIN_TOKEN}` });
    expect(uncached.body.games[0].popular.settings.route).toBe("dxvk-kosmickrisp");
    expect(uncached.body.games[0].working.settings.route).toBe("dxmt");
  });

  it("keeps both public floors and limits even on recommendation cache hits", async () => {
    await post(Array.from({ length: 5 }, () => event({ steam_app_id: 730 })), { ip: address() });
    expect((await get("/v1/recommendations")).body.games).toEqual([]);
    const request = new Request("https://telemetry.example/v1/recommendations", { headers: { "cf-connecting-ip": address() } });
    expect((await handle(request, { ...env, READ_LIMIT: undefined }, NOW)).status).toBe(503);
    expect((await handle(request, { ...env, READ_LIMIT: { limit: async () => ({ success: false }) } as RateLimit }, NOW)).status).toBe(429);
  });

  it("bounds the document at the 2000 most-played qualifying games", async () => {
    const day = Math.floor(NOW / DAY);
    await env.DB.prepare("INSERT INTO configs(config_id, route, settings) VALUES ('one','dxvk-kosmickrisp',?)")
      .bind(JSON.stringify({ route: "dxvk-kosmickrisp", faster_shader_preparation: null, background_shader_mode: null, compute_at_load: null, cold_draws: null })).run();
    await env.DB.prepare(`WITH RECURSIVE ids(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM ids WHERE x<2001)
      INSERT INTO daily_stats(day,app_id,config_id,runtime_version,sessions,worked,clean_exit)
      SELECT ?,x,'one','5',x+5,x+5,x+5 FROM ids`).bind(day).run();
    await env.DB.prepare(`INSERT INTO daily_sources(day,app_id,config_id,sources)
      SELECT day,app_id,config_id,3 FROM daily_stats`).run();
    const result = await get("/v1/recommendations");
    expect(result.body.games).toHaveLength(2000);
    expect(result.body.games[0].steam_app_id).toBe(2);
    expect(result.body.games.at(-1).steam_app_id).toBe(2001);
  });

  it("shows popular and working settings only with enough sessions behind them", async () => {
    const dxvk = { steam_app_id: 12210, requested_route: "dxvk-kosmickrisp", windows_exception: null };
    const dxmt = { steam_app_id: 12210, requested_route: "dxmt", windows_exception: null };
    await sessions(4, dxmt);
    let summary = await get("/v1/titles/12210");
    expect(summary.body.configs).toEqual([]);
    expect(summary.body.popular).toBeNull();
    expect(summary.headers.get("access-control-allow-origin")).toBe("*");

    await sessions(1, dxmt);
    await sessions(4, { ...dxvk, outcome: "game-crash", outcomes: ["game-crash"] });
    await sessions(3, dxvk);
    summary = await get("/v1/titles/12210");
    expect(summary.body.sessions).toBe(12);
    expect(summary.body.popular.settings.route).toBe("dxvk-kosmickrisp");
    expect(summary.body.popular.failures["game-crash"]).toBe(0.571);
    expect(summary.body.working.settings.route).toBe("dxmt");
    expect(summary.body.working.worked).toBe(1);
    expect(summary.body.working.frame_rate.median).toBe("90-up");

    const list = await get("/v1/titles");
    expect(list.body.titles).toEqual([{ steam_app_id: 12210, sessions: 12, sources: 12, worked: 0.667 }]);
  });

  it("does not count interrupted or short sessions as working", async () => {
    await sessions(5, { steam_app_id: 440, duration_seconds: 30 });
    await sessions(5, { steam_app_id: 440, outcome: "interrupted", outcomes: ["interrupted"] });
    const summary = await get("/v1/titles/440");
    expect(summary.body.popular.sessions).toBe(10);
    expect(summary.body.popular.worked).toBe(0);
    expect(summary.body.working).toBeNull();
  });

  it("keeps per-runtime detail and exception codes behind the admin token", async () => {
    await post([event({ steam_app_id: 730 })]);
    expect((await get("/v1/admin/titles/730")).status).toBe(404);
    expect((await get("/v1/admin/titles/730", { authorization: "Bearer wrong" })).status).toBe(404);
    const detail = await get("/v1/admin/titles/730", { authorization: `Bearer ${env.ADMIN_TOKEN}` });
    expect(detail.status).toBe(200);
    expect(detail.body.configs[0].runtime_version).toBe("5");
    expect(detail.body.windows_exceptions).toEqual([{ exception: "c0000005", count: 1 }]);
  });
});

describe("retention", () => {
  it("drops old event IDs, old totals and expired raw copies", async () => {
    const old = NOW - 800 * DAY;
    await post([event({ steam_app_id: 10 })], { now: old });
    await post([event({ steam_app_id: 20 })], { now: NOW - 40 * DAY });
    await post([event({ steam_app_id: 30 })], { now: NOW });
    await retain(env, NOW);
    const apps = await env.DB.prepare("SELECT DISTINCT app_id FROM daily_stats ORDER BY app_id").all<any>();
    expect(apps.results.map((r) => r.app_id)).toEqual([20, 30]);
    expect(await env.DB.prepare("SELECT COUNT(*) AS n FROM seen_events").first("n")).toBe(1);
    const fortyDays = new Date(NOW - 40 * DAY).toISOString().slice(0, 10);
    expect((await env.RAW.list({ prefix: `raw/${fortyDays}/` })).objects).toHaveLength(0);
    expect((await env.RAW.list({ prefix: "raw/2026-11-01/" })).objects).toHaveLength(1);
  });
});

const refuse = { limit: async () => ({ success: false }) } as unknown as RateLimit;
const n = (sql: string) => env.DB.prepare(sql).first<number>("n");

describe("abuse controls", () => {
  it("limits uploads to four batches a minute per address", async () => {
    const ip = address();
    for (let i = 0; i < 4; i += 1) expect((await post([event()], { ip })).status).toBe(200);
    const limited = await post([event()], { ip });
    expect(limited.status).toBe(429);
    expect(limited.headers.get("retry-after")).toBe("60");
    expect((await post([event()])).status).toBe(200);
  });

  it("has a global limit that is counted for the daily report", async () => {
    const response = await post([event()], { env: { ...env, GLOBAL_UPLOAD_LIMIT: refuse } });
    expect(response.status).toBe(429);
    expect(await n("SELECT count AS n FROM daily_rejects WHERE reason = 'global-limit'")).toBe(1);
    expect(await n("SELECT COUNT(*) AS n FROM daily_stats")).toBe(0);
  });

  it("fails closed without its limiters, secret or sender address", async () => {
    for (const missing of ["UPLOAD_LIMIT", "GLOBAL_UPLOAD_LIMIT", "SOURCE_TAG_SECRET"]) {
      expect((await post([event()], { env: { ...env, [missing]: undefined } })).status).toBe(503);
    }
    expect((await post([event()], { env: { ...env, SOURCE_TAG_SECRET: "short" } })).status).toBe(503);
    expect((await post([event()], { headers: { "cf-connecting-ip": "" } })).status).toBe(403);
    const read = await handle(new Request("https://telemetry.example/v1/titles"), env, NOW);
    expect(read.status).toBe(503);
    const unbound = await handle(new Request("https://telemetry.example/v1/titles", { headers: { "cf-connecting-ip": address() } }),
      { ...env, READ_LIMIT: undefined }, NOW);
    expect(unbound.status).toBe(503);
    expect(await n("SELECT COUNT(*) AS n FROM daily_stats")).toBe(0);
  });

  it("limits public reads per address", async () => {
    const response = await handle(new Request("https://telemetry.example/v1/titles", { headers: { "cf-connecting-ip": address() } }),
      { ...env, READ_LIMIT: refuse }, NOW);
    expect(response.status).toBe(429);
  });

  it("pauses uploads with a variable, or with a D1 row and no deploy", async () => {
    expect((await post([event()], { env: { ...env, UPLOADS_ENABLED: "false" } })).status).toBe(503);
    await env.DB.prepare("INSERT INTO controls VALUES ('uploads', 'paused')").run();
    const paused = await post([event()]);
    expect(paused.status).toBe(503);
    expect(paused.headers.get("retry-after")).toBe("3600");
    await env.DB.prepare("DELETE FROM controls").run();
    expect((await post([event()])).status).toBe(200);
    expect(await n("SELECT SUM(sessions) AS n FROM daily_stats")).toBe(1);
  });

  it("caps each daily sender at ten sessions per game", async () => {
    const ip = address();
    const first = await post(Array.from({ length: 12 }, () => event({ steam_app_id: 620 })), { ip });
    expect(await first.json()).toEqual({ accepted: 10, duplicates: 0, limited: 2 });
    // Another game, another sender, or the next day are separate allowances.
    expect(await (await post([event({ steam_app_id: 400 })], { ip })).json()).toMatchObject({ accepted: 1 });
    expect(await (await post([event({ steam_app_id: 620 })])).json()).toMatchObject({ accepted: 1 });
    expect(await (await post([event({ steam_app_id: 620 })], { ip, now: NOW + DAY })).json()).toMatchObject({ accepted: 1 });
    expect(await n("SELECT SUM(sessions) AS n FROM daily_stats WHERE app_id = 620")).toBe(12);
    expect(await n("SELECT count AS n FROM daily_rejects WHERE reason = 'source-cap'")).toBe(2);
    // A capped event is final: its retry is a duplicate, not a second chance.
    const tags = await env.DB.prepare("SELECT DISTINCT source FROM source_caps WHERE app_id = 620").all<{ source: string }>();
    expect(tags.results).toHaveLength(3); // two senders today, the first again tomorrow under a new tag
    expect(tags.results.every((t) => !t.source.includes(ip))).toBe(true);
    expect(await n("SELECT COUNT(*) AS n FROM seen_events WHERE state = 'capped'")).toBe(2);
  });

  it("does not let a capped event count when retried", async () => {
    const ip = address();
    const batch = Array.from({ length: 11 }, () => event({ steam_app_id: 621 }));
    await post(batch, { ip });
    expect(await (await post([batch[10]])).json()).toEqual({ accepted: 0, duplicates: 1, limited: 0 });
    expect(await n("SELECT SUM(sessions) AS n FROM daily_stats WHERE app_id = 621")).toBe(10);
  });

  it("needs three daily senders behind a public answer", async () => {
    const one = { steam_app_id: 70, windows_exception: null };
    const [a, b] = [address(), address()];
    await post(Array.from({ length: 5 }, () => event(one)), { ip: a });
    await post(Array.from({ length: 5 }, () => event(one)), { ip: b });
    expect((await get("/v1/titles/70")).body.configs).toEqual([]);
    expect((await get("/v1/titles")).body.titles).toEqual([]);
    await post([event(one)]);
    const summary = await get("/v1/titles/70");
    expect(summary.body).toMatchObject({ minimum_sources: 3, sessions: 11 });
    expect(summary.body.popular.sources).toBe(3);
    expect((await get("/v1/titles")).body.titles).toEqual([{ steam_app_id: 70, sessions: 11, sources: 3, worked: 1 }]);
  });

  it("bounds new rows, games and exception codes per day", async () => {
    const small = { ...env, MAX_DAILY_ROWS: "2", MAX_DAILY_TITLES: "2", MAX_DAILY_EXCEPTION_KEYS: "1" };
    const ip = address();
    expect(await (await post([event({ steam_app_id: 1, runtime_version: "a" }), event({ steam_app_id: 1, runtime_version: "b" }),
      event({ steam_app_id: 1, runtime_version: "c" })], { ip, env: small })).json())
      .toEqual({ accepted: 2, duplicates: 0, limited: 1 });
    // Existing rows still count.
    expect(await (await post([event({ steam_app_id: 1, runtime_version: "a" })], { env: small })).json())
      .toMatchObject({ accepted: 1 });
    const titles = { ...small, MAX_DAILY_ROWS: "100" };
    expect(await (await post([event({ steam_app_id: 2 }), event({ steam_app_id: 3 })], { env: titles })).json())
      .toEqual({ accepted: 1, duplicates: 0, limited: 1 });
    expect(await n("SELECT count AS n FROM daily_rejects WHERE reason = 'over-limit'")).toBe(2);
    // A new exception code past the limit is dropped; the session still counts.
    expect(await (await post([event({ steam_app_id: 2, windows_exception: "c0000409" })], { env: titles })).json())
      .toMatchObject({ accepted: 1 });
    // Game 1's fixture code is the day's one key; game 2's two codes were dropped.
    expect(await n("SELECT COUNT(*) AS n FROM daily_exceptions")).toBe(1);
    expect(await n("SELECT count AS n FROM daily_rejects WHERE reason = 'exception-keys'")).toBe(2);
  });

  it("checks a proof of work bound to the batch and the time when required", async () => {
    const strict = { ...env, REQUIRE_PROOF_OF_WORK: "true", PROOF_OF_WORK_BITS: "8" };
    const body = JSON.stringify({ schema_version: 1, events: [event()] });
    const bytes = new TextEncoder().encode(body);
    const minute = Math.floor(NOW / 60_000);
    let nonce = 0;
    while (leadingZeroBits(await proofDigest(bytes, minute, nonce.toString(16))) < 8) nonce += 1;
    const proof = `v1:${minute}:${nonce.toString(16)}`;
    expect((await post([], { body, env: strict })).status).toBe(400);
    const other = JSON.stringify({ schema_version: 1, events: [event()] });
    expect((await post([], { body: other, env: strict, headers: { "limen-proof": proof } })).status).toBe(400);
    expect((await post([], { body, env: strict, now: NOW + 11 * 60_000, headers: { "limen-proof": proof } })).status).toBe(400);
    expect(await n("SELECT count AS n FROM daily_rejects WHERE reason = 'proof'")).toBe(3);
    expect((await post([], { body, env: strict, headers: { "limen-proof": proof } })).status).toBe(200);
    // Off by default: today's app sends no proof.
    expect((await post([event()])).status).toBe(200);
  });
});

describe("rebuilding and reporting", () => {
  it("keeps only accepted sessions raw and rebuilds the same totals from them", async () => {
    const ip = address();
    const repeated = event({ steam_app_id: 90 });
    await post([repeated, repeated, ...Array.from({ length: 11 }, () => event({ steam_app_id: 90 }))], { ip });
    await post([repeated]);
    await post([event({ steam_app_id: 91, outcome: "hang", outcomes: ["hang"], windows_exception: "C0000005" })]);
    await post([event({ steam_app_id: 91, runtime_version: "6" })], { now: NOW + DAY });
    const listing = await env.RAW.list({ prefix: "raw/" });
    expect(listing.objects).toHaveLength(3); // the retry stored nothing
    const objects = await Promise.all(listing.objects.map(async (o) => (await env.RAW.get(o.key))!.text()));
    const rebuilt = await rebuild(objects);
    expect(rebuilt.skipped).toBe(0);
    const stats = await env.DB.prepare("SELECT * FROM daily_stats").all<Record<string, number | string>>();
    expect(stats.results).toHaveLength(rebuilt.stats.size);
    for (const row of stats.results) {
      const { day, app_id, config_id, runtime_version, ...counts } = row;
      expect(rebuilt.stats.get(`${day}|${app_id}|${config_id}|${runtime_version}`)).toEqual(counts);
    }
    const table = async (sql: string) => (await env.DB.prepare(sql).all<Record<string, unknown>>()).results
      .map((r) => Object.values(r).join("|"));
    const entries = (m: Map<string, number>) => [...m].map(([k, v]) => `${k}|${v}`).sort();
    expect(await table("SELECT day, app_id, exception, count FROM daily_exceptions ORDER BY 1, 2, 3")).toEqual(entries(rebuilt.exceptions));
    expect(await table("SELECT day, app_id, sources FROM daily_app_sources ORDER BY 1, 2")).toEqual(entries(rebuilt.appSources));
    expect((await table("SELECT day, app_id, config_id, sources FROM daily_sources")).sort()).toEqual(entries(rebuilt.configSources));
    expect(rebuildSql(rebuilt)).toContain("INSERT INTO daily_stats");
  });

  it("writes a daily anomaly summary and then forgets the day's sender tags", async () => {
    const ip = address();
    await post(Array.from({ length: 12 }, () => event({ steam_app_id: 55 })), { ip });
    await post([event({ steam_app_id: 55 })]);
    await post([event({ extra: true })]);
    await post([event({ steam_app_id: 56 })], { now: NOW + DAY });
    await retain(env, NOW + DAY);
    const report = JSON.parse((await env.DB.prepare("SELECT report FROM daily_reports").first<string>("report"))!);
    expect(report).toMatchObject({
      day: "2026-11-01",
      accepted_sessions: 11,
      sources: 2,
      sessions_per_source: { "1": 1, "2-3": 0, "4-9": 0, "10-31": 1, "32+": 0 },
      sources_at_game_cap: 1,
      concentrated_titles: [{ app_id: 55, sessions: 11, top: 10 }],
      rejects: { invalid: 1, "source-cap": 2 },
      size: { rows: 1, titles: 1, exception_keys: 1 },
    });
    expect(JSON.stringify(report)).not.toMatch(/[0-9a-f]{16}/);
    // Only today's tags remain; yesterday's public counts stay.
    expect(await n(`SELECT COUNT(*) AS n FROM source_caps WHERE day < ${Math.floor((NOW + DAY) / DAY)}`)).toBe(0);
    expect(await n("SELECT COUNT(*) AS n FROM source_caps")).toBe(1);
    expect(await n("SELECT SUM(sources) AS n FROM daily_app_sources WHERE app_id = 55")).toBe(2);
    await retain(env, NOW + DAY);
    expect(await n("SELECT COUNT(*) AS n FROM daily_reports")).toBe(1);
  });
});

describe("problem reports", () => {
  const TOKEN = { authorization: "Bearer test-admin-token-0123456789abcdef0123456789" };
  function sample(overrides: Record<string, unknown> = {}) {
    return {
      schema_version: 1, report_id: "ABCDE23456",
      summary: { identity: { steam_app_id: 570 }, outcomes: [{ class: "game-crash", elapsed_ms: 1, evidence: "x" }] },
      description: "It froze on the menu.", logs: { "log-1": "line one\nline two" }, ...overrides,
    };
  }
  function send(body: unknown, ip = address()) {
    return handle(new Request("https://telemetry.example/v1/reports", {
      method: "POST", headers: { "content-type": "application/json", "cf-connecting-ip": ip },
      body: typeof body === "string" ? body : JSON.stringify(body),
    }), env, NOW);
  }

  it("stores a report once, without the caller, for admins only", async () => {
    const first = await send(sample(), "203.0.113.7");
    expect(first.status).toBe(201);
    expect(await first.json()).toEqual({ id: "ABCDE23456" });
    expect((await send(sample({ description: "replaced?" }))).status).toBe(409);
    const object = await env.RAW.get("reports/ABCDE23456.json");
    const text = await object!.text();
    expect(text).toContain("It froze on the menu.");
    expect(text).not.toContain("203.0.113.7");
    expect(object!.customMetadata).toEqual({ steam_app_id: "570", outcome: "game-crash", screenshot: "0" });
    expect((await get("/v1/admin/reports")).status).toBe(404);
    expect((await get("/v1/admin/reports/ABCDE-23456")).status).toBe(404);
    const list = await get("/v1/admin/reports", TOKEN);
    expect(list.body.reports).toMatchObject([{ id: "ABCDE23456", steam_app_id: "570", outcome: "game-crash" }]);
    const one = await get("/v1/admin/reports/abcde-23456", TOKEN);
    expect(one.body.description).toBe("It froze on the menu.");
  });

  it("rejects anything outside the app's report shape", async () => {
    for (const bad of [
      sample({ report_id: "abcde23456" }), sample({ report_id: "ABCDE2345O" }), sample({ extra: 1 }),
      sample({ logs: { "../x": "y" } }), sample({ screenshot: { format: "png", base64: "not base64!" } }), "{",
    ]) {
      expect((await send(bad)).status).toBe(400);
    }
    expect((await env.RAW.list({ prefix: "reports/" })).objects).toHaveLength(0);
  });

  it("limits reports per address and deletes them after the retention period", async () => {
    const ip = address();
    expect((await send(sample({ report_id: "AAAAA22222" }), ip)).status).toBe(201);
    expect((await send(sample({ report_id: "AAAAA22223" }), ip)).status).toBe(201);
    expect((await send(sample({ report_id: "AAAAA22224" }), ip)).status).toBe(429);
    await retain(env, Date.now() + 31 * DAY);
    expect((await env.RAW.list({ prefix: "reports/" })).objects).toHaveLength(0);
  });
});
