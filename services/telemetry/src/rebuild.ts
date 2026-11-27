// Rebuilds daily totals from raw R2 objects (raw_version 2). Each raw line is
// one accepted session in its validated form plus the upload's decisions, so
// a rebuild needs no source tags and repeats no cap or limit logic.
import { configId, FPS_COLUMNS, outcomeColumn, fpsColumn, firstFrameColumn, sessionSlices, type Outcome, settings, worked } from "./aggregate";
import type { Session } from "./validate";

export const RAW_VERSION = 2;

/** One NDJSON line of a raw object. `event` is the summary exactly as uploaded. */
export interface RawLine {
  raw_version: typeof RAW_VERSION;
  day: number;
  outcome: Omit<Outcome, "state">;
  session: Session;
  event: unknown;
}

type Counts = Record<string, number>;
const STAT_COLUMNS = ["sessions", "worked", "clean_exit", "game_crash", "launch_failure", "hang",
  "renderer_failure", "other_failure", "interrupted", "played_seconds", "fps_unknown", ...FPS_COLUMNS];

export interface Rebuilt {
  configs: Map<string, { route: string | null; settings: string }>;
  /** Key: day|app_id|config_id|runtime_version. */
  stats: Map<string, Counts>;
  /** Key: day|app_id|exception. */
  exceptions: Map<string, number>;
  /** Key: day|app_id. */
  appSources: Map<string, number>;
  /** Key: day|app_id|config_id. */
  configSources: Map<string, number>;
  slices: Map<string, Counts>;
  /** Lines skipped: other raw versions, or event IDs already seen. */
  skipped: number;
}

function add(map: Map<string, number>, key: string, by = 1) {
  map.set(key, (map.get(key) ?? 0) + by);
}

/** Pass raw objects' text in key order (`raw/<date>/…`). */
export async function rebuild(objects: string[]): Promise<Rebuilt> {
  const out: Rebuilt = { configs: new Map(), stats: new Map(), exceptions: new Map(), appSources: new Map(), configSources: new Map(), slices:new Map(), skipped: 0 };
  const seen = new Set<string>();
  for (const text of objects) {
    for (const line of text.split("\n")) {
      if (!line.trim()) continue;
      const raw = JSON.parse(line) as RawLine;
      if (raw.raw_version !== RAW_VERSION || seen.has(raw.session.event_id)) {
        out.skipped += 1;
        continue;
      }
      seen.add(raw.session.event_id);
      const s = raw.session;
      const text = settings(s);
      const id = await configId(text);
      out.configs.set(id, { route: s.requested_route, settings: text });
      const key = `${raw.day}|${s.app_id}|${id}|${s.runtime_version ?? ""}`;
      const row = out.stats.get(key) ?? Object.fromEntries(STAT_COLUMNS.map((c) => [c, 0]));
      row.sessions += 1;
      row.worked += worked(s) ? 1 : 0;
      row[outcomeColumn(s)] += 1;
      row.played_seconds += s.duration_seconds;
      row[fpsColumn(s.frame_p50_us)] += 1;
      out.stats.set(key, row);
      if (raw.outcome.exception_recorded && s.windows_exception) add(out.exceptions, `${raw.day}|${s.app_id}|${s.windows_exception}`);
      if (raw.outcome.new_title_source) add(out.appSources, `${raw.day}|${s.app_id}`);
      if (raw.outcome.new_config_source) add(out.configSources, `${raw.day}|${s.app_id}|${id}`);
      for(const [kind,value] of sessionSlices(s)) {
        // Before c23 no slice provenance existed. Do not guess sender counts.
        if(!raw.outcome.new_slice_sources)continue;
        const key=`${raw.day}|${s.app_id}|${kind}|${value}`;
        const row=out.slices.get(key)??Object.fromEntries(["sessions","sources","worked","interrupted","played_seconds","fps_unknown",...FPS_COLUMNS,"first_unknown","first_under_10","first_10_30","first_30_60","first_60_up","converted","fallback","shader_wait_us"].map((c)=>[c,0]));
        row.sessions++;row.sources+=raw.outcome.new_slice_sources[`${kind}|${value}`]?1:0;row.worked+=worked(s)?1:0;row.interrupted+=s.outcome==="interrupted"?1:0;row.played_seconds+=s.duration_seconds;
        row[fpsColumn(s.frame_p50_us)]++;row[firstFrameColumn(s.first_frame_ms)]++;row.converted+=s.converted??0;row.fallback+=s.fallback??0;row.shader_wait_us+=s.health?.shader_wait_us??0;
        out.slices.set(key,row);
      }
    }
  }
  return out;
}

const quote = (v: string | number | null) => (v === null ? "NULL" : typeof v === "number" ? String(v) : `'${v.replaceAll("'", "''")}'`);

/** SQL that loads a rebuild into an empty scratch database with the same migrations. */
export function rebuildSql(r: Rebuilt): string {
  const lines: string[] = [];
  for (const [id, c] of r.configs) lines.push(`INSERT INTO configs VALUES (${quote(id)}, ${quote(c.route)}, ${quote(c.settings)});`);
  for (const [key, row] of r.stats) {
    const [day, app, config, runtime] = key.split("|");
    lines.push(`INSERT INTO daily_stats (day, app_id, config_id, runtime_version, ${STAT_COLUMNS.join(", ")}) VALUES (${day}, ${app}, ${quote(config)}, ${quote(runtime)}, ${STAT_COLUMNS.map((c) => row[c]).join(", ")});`);
  }
  for (const [key, n] of r.exceptions) {
    const [day, app, code] = key.split("|");
    lines.push(`INSERT INTO daily_exceptions VALUES (${day}, ${app}, ${quote(code)}, ${n});`);
  }
  for (const [key, n] of r.appSources) {
    const [day, app] = key.split("|");
    lines.push(`INSERT INTO daily_app_sources VALUES (${day}, ${app}, ${n});`);
  }
  for (const [key, n] of r.configSources) {
    const [day, app, config] = key.split("|");
    lines.push(`INSERT INTO daily_sources VALUES (${day}, ${app}, ${quote(config)}, ${n});`);
  }
  for(const [key,row] of r.slices) {
    const [day,app,kind,value]=key.split("|");const columns=Object.keys(row);
    lines.push(`INSERT INTO daily_slices (day,app_id,kind,value,${columns.join(",")}) VALUES (${day},${app},${quote(kind)},${quote(value)},${columns.map((c)=>row[c]).join(",")});`);
  }
  return lines.join("\n") + "\n";
}
