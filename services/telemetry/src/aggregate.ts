import type { Session } from "./validate";

export const FPS_COLUMNS = ["fps_under_20", "fps_20_30", "fps_30_45", "fps_45_60", "fps_60_90", "fps_90_up"] as const;
const FPS_LIMITS = [20, 30, 45, 60, 90];
/** A session "worked" when it ended normally after at least two minutes of play. */
export const WORKED_SECONDS = 120;

export function dayNumber(ms: number): number {
  return Math.floor(ms / 86_400_000);
}

export function fpsColumn(p50Us: number | null): string {
  if (p50Us === null) return "fps_unknown";
  const fps = 1_000_000 / p50Us;
  const index = FPS_LIMITS.findIndex((limit) => fps < limit);
  return FPS_COLUMNS[index === -1 ? FPS_COLUMNS.length - 1 : index];
}

export function outcomeColumn(session: Session): string {
  switch (session.outcome) {
    case "clean-exit": return "clean_exit";
    case "game-crash": return "game_crash";
    case "launch-failure": return "launch_failure";
    case "hang": return "hang";
    case "renderer-failure": return "renderer_failure";
    case "interrupted": return "interrupted";
    default: return "other_failure";
  }
}

export function worked(session: Session): boolean {
  return session.outcome === "clean-exit" && session.outcomes.length === 1
    && session.duration_seconds >= WORKED_SECONDS;
}

/** The choices a player can make for one game, in a stable order. */
export function settings(session: Session): string {
  const p = session.policy;
  return JSON.stringify({
    route: session.requested_route,
    faster_shader_preparation: p?.faster_shader_preparation ?? null,
    background_shader_mode: p?.background_shader_mode ?? null,
    compute_at_load: p?.compute_at_load ?? null,
    cold_draws: p?.cold_draws
      ? [p.cold_draws.mode, p.cold_draws.wait_ms, p.cold_draws.repeated_targets_only, p.cold_draws.skip_occlusion]
      : null,
  });
}

