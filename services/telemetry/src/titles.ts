import { and, desc, eq, gte, sql, type SQL, type SQLWrapper } from "drizzle-orm";
import { FPS_COLUMNS } from "./aggregate";
import type { Database } from "./db";
import { configs, dailyExceptions, dailyStats } from "./db/schema";

/** Public answers cover the last 90 days. */
export const WINDOW_DAYS = 90;
const FAILURES = ["game_crash", "launch_failure", "hang", "renderer_failure", "other_failure"] as const;
const COUNTS = ["sessions", "worked", "clean_exit", ...FAILURES, "interrupted", "played_seconds", ...FPS_COLUMNS, "fps_unknown"] as const;
type Totals = Record<(typeof COUNTS)[number], number>;

const total = (column: SQLWrapper) => sql<number>`SUM(${column})`.mapWith(Number);
const totals = Object.fromEntries(COUNTS.map((key) => [key, total(dailyStats[key])])) as { [K in keyof Totals]: SQL<number> };

function share(part: number, whole: number): number {
  return whole > 0 ? Math.round((part / whole) * 1000) / 1000 : 0;
}

function describe(row: Totals & { settings: string; sources?: number }) {
  // Interrupted sessions (Limen or the Mac stopped) say nothing about the game.
  const judged = row.sessions - row.interrupted;
  const measured = FPS_COLUMNS.reduce((sum, key) => sum + row[key], 0);
  let running = 0;
  const median = FPS_COLUMNS.find((key) => (running += row[key]) * 2 >= measured && measured > 0) ?? null;
  return {
    settings: JSON.parse(row.settings) as Record<string, unknown>,
    sessions: row.sessions,
    ...(row.sources === undefined ? {} : { sources: row.sources }),
    worked: share(row.worked, judged),
    failures: Object.fromEntries(FAILURES.map((key) => [key.replaceAll("_", "-"), share(row[key], judged)])),
    hours_played: Math.round(row.played_seconds / 360) / 10,
    frame_rate: measured > 0
      ? {
          median: median?.replace("fps_", "").replaceAll("_", "-") ?? null,
          shares: Object.fromEntries(FPS_COLUMNS.map((key) => [key.replace("fps_", "").replaceAll("_", "-"), share(row[key], measured)])),
        }
      : null,
  };
}

/** Public answers need both: sessions, and distinct daily senders behind them. */
export interface Minimum { sessions: number; sources: number }

/**
 * Popular and working settings for one game. Combinations with fewer than
 * `minimum.sessions` sessions, or from fewer than `minimum.sources` daily
 * sender tags, are left out. Sources are summed per day, so they count
 * sender-days: one player on three days, or three players behind one shared
 * address on different days, also reach three. They limit how far a single
 * sender can move an answer; they do not prove separate people.
 */
export async function titleSummary(db: Database, appId: number, today: number, minimum: Minimum) {
  const since = today - WINDOW_DAYS;
  // Explicit qualifiers are essential: Drizzle's single-table SELECT renderer
  // strips Column qualifiers even inside a correlated subquery. That turns
  // app_id=app_id into a tautology and sums unrelated games' senders.
  const sources = sql<number>`(SELECT COALESCE(SUM(s.sources),0) FROM daily_sources s
    WHERE s.app_id = daily_stats.app_id AND s.config_id = daily_stats.config_id
      AND s.day >= ${since})`.mapWith(Number).as("sources");
  const rows = await db.select({ config_id: dailyStats.config_id, settings: configs.settings, ...totals, sources })
    .from(dailyStats).innerJoin(configs, eq(configs.config_id, dailyStats.config_id))
    .where(and(eq(dailyStats.app_id, appId), gte(dailyStats.day, since)))
    .groupBy(dailyStats.config_id)
    .having(and(gte(totals.sessions, minimum.sessions), gte(sql`sources`, minimum.sources)))
    .orderBy(desc(totals.sessions)).limit(50);
  const found = rows.map(describe);
  const working = [...found].filter((c) => c.worked > 0)
    .sort((a, b) => b.worked - a.worked || b.sessions - a.sessions)[0] ?? null;
  return {
    steam_app_id: appId,
    window_days: WINDOW_DAYS,
    minimum_sessions: minimum.sessions,
    minimum_sources: minimum.sources,
    sessions: found.reduce((sum, c) => sum + c.sessions, 0),
    popular: found[0] ?? null,
    working,
    configs: found,
  };
}

export async function titleList(db: Database, today: number, minimum: Minimum) {
  const since = today - WINDOW_DAYS;
  const sources = sql<number>`(SELECT COALESCE(SUM(s.sources),0) FROM daily_app_sources s
    WHERE s.app_id = daily_stats.app_id AND s.day >= ${since})`
    .mapWith(Number).as("sources");
  const rows = await db.select({
    app_id: dailyStats.app_id, sessions: totals.sessions, worked: totals.worked, interrupted: totals.interrupted, sources,
  }).from(dailyStats).where(gte(dailyStats.day, since)).groupBy(dailyStats.app_id)
    .having(and(gte(totals.sessions, minimum.sessions), gte(sql`sources`, minimum.sources)))
    .orderBy(desc(totals.sessions)).limit(1000);
  return {
    window_days: WINDOW_DAYS,
    minimum_sessions: minimum.sessions,
    minimum_sources: minimum.sources,
    titles: rows.map((r) => ({
      steam_app_id: r.app_id,
      sessions: r.sessions,
      sources: r.sources,
      worked: share(r.worked, r.sessions - r.interrupted),
    })),
  };
}

/** Everything for one game, unfiltered, for developers holding the admin token. */
export async function titleDetail(db: Database, appId: number, today: number) {
  const since = today - WINDOW_DAYS;
  const rows = await db.select({
    config_id: dailyStats.config_id, runtime_version: dailyStats.runtime_version, settings: configs.settings, ...totals,
  }).from(dailyStats).innerJoin(configs, eq(configs.config_id, dailyStats.config_id))
    .where(and(eq(dailyStats.app_id, appId), gte(dailyStats.day, since)))
    .groupBy(dailyStats.config_id, dailyStats.runtime_version)
    .orderBy(desc(totals.sessions)).limit(500);
  const exceptions = await db.select({ exception: dailyExceptions.exception, count: total(dailyExceptions.count) })
    .from(dailyExceptions)
    .where(and(eq(dailyExceptions.app_id, appId), gte(dailyExceptions.day, since)))
    .groupBy(dailyExceptions.exception)
    .orderBy(desc(total(dailyExceptions.count))).limit(50);
  return {
    steam_app_id: appId,
    window_days: WINDOW_DAYS,
    configs: rows.map((row) => ({ runtime_version: row.runtime_version || null, ...describe(row) })),
    windows_exceptions: exceptions,
  };
}
