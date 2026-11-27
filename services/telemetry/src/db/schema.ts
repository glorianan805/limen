// The D1 schema. Change it here, then `npm run db:generate` writes the next
// migration into migrations/; `npm run deploy` applies pending migrations
// before it deploys.
//
// Anonymous totals only. No row holds an address, user agent, account,
// installation or per-session identifier other than a short-lived event ID
// used to drop retried uploads. Source tags are keyed, daily-rotating HMACs of
// the sender address (src/abuse.ts), kept only until the daily cron has
// written that day's report.
// Field names are the column names, so rows read the same through Drizzle and
// through the raw SQL in src/aggregate.ts.
import { index, integer, primaryKey, sqliteTable, text } from "drizzle-orm/sqlite-core";

/**
 * Tables stored WITHOUT ROWID. Drizzle cannot declare it, so the baseline
 * migration adds it by hand, and a migration that rebuilds one of these
 * tables must too (test/schema.test.ts checks).
 */
export const WITHOUT_ROWID = [
  "seen_events", "configs", "daily_stats", "daily_exceptions", "source_caps", "source_configs",
  "daily_app_sources", "daily_sources", "daily_rejects", "controls",
] as const;

/** Upload outcome per event ID, for retries (kept 14 days) and rebuild provenance. */
export const seenEvents = sqliteTable("seen_events", {
  event_id: text().primaryKey(),
  day: integer().notNull(),
  // 'accepted', 'capped' (sender's daily limit for that game) or 'over-limit'
  // (daily size limits). 'pending' and 'counted' exist only inside one upload.
  state: text({ enum: ["accepted", "capped", "over-limit", "pending", "counted"] })
    .notNull().default("accepted"),
}, (t) => [index("seen_events_day").on(t.day)]);

/** One row per distinct settings combination a player can choose. */
export const configs = sqliteTable("configs", {
  config_id: text().primaryKey(),
  route: text(),
  settings: text().notNull(),
});

const count = () => integer().notNull().default(0);

/** Daily totals per game, settings combination and runtime: kept two years. */
export const dailyStats = sqliteTable("daily_stats", {
  day: integer().notNull(),
  app_id: integer().notNull(),
  config_id: text().notNull(),
  runtime_version: text().notNull(),
  sessions: count(),
  worked: count(),
  clean_exit: count(),
  game_crash: count(),
  launch_failure: count(),
  hang: count(),
  renderer_failure: count(),
  other_failure: count(),
  interrupted: count(),
  played_seconds: count(),
  fps_unknown: count(),
  fps_under_20: count(),
  fps_20_30: count(),
  fps_30_45: count(),
  fps_45_60: count(),
  fps_60_90: count(),
  fps_90_up: count(),
}, (t) => [
  primaryKey({ columns: [t.day, t.app_id, t.config_id, t.runtime_version] }),
  index("daily_stats_app").on(t.app_id, t.day),
]);

/** Windows exception codes per game, for developers only: kept two years. */
export const dailyExceptions = sqliteTable("daily_exceptions", {
  day: integer().notNull(),
  app_id: integer().notNull(),
  exception: text().notNull(),
  count: count(),
}, (t) => [primaryKey({ columns: [t.day, t.app_id, t.exception] })]);

/** Sessions counted per source tag, game and day: the atomic per-sender cap. */
export const sourceCaps = sqliteTable("source_caps", {
  day: integer().notNull(),
  source: text().notNull(),
  app_id: integer().notNull(),
  sessions: integer().notNull(),
}, (t) => [primaryKey({ columns: [t.day, t.source, t.app_id] })]);

/** Which source tags contributed to a settings combination on a day. */
export const sourceConfigs = sqliteTable("source_configs", {
  day: integer().notNull(),
  source: text().notNull(),
  app_id: integer().notNull(),
  config_id: text().notNull(),
}, (t) => [primaryKey({ columns: [t.day, t.source, t.app_id, t.config_id] })]);

/**
 * Distinct daily sources per game and per game × settings: no tags, kept
 * with the totals. Summed over days they count sender-days, not people.
 */
export const dailyAppSources = sqliteTable("daily_app_sources", {
  day: integer().notNull(),
  app_id: integer().notNull(),
  sources: count(),
}, (t) => [
  primaryKey({ columns: [t.day, t.app_id] }),
  index("daily_app_sources_app").on(t.app_id, t.day),
]);