export async function configId(text: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return [...new Uint8Array(digest).slice(0, 8)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

/** Daily limits applied inside the upload transaction. */
export interface Limits {
  /** Sessions one source tag may add per game per UTC day. */
  sourceSessions: number;
  /** New game × settings × runtime rows per day (bounds titles and settings). */
  dailyRows: number;
  /** Different games per day. */
  dailyTitles: number;
  /** Different (game, exception code) keys per day. */
  dailyExceptionKeys: number;
}

/** Per-session result, read from the statement changes of one upload batch. */
export interface Outcome {
  state: "accepted" | "duplicate" | "capped" | "over-limit";
  exception_recorded: boolean;
  new_title_source: boolean;
  new_config_source: boolean;
  new_slice_sources?: Record<string, boolean>;
}

/** Fixed dimensions; no paths, account identifiers or typed player values. */
export function sessionSlices(session: Session): [string,string][] {
  const slices:[string,string][]=[["all","all"]];
  slices.push(["outcome",outcomeColumn(session)]);
  if(session.app_version)slices.push(["version",session.app_version]);
  if(session.mac_class) {
    slices.push(["chip",session.mac_class.chip],["chip-memory",`${session.mac_class.chip}/${session.mac_class.memory_gb}`]);
    if(session.frame_p50_us!==null)slices.push(["chip-fps",session.mac_class.chip],["chip-memory-fps",`${session.mac_class.chip}/${session.mac_class.memory_gb}`]);
    if((session.health?.memory_pressure_events??0)>0)slices.push(["memory-pressure-memory",`${session.mac_class.chip}/${session.mac_class.memory_gb}`]);
  }
  if(session.first_frame_ms!==null)slices.push(["first-frame","all"]);
  if(session.windows_exception)slices.push(["exception",session.windows_exception]);
  for(const [name,count] of Object.entries(session.setting_changes??{}))if(count>0)slices.push(["setting-change",name]);
  const h=session.health,c=session.conditions;
  if(h?.vm_start_ms!=null)slices.push(["vm-start",h.vm_start_ms<10000?"under-10s":h.vm_start_ms<30000?"10-30s":h.vm_start_ms<60000?"30-60s":"60s-up"]);
  for(const [kind,value] of Object.entries({
    resolution:c?.resolution,refresh:c?.refresh,window:c?.window,power:c?.power,
    "low-power":c?.low_power_mode,"thermal-pressure":c?.thermal_pressure,
    "vm-failed":h?.vm_failed,"limen-failed":h?.limen_failed,"force-stopped":h?.force_stopped,
    "memory-pressure":h?.memory_pressure_events==null?null:h.memory_pressure_events>0,
    "out-of-memory":h?.out_of_memory_events==null?null:h.out_of_memory_events>0,
    "route-mismatch":session.route_mismatch,
  }))if(value!=null)slices.push([kind,String(value)]);
  return slices;
}

export function firstFrameColumn(ms:number|null):string {
  return ms===null?"first_unknown":ms<10000?"first_under_10":ms<30000?"first_10_30":ms<60000?"first_30_60":"first_60_up";
}

/** Index of each meaningful statement in a session's group. */
const STEP = { seen: 0, overLimit: 1, cap: 2, exception: 6, appSource: 6, configSource: 8 } as const;

export function statementCount(session: Session): number {
  return (session.windows_exception ? 12 : 11) + 2*sessionSlices(session).length;
}

/**
 * One atomic group per session (D1 runs a batch as one transaction). The event
 * ID row's `state` carries the decision through the group: 'pending' when new,
 * then 'over-limit', 'capped' or 'counted', and 'accepted' at the end, so a
 * retry or an in-batch duplicate never counts again. Only a counted session
 * touches configs, totals, exception codes or source counts.
 */
export async function sessionStatements(
  db: D1Database, session: Session, day: number, source: string, limits: Limits,
): Promise<D1PreparedStatement[]> {
  const text = settings(session);
  const id = await configId(text);
  const outcome = outcomeColumn(session);
  const fps = fpsColumn(session.frame_p50_us);
  const app = session.app_id;
  const runtime = session.runtime_version ?? "";
  const event = session.event_id;
  const counted = "EXISTS (SELECT 1 FROM seen_events WHERE event_id = ? AND state = 'counted')";
  const statements = [
    db.prepare("INSERT OR IGNORE INTO seen_events (event_id, day, state) VALUES (?, ?, 'pending')").bind(event, day),
    // A new row (game × settings × runtime) or a new game must fit the day's limits.
    db.prepare(
      `UPDATE seen_events SET state = 'over-limit' WHERE event_id = ? AND state = 'pending'
       AND NOT EXISTS (SELECT 1 FROM daily_stats WHERE day = ? AND app_id = ? AND config_id = ? AND runtime_version = ?)
       AND ((SELECT COUNT(*) FROM daily_stats WHERE day = ?) >= ?
         OR (NOT EXISTS (SELECT 1 FROM daily_app_sources WHERE day = ? AND app_id = ?)
             AND (SELECT COUNT(*) FROM daily_app_sources WHERE day = ?) >= ?))`,
    ).bind(event, day, app, id, runtime, day, limits.dailyRows, day, app, day, limits.dailyTitles),
    // The sender's daily allowance for this game; changes() is 0 once spent.
    db.prepare(
      `INSERT INTO source_caps (day, source, app_id, sessions)
       SELECT ?, ?, ?, 1 WHERE EXISTS (SELECT 1 FROM seen_events WHERE event_id = ? AND state = 'pending')
       ON CONFLICT (day, source, app_id) DO UPDATE SET sessions = sessions + 1 WHERE sessions < ?`,
    ).bind(day, source, app, event, limits.sourceSessions),
    db.prepare(
      `UPDATE seen_events SET state = CASE WHEN changes() = 1 THEN 'counted' ELSE 'capped' END
       WHERE event_id = ? AND state = 'pending'`,
    ).bind(event),
    db.prepare(`INSERT OR IGNORE INTO configs (config_id, route, settings) SELECT ?, ?, ? WHERE ${counted}`)
      .bind(id, session.requested_route, text, event),
    db.prepare(
      `INSERT INTO daily_stats (day, app_id, config_id, runtime_version, sessions, worked, ${outcome}, played_seconds, ${fps})
       SELECT ?, ?, ?, ?, 1, ?, 1, ?, 1 WHERE ${counted}
       ON CONFLICT (day, app_id, config_id, runtime_version) DO UPDATE SET
         sessions = sessions + 1, worked = worked + excluded.worked,
         ${outcome} = ${outcome} + 1, played_seconds = played_seconds + excluded.played_seconds,
         ${fps} = ${fps} + 1`,
    ).bind(day, app, id, runtime, worked(session) ? 1 : 0, session.duration_seconds, event),
  ];
  if (session.windows_exception) {
    // A counted session whose code would exceed the day's key limit is kept without it.
    statements.push(db.prepare(
      `INSERT INTO daily_exceptions (day, app_id, exception, count)
       SELECT ?, ?, ?, 1 WHERE ${counted}
         AND (EXISTS (SELECT 1 FROM daily_exceptions WHERE day = ? AND app_id = ? AND exception = ?)
              OR (SELECT COUNT(*) FROM daily_exceptions WHERE day = ?) < ?)
       ON CONFLICT (day, app_id, exception) DO UPDATE SET count = count + 1`,
    ).bind(day, app, session.windows_exception, event, day, app, session.windows_exception, day, limits.dailyExceptionKeys));
  }
  statements.push(
    // The first counted session from this source for this game today.
    db.prepare(
      `INSERT INTO daily_app_sources (day, app_id, sources)
       SELECT ?, ?, 1 WHERE ${counted}
         AND (SELECT sessions FROM source_caps WHERE day = ? AND source = ? AND app_id = ?) = 1
       ON CONFLICT (day, app_id) DO UPDATE SET sources = sources + 1`,
    ).bind(day, app, event, day, source, app),
    db.prepare(`INSERT OR IGNORE INTO source_configs (day, source, app_id, config_id) SELECT ?, ?, ?, ? WHERE ${counted}`)
      .bind(day, source, app, id, event),
    db.prepare(
      `INSERT INTO daily_sources (day, app_id, config_id, sources) SELECT ?, ?, ?, 1 WHERE changes() = 1
       ON CONFLICT (day, app_id, config_id) DO UPDATE SET sources = sources + 1`,
    ).bind(day, app, id),
  );
  for(const [kind,value] of sessionSlices(session)) {
    const first=firstFrameColumn(session.first_frame_ms);
    // Cap novel dimensions as well as the original settings rows. Missing
    // slices fold into their parent; they never stop a valid summary counting.
    const room="(EXISTS (SELECT 1 FROM daily_slices WHERE day=? AND app_id=? AND kind=? AND value=?) OR (SELECT COUNT(*) FROM daily_slices WHERE day=?) < 20000)";
    statements.push(
      db.prepare(`INSERT OR IGNORE INTO slice_sources (day,app_id,kind,value,source) SELECT ?,?,?,?,? WHERE ${counted} AND ${room}`).bind(day,app,kind,value,source,event,day,app,kind,value,day),
      db.prepare(`INSERT INTO daily_slices (day,app_id,kind,value,sessions,sources,worked,interrupted,played_seconds,${fps},${first},converted,fallback,shader_wait_us)
        SELECT ?,?,?,?,1,changes(),?,?,?,1,1,?,?,? WHERE ${counted} AND ${room}
        ON CONFLICT(day,app_id,kind,value) DO UPDATE SET sessions=sessions+1,sources=sources+excluded.sources,worked=worked+excluded.worked,
        interrupted=interrupted+excluded.interrupted,played_seconds=played_seconds+excluded.played_seconds,${fps}=${fps}+1,${first}=${first}+1,
        converted=converted+excluded.converted,fallback=fallback+excluded.fallback,shader_wait_us=shader_wait_us+excluded.shader_wait_us`)
        .bind(day,app,kind,value,worked(session)?1:0,session.outcome==="interrupted"?1:0,session.duration_seconds,session.converted??0,session.fallback??0,session.health?.shader_wait_us??0,event,day,app,kind,value,day),
    );
  }
  statements.push(
    db.prepare(`INSERT OR IGNORE INTO rating_sessions (event_id,day,app_id) SELECT ?,?,? WHERE ${counted}`).bind(event,day,app,event),
    db.prepare("UPDATE seen_events SET state = 'accepted' WHERE event_id = ? AND state = 'counted'").bind(event),
  );
  return statements;
}

/** Reads one session's outcome from its group's results. */
export function sessionOutcome(session: Session, results: D1Result[], offset: number): Outcome {
  const changed = (step: number) => results[offset + step].meta.changes === 1;
  const shift = session.windows_exception ? 1 : 0;
  const state = !changed(STEP.seen) ? "duplicate"
    : changed(STEP.overLimit) ? "over-limit"
    : changed(STEP.cap) ? "accepted" : "capped";
  return {
    state,
    exception_recorded: state === "accepted" && shift === 1 && changed(STEP.exception),
    new_title_source: state === "accepted" && changed(STEP.appSource + shift),
    new_config_source: state === "accepted" && changed(STEP.configSource + shift),
    new_slice_sources: Object.fromEntries(sessionSlices(session).map(([kind,value],index)=>[`${kind}|${value}`,state==="accepted"&&changed(9+shift+index*2)])),
  };
}
