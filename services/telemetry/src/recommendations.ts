import { sql } from "drizzle-orm";
import type { Database } from "./db";
import { FPS_COLUMNS } from "./aggregate";
import { WINDOW_DAYS, type Minimum } from "./titles";

/** One bounded query, including both winners per title. Sender floors apply
 * to each combination, just as they do in titleSummary. No caller data. */
export async function recommendations(db: Database, now: number, minimum: Minimum) {
  const since = Math.floor(now / 86_400_000) - WINDOW_DAYS;
  const rows = await db.all<{
    app_id: number; settings: string; sessions: number; worked: number;
    popular_rank: number; working_rank: number;
  } & Record<(typeof FPS_COLUMNS)[number], number>>(sql`
    WITH senders AS (
      SELECT app_id, config_id, SUM(sources) AS sources FROM daily_sources
      WHERE day >= ${since} GROUP BY app_id, config_id
    ), combinations AS (
      SELECT d.app_id, d.config_id, c.settings, SUM(d.sessions) AS sessions,
        CASE WHEN SUM(d.sessions - d.interrupted) > 0
          THEN 1.0 * SUM(d.worked) / SUM(d.sessions - d.interrupted) ELSE 0 END AS worked,
        ${sql.raw(FPS_COLUMNS.map((key) => `SUM(d.${key}) AS ${key}`).join(", "))}
      FROM daily_stats d JOIN configs c USING (config_id)
      JOIN senders s ON s.app_id = d.app_id AND s.config_id = d.config_id
      WHERE d.day >= ${since} AND s.sources >= ${minimum.sources}
      GROUP BY d.app_id, d.config_id HAVING SUM(d.sessions) >= ${minimum.sessions}
    ), games AS (
      SELECT app_id FROM combinations GROUP BY app_id
      ORDER BY SUM(sessions) DESC, app_id LIMIT 2000
    ), ranked AS (
      SELECT *, ROW_NUMBER() OVER (PARTITION BY app_id ORDER BY sessions DESC, config_id) AS popular_rank,
        ROW_NUMBER() OVER (PARTITION BY app_id ORDER BY worked DESC, sessions DESC, config_id) AS working_rank
      FROM combinations WHERE app_id IN (SELECT app_id FROM games)
    ) SELECT * FROM ranked WHERE popular_rank = 1 OR (working_rank = 1 AND worked > 0)
    ORDER BY app_id
  `);
  function describe(row: (typeof rows)[number]) {
    const measured = FPS_COLUMNS.reduce((n, key) => n + row[key], 0);
    let running = 0;
    const median = FPS_COLUMNS.find((key) => (running += row[key]) * 2 >= measured && measured > 0);
    return {
      settings: JSON.parse(row.settings) as {
        route: string | null; faster_shader_preparation: boolean | null;
        background_shader_mode: string | null; compute_at_load: boolean | null;
        cold_draws: [string, number, boolean, boolean] | null;
      },
      sessions: row.sessions,
      worked: Math.round(row.worked * 1000) / 1000,
      median: median?.replace("fps_", "").replaceAll("_", "-") ?? null,
    };
  }
  type Choice = ReturnType<typeof describe>;
  const games = new Map<number, { steam_app_id: number; working: Choice | null; popular: Choice | null }>();
  for (const row of rows) {
    const game = games.get(row.app_id) ?? { steam_app_id: row.app_id, working: null, popular: null };
    if (row.popular_rank === 1) game.popular = describe(row);
    if (row.working_rank === 1 && row.worked > 0) game.working = describe(row);
    games.set(row.app_id, game);
  }
  return { generated: new Date(now).toISOString(), window_days: WINDOW_DAYS, games: [...games.values()] };
}

export type Recommendations = Awaited<ReturnType<typeof recommendations>>;