export const dailySources = sqliteTable("daily_sources", {
  day: integer().notNull(),
  app_id: integer().notNull(),
  config_id: text().notNull(),
  sources: count(),
}, (t) => [
  primaryKey({ columns: [t.day, t.app_id, t.config_id] }),
  index("daily_sources_app").on(t.app_id, t.config_id, t.day),
]);

/** Rejected uploads and sessions per day and reason. No request details. */
export const dailyRejects = sqliteTable("daily_rejects", {
  day: integer().notNull(),
  reason: text().notNull(),
  count: count(),
}, (t) => [primaryKey({ columns: [t.day, t.reason] })]);

/** The cron's daily anomaly summary (JSON), kept with the totals. */
export const dailyReports = sqliteTable("daily_reports", {
  day: integer().primaryKey(),
  report: text().notNull(),
});

/**
 * Emergency switch that needs no deploy:
 *   wrangler d1 execute limen-telemetry --remote \
 *     --command "INSERT OR REPLACE INTO controls VALUES ('uploads', 'paused')"
 */
export const controls = sqliteTable("controls", {
  name: text().primaryKey(),
  value: text().notNull(),
});

/** Short-lived join for a player's separate rating. Never exposed publicly. */
export const ratingSessions = sqliteTable("rating_sessions", {
  event_id: text().primaryKey(), day: integer().notNull(), app_id: integer().notNull(),
});
export const ratings = sqliteTable("ratings", {
  event_id: text().primaryKey(), day: integer().notNull(), app_id: integer().notNull(),
  rating: text().notNull(),
});
/** Aggregate ratings outlive the event join; updates subtract the previous choice. */
export const dailyRatings = sqliteTable("daily_ratings", {
  day: integer().notNull(), app_id: integer().notNull(), rating: text().notNull(), count: count(),
}, (t) => [primaryKey({ columns: [t.day, t.app_id, t.rating] })]);
export const requestVotes = sqliteTable("request_votes", {
  day: integer().notNull(), app_id: integer().notNull(), source: text().notNull(),
}, (t) => [primaryKey({ columns: [t.day, t.app_id, t.source] })]);
export const dailyRequests = sqliteTable("daily_requests", {
  day: integer().notNull(), app_id: integer().notNull(), votes: count(),
}, (t) => [primaryKey({ columns: [t.day, t.app_id] })]);
export const antiCheat = sqliteTable("anti_cheat", {
  app_id: integer().primaryKey(), status: text().notNull(), checked_day: integer().notNull(),
});
export const alerts = sqliteTable("alerts", {
  id: text().primaryKey(), day: integer().notNull(), kind: text().notNull(), detail: text().notNull(),
  delivered: count(),
});
/** Fixed, coarse dimensions only. Tags are swept after the finished day. */
export const sliceSources = sqliteTable("slice_sources", {
  day: integer().notNull(), app_id: integer().notNull(), kind: text().notNull(), value: text().notNull(), source: text().notNull(),
}, (t) => [primaryKey({ columns: [t.day, t.app_id, t.kind, t.value, t.source] })]);
export const dailySlices = sqliteTable("daily_slices", {
  day: integer().notNull(), app_id: integer().notNull(), kind: text().notNull(), value: text().notNull(),
  sessions: count(), sources: count(), worked: count(), interrupted: count(), played_seconds: count(),
  fps_unknown: count(), fps_under_20: count(), fps_20_30: count(), fps_30_45: count(), fps_45_60: count(), fps_60_90: count(), fps_90_up: count(),
  first_unknown: count(), first_under_10: count(), first_10_30: count(), first_30_60: count(), first_60_up: count(),
  converted: count(), fallback: count(), shader_wait_us: count(),
}, (t) => [primaryKey({ columns: [t.day, t.app_id, t.kind, t.value] })]);
/** Monthly random onboarding IDs, unrelated to session IDs; deleted after 30 days. */
export const setupSeen = sqliteTable("setup_seen", {
  install_id:text().notNull(),step:text().notNull(),day:integer().notNull(),
},(t)=>[primaryKey({columns:[t.install_id,t.step]})]);
export const dailySetup = sqliteTable("daily_setup", {
  day:integer().notNull(),step:text().notNull(),failure:text().notNull(),elapsed:text().notNull(),signed_in:text().notNull(),count:count(),
},(t)=>[primaryKey({columns:[t.day,t.step,t.failure,t.elapsed,t.signed_in]})]);

/** Quarantine capacity reserved before streaming; no address or recording ID. */
export const dailyShaderUploads=sqliteTable("daily_shader_uploads",{
  day:integer().primaryKey(),uploads:count(),bytes:count(),
});
