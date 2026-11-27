// Community API. No caller address, cookie or user agent is stored.
import { Hono, type Context } from "hono";
import * as z from "zod/mini";
import type { App, Env } from "./index";
import { authorized, readBody } from "./index";
import { sourceTag } from "./abuse";
import { dayNumber } from "./aggregate";
import { titleList, type Minimum } from "./titles";
import { recommendations } from "./recommendations";

const PRIVATE = { "cache-control": "no-store" };
const PUBLIC = { "cache-control": "public, max-age=3600", "access-control-allow-origin": "*" };
const SITE = "https://limen-docs.pages.dev";
const ratingSchema = z.strictObject({
  schema_version: z.literal(1), event_id: z.string().check(z.regex(/^[a-fA-F0-9]{32,64}$/)),
  rating: z.enum(["perfect", "playable", "issues", "broken"]),
});
const requestSchema = z.strictObject({ steam_app_id: z.int().check(z.minimum(1), z.maximum(0xffffffff), z.refine((n) => n !== 480)) });
const setupSchema=z.strictObject({schema_version:z.literal(1),install_id:z.string().check(z.regex(/^[0-9a-f]{32}$/)),step:z.enum(["setup-started","runtime-downloaded","linux-started","steam-signed-in","first-game-launched","first-frame-shown"]),elapsed_seconds:z.int().check(z.minimum(0),z.maximum(31*86400)),failure_kind:z.nullable(z.enum(["download","storage","network","vm","steam","launch","renderer","other"])),steam_signed_in:z.nullable(z.boolean())});
type Rating = "perfect" | "playable" | "issues" | "broken";

/** Fails wins over Issues; anti-cheat wins over sample size. No threshold tuning. */
export function compatibilityStatus(worked: number, ratings: Partial<Record<Rating, number>>, enough: boolean, blocked: boolean) {
  if (blocked) return "Blocked by anti-cheat";
  if (!enough) return "Not enough reports";
  const total = Object.values(ratings).reduce((a, b) => a + b, 0);
  const broken = total ? (ratings.broken ?? 0) / total : 0;
  const issues = total ? (ratings.issues ?? 0) / total : 0;
  if (worked < 0.4 || broken >= 0.5) return "Fails";
  if (worked >= 0.8 && broken <= 0.1 && issues < 0.3) return "Runs";
  return "Runs with issues";
}

async function writeGate(c: Context<App>, scope: string) {
  const { env } = c;
  const ip = c.req.header("cf-connecting-ip");
  if (!env.UPLOAD_LIMIT || !env.GLOBAL_UPLOAD_LIMIT || !env.SOURCE_TAG_SECRET || env.SOURCE_TAG_SECRET.length < 32) return 503;
  if (!ip) return 403;
  if (env.UPLOADS_ENABLED === "false") return 503;
  const paused = await env.DB.prepare("SELECT value FROM controls WHERE name IN ('uploads', ?)").bind(scope).all<{value: string}>();
  if (paused.results.some((r) => r.value === "paused")) return 503;
  if (!(await env.UPLOAD_LIMIT.limit({ key: ip })).success || !(await env.GLOBAL_UPLOAD_LIMIT.limit({ key: "all" })).success) return 429;
  if (!(c.req.header("content-type") ?? "").startsWith("application/json")) return 415;
  return null;
}
async function body(c: Context<App>, max = 2048): Promise<unknown> {
  const bytes = await readBody(c.req.raw, max);
  if (bytes === null) return null;
  try { return JSON.parse(new TextDecoder("utf-8", { fatal: true, ignoreBOM: false }).decode(bytes)); } catch { return null; }
}
async function readGate(c: Context<App>) {
  const ip = c.req.header("cf-connecting-ip");
  if (!ip || !c.env.READ_LIMIT) return 503;
  return (await c.env.READ_LIMIT.limit({ key: ip })).success ? null : 429;
}
function floors(env: Env): Minimum {
  return { sessions: Math.max(5, Number(env.PUBLIC_MINIMUM_SESSIONS) || 5), sources: Math.max(3, Number(env.PUBLIC_MINIMUM_SOURCES) || 3) };
}
const share = (n: number, d: number) => d > 0 ? Math.round(1000 * n / d) / 1000 : 0;
const sumColumns = ["sessions", "sources", "worked", "interrupted", "played_seconds", "fps_unknown", "fps_under_20", "fps_20_30", "fps_30_45", "fps_45_60", "fps_60_90", "fps_90_up", "first_unknown", "first_under_10", "first_10_30", "first_30_60", "first_60_up", "converted", "fallback", "shader_wait_us"];

export async function compatibility(env: Env, db: Context<App>["var"]["db"], now: number, minimum = floors(env)) {
  const today = dayNumber(now);
  const list = await titleList(db, today, minimum);
  const recs = await recommendations(db, now, minimum);
  // Bounded by the daily ingestion caps and the 90-day window. No individual events returned.
  const [codes, slices, rated, cheats, outcomes, recent] = await Promise.all([
    env.DB.prepare("SELECT app_id, exception, SUM(count) AS n FROM daily_exceptions WHERE day >= ? GROUP BY app_id, exception").bind(today - 90).all<{app_id: number; exception: string; n: number}>(),
    env.DB.prepare(`SELECT app_id, kind, value, ${sumColumns.map((c) => `SUM(${c}) AS ${c}`).join(",")} FROM daily_slices WHERE day >= ? GROUP BY app_id, kind, value HAVING SUM(sessions) >= ? AND SUM(sources) >= ?`).bind(today - 90, minimum.sessions, minimum.sources).all<Record<string, string | number>>(),
    env.DB.prepare("SELECT app_id, rating, SUM(count) AS n FROM daily_ratings WHERE day >= ? GROUP BY app_id, rating").bind(today - 90).all<{app_id: number; rating: Rating; n: number}>(),
    env.DB.prepare("SELECT app_id, status FROM anti_cheat").all<{app_id: number; status: string}>(),
    env.DB.prepare("SELECT app_id, SUM(game_crash) AS crash, SUM(hang) AS hang, SUM(launch_failure) AS launch, SUM(renderer_failure) AS renderer, SUM(sessions)-SUM(interrupted) AS judged FROM daily_stats WHERE day >= ? GROUP BY app_id").bind(today - 90).all<{app_id:number;crash:number;hang:number;launch:number;renderer:number;judged:number}>(),
    env.DB.prepare("SELECT app_id, CASE WHEN day>=? THEN 7 ELSE 30 END AS period, SUM(sessions) AS sessions,SUM(sources) AS sources,SUM(played_seconds) AS seconds FROM daily_slices WHERE kind='all' AND day>=? GROUP BY app_id,period").bind(today-6,today-29).all<{app_id:number;period:number;sessions:number;sources:number;seconds:number}>(),
  ]);
  const games = list.titles.map((t) => {
    const rows = slices.results.filter((r) => r.app_id === t.steam_app_id);
    const ratingSlice = rows.find((r) => r.kind === "rating");
    const ratings = ratingSlice ? Object.fromEntries(rated.results.filter((r) => r.app_id === t.steam_app_id).map((r) => [r.rating, r.n])) : {};
    const anti_cheat = cheats.results.find((r) => r.app_id === t.steam_app_id)?.status ?? "unknown";
    const choice = recs.games.find((r) => r.steam_app_id === t.steam_app_id);
    const measured = (r: Record<string, string | number>, prefix: string) => {
      const fields = sumColumns.filter((c) => c.startsWith(prefix) && !c.endsWith("unknown"));
      const total = fields.reduce((n, k) => n + Number(r[k]), 0);
      let n = 0;
      return fields.find((k) => (n += Number(r[k])) * 2 >= total && total > 0)?.slice(prefix.length).replaceAll("_", "-") ?? null;
    };
    const failure = outcomes.results.find((r) => r.app_id === t.steam_app_id);
    // Error codes need their own sender/session floor, like chip and version slices.
    const exceptions = codes.results.filter((r) => r.app_id === t.steam_app_id && rows.some((s) => s.kind === "exception" && s.value === r.exception))
      .sort((a, b) => b.n - a.n).slice(0, 10).map((r) => ({ code: r.exception, share: share(r.n, t.sessions) }));
    const windows=[7,30].flatMap((days)=>{
      const matching=recent.results.filter((r)=>r.app_id===t.steam_app_id&&(days===30||r.period===7));
      const sessions=matching.reduce((n,r)=>n+r.sessions,0),sources=matching.reduce((n,r)=>n+r.sources,0);
      return sessions>=minimum.sessions&&sources>=minimum.sources?[{days,sessions,hours_played:Math.round(matching.reduce((n,r)=>n+r.seconds,0)/360)/10}]:[];
    });
    const versions=rows.filter((r)=>r.kind==="version").map((r)=>({version:String(r.value),sessions:Number(r.sessions),worked:share(Number(r.worked),Number(r.sessions)-Number(r.interrupted))})).sort((a,b)=>a.version.localeCompare(b.version,undefined,{numeric:true}));
    const latest=versions.at(-1),previous=versions.at(-2);
    const newly_working=anti_cheat!=="blocked"&&latest&&previous&&latest.worked>=0.8&&previous.worked<0.8?{since_version:latest.version,previous_worked:previous.worked,worked:latest.worked}:null;
    return { ...t, status: compatibilityStatus(t.worked, ratings, true, anti_cheat === "blocked"), ratings,
      anti_cheat, working: choice?.working ?? null, popular: choice?.popular ?? null,
      chips: rows.filter((r) => r.kind === "chip" || r.kind === "chip-memory").map((r) => ({ tier: r.value, sessions: r.sessions,
        worked: share(Number(r.worked), Number(r.sessions) - Number(r.interrupted)), frame_rate_band: rows.find((m)=>m.kind===r.kind+'-fps'&&m.value===r.value)?measured(rows.find((m)=>m.kind===r.kind+'-fps'&&m.value===r.value)!, "fps_"):null })),
      time_to_first_frame_band: rows.find((r) => r.kind === "first-frame") ? measured(rows.find((r) => r.kind === "first-frame")!, "first_") : null,
      failures: failure ? Object.fromEntries(([['crash','game_crash',failure.crash],['hang','hang',failure.hang],['failed-launch','launch_failure',failure.launch],['renderer','renderer_failure',failure.renderer]] as const).filter(([,kind])=>rows.some((r)=>r.kind==='outcome'&&r.value===kind)).map(([name,,count])=>[name,share(count,failure.judged)])) : {}, windows_errors: exceptions,
      versions, newly_working, recent:windows,
      hours_played: rows.find((r) => r.kind === "all") ? Math.round(Number(rows.find((r) => r.kind === "all")!.played_seconds) / 360) / 10 : null,
    };
  });
  const tiers=[...new Set(games.flatMap((g)=>g.chips.map((c)=>String(c.tier))))].sort();
  const buyer_view=tiers.map((tier)=>{
    const tested=games.flatMap((g)=>g.chips.filter((c)=>c.tier===tier).map((c)=>({game:g.steam_app_id,...c})));
    const bands=tested.flatMap((c)=>c.frame_rate_band?[c.frame_rate_band]:[]).sort();
    return {tier,tested_games:tested.length,runs_share:share(tested.filter((c)=>c.worked>=0.8).length,tested.length),frame_rate_bands:Object.fromEntries([...new Set(bands)].map((band)=>[band,bands.filter((b)=>b===band).length]))};
  });
  // A memory warning needs its own floor, then joins only public games.
  const memory_pressure=slices.results.filter((r)=>r.kind==="memory-pressure-memory"&&games.some((g)=>g.steam_app_id===r.app_id)).map((r)=>({steam_app_id:r.app_id,tier:r.value,sessions:r.sessions}));
  const memory_guidance=games.filter((g)=>memory_pressure.some((p)=>p.steam_app_id===g.steam_app_id&&String(p.tier).endsWith('/8'))&&g.chips.some((c)=>Number(String(c.tier).split('/')[1])>=16&&c.worked>=0.8)).map((g)=>({steam_app_id:g.steam_app_id,recommended_memory_gb:16,reason:"Memory pressure on 8 GB; better results on 16 GB or more."}));
  return { generated: new Date(now).toISOString(), window_days: 90, minimum_sessions: minimum.sessions, minimum_sources: minimum.sources, games,buyer_view,memory_pressure,memory_guidance,anti_cheat:cheats.results.filter((r)=>r.status==="blocked"),anti_cheat_source:{name:"AreWeAntiCheatYet",url:"https://github.com/AreWeAntiCheatYet/AreWeAntiCheatYet",license:"MIT",license_url:"https://github.com/AreWeAntiCheatYet/AreWeAntiCheatYet/blob/master/LICENSE"} };
}

export function communityRoutes() {
  return new Hono<App>()
    .post("/v1/admin/community/refresh",async(c)=>{
      if(!authorized(c.req.header("authorization"),c.env))return c.json({error:"not found"},404,PRIVATE);
      const rejected=await readGate(c);if(rejected)return c.json({error:"unavailable"},rejected,PRIVATE);
      try {await refreshAntiCheat(c.env,c.var.now);}
      catch(error){return c.json({error:error instanceof Error?error.message:"anti-cheat refresh failed"},503,PRIVATE);}
      return c.json({refreshed:true},200,PRIVATE);
    })
    .post("/v1/setup-events",async(c)=>{
      const rejected=await writeGate(c,"setup-events");if(rejected)return c.json({error:"unavailable"},rejected,PRIVATE);
      const parsed=setupSchema.safeParse(await body(c));if(!parsed.success)return c.json({error:"invalid setup event"},400,PRIVATE);
      const s=parsed.data,day=dayNumber(c.var.now);
      if((s.step==="steam-signed-in")!==(s.steam_signed_in!==null))return c.json({error:"unexpected sign-in field"},400,PRIVATE);
      const elapsed=s.elapsed_seconds<10?"under-10s":s.elapsed_seconds<60?"10-60s":s.elapsed_seconds<300?"1-5m":s.elapsed_seconds<1800?"5-30m":"30m-up";
      const result=await c.env.DB.batch([
        c.env.DB.prepare("INSERT OR IGNORE INTO setup_seen SELECT ?,?,? WHERE (SELECT COUNT(*) FROM setup_seen WHERE day=?) < 10000").bind(s.install_id,s.step,day,day),
        c.env.DB.prepare("INSERT INTO daily_setup SELECT ?,?,?,?,?,1 WHERE changes()=1 ON CONFLICT(day,step,failure,elapsed,signed_in) DO UPDATE SET count=count+1").bind(day,s.step,s.failure_kind??"none",elapsed,s.steam_signed_in===null?"unknown":String(s.steam_signed_in)),
      ]);
      return c.json({counted:result[0].meta.changes===1},200,PRIVATE);
    })
    .post("/v1/ratings", async (c) => {
      const rejected = await writeGate(c, "ratings");
      if (rejected) return c.json({ error: "unavailable" }, rejected, PRIVATE);
      const parsed = ratingSchema.safeParse(await body(c));
      if (!parsed.success) return c.json({ error: "invalid rating" }, 400, PRIVATE);
      const e = parsed.data.event_id.toLowerCase();
      const day = dayNumber(c.var.now);
      const session = await c.env.DB.prepare("SELECT day, app_id FROM rating_sessions WHERE event_id = ? AND day >= ?").bind(e, day - 7).first<{day: number; app_id: number}>();
      if (!session) return c.json({ error: "session not found or expired" }, 404, PRIVATE);
      const tag = await sourceTag(c.env.SOURCE_TAG_SECRET!, c.req.header("cf-connecting-ip")!, day);
      const d = session.day, app = session.app_id;
      await c.env.DB.batch([
        c.env.DB.prepare("INSERT OR IGNORE INTO slice_sources VALUES (?, ?, 'rating', 'all', ?)").bind(day, app, tag),
        c.env.DB.prepare("INSERT INTO daily_slices (day,app_id,kind,value,sources) VALUES (?,?,'rating','all',changes()) ON CONFLICT(day,app_id,kind,value) DO UPDATE SET sources=sources+excluded.sources").bind(day, app),
        c.env.DB.prepare("UPDATE daily_slices SET sessions=sessions+1 WHERE day=? AND app_id=? AND kind='rating' AND value='all' AND NOT EXISTS (SELECT 1 FROM ratings WHERE event_id=?)").bind(day, app, e),
        c.env.DB.prepare("UPDATE daily_ratings SET count=count-1 WHERE day=? AND app_id=? AND rating=(SELECT rating FROM ratings WHERE event_id=?)").bind(d, app, e),
        c.env.DB.prepare("INSERT INTO ratings VALUES (?,?,?,?) ON CONFLICT(event_id) DO UPDATE SET rating=excluded.rating").bind(e,d,app,parsed.data.rating),
        c.env.DB.prepare("INSERT INTO daily_ratings VALUES (?,?,?,1) ON CONFLICT(day,app_id,rating) DO UPDATE SET count=count+1").bind(d,app,parsed.data.rating),
      ]);
      return c.json({ saved: true }, 200, PRIVATE);
    })
    .options("/v1/requests", (c) => c.body(null, 204, { "access-control-allow-origin": SITE, "access-control-allow-methods": "GET, POST", "access-control-allow-headers": "content-type" }))
    .post("/v1/requests", async (c) => {
      const origin = c.req.header("origin");
      if (origin && origin !== SITE) return c.json({ error: "forbidden" }, 403, PRIVATE);
      const rejected = await writeGate(c, "requests");
      if (rejected) return c.json({ error: "unavailable" }, rejected, PRIVATE);
      const parsed = requestSchema.safeParse(await body(c));
      if (!parsed.success) return c.json({ error: "invalid request" }, 400, PRIVATE);
      const day = dayNumber(c.var.now), id = parsed.data.steam_app_id;
      const tag = await sourceTag(c.env.SOURCE_TAG_SECRET!, c.req.header("cf-connecting-ip")!, day);
      const result = await c.env.DB.batch([
        c.env.DB.prepare("INSERT OR IGNORE INTO request_votes SELECT ?,?,? WHERE (SELECT COALESCE(SUM(votes),0) FROM daily_requests WHERE day=?) < 10000").bind(day,id,tag,day),
        c.env.DB.prepare("INSERT INTO daily_requests SELECT ?,?,1 WHERE changes()=1 ON CONFLICT(day,app_id) DO UPDATE SET votes=votes+1").bind(day,id),
      ]);
      return c.json({ counted: result[0].meta.changes === 1 }, 200, { ...PRIVATE, "access-control-allow-origin": SITE });
    })
    .get("/v1/requests", async (c) => {
      const rejected = await readGate(c);
      if (rejected) return c.json({ error: "unavailable" }, rejected, PRIVATE);
      const rows = await c.env.DB.prepare("SELECT app_id AS steam_app_id, SUM(votes) AS votes FROM daily_requests WHERE day >= ? GROUP BY app_id ORDER BY votes DESC, app_id LIMIT 100").bind(dayNumber(c.var.now)-90).all();
      return c.json({ games: rows.results }, 200, PUBLIC);
    })
    .get("/v1/compat/:id?", async (c) => {
      const rejected = await readGate(c);
      if (rejected) return c.json({ error: "unavailable" }, rejected, PRIVATE);
      const id = c.req.param("id");
      if (id && !/^[1-9][0-9]{0,9}$/.test(id)) return c.json({ error: "not found" }, 404, PRIVATE);
      const minimum=floors(c.env);
      const key = new Request(new URL(`/cache/compat-v3/${minimum.sessions}/${minimum.sources}`, c.req.url));
      let cached = await caches.default.match(key);
      if (!cached) {
        cached = new Response(JSON.stringify(await compatibility(c.env,c.var.db,c.var.now)), { headers: { ...PUBLIC, "content-type": "application/json" } });
        await caches.default.put(key, cached.clone());
      }
      const document = await cached.json() as Awaited<ReturnType<typeof compatibility>>;
      if (!id) return c.json(document, 200, PUBLIC);
      const game = document.games.find((g) => g.steam_app_id === Number(id));
      const cheat = await c.env.DB.prepare("SELECT status FROM anti_cheat WHERE app_id=?").bind(Number(id)).first<string>("status");
      return c.json(game ?? { steam_app_id: Number(id), status: cheat === "blocked" ? "Blocked by anti-cheat" : "Not enough reports", anti_cheat: cheat ?? "unknown" }, 200, PUBLIC);
    })
    .get("/v1/admin/compat", async (c) => {
      if (!authorized(c.req.header("authorization"), c.env)) return c.json({ error: "not found" },404,PRIVATE);
      const rejected = await readGate(c);
      if (rejected) return c.json({ error: "unavailable" },rejected,PRIVATE);
      return c.json(await compatibility(c.env,c.var.db,c.var.now,{sessions:1,sources:1}),200,PRIVATE);
    });
}

/** MIT data, only ID/status reused. Fetch/parse before replacing the last good copy. */
export async function refreshAntiCheat(env: Env, now: number, fetcher: typeof fetch = fetch) {
  // Workers implements manual/follow, but rejects the browser's error mode.
  // An HTTP redirect is rejected by the same !ok gate as every fetch error.
  const response = await fetcher("https://raw.githubusercontent.com/AreWeAntiCheatYet/AreWeAntiCheatYet/master/games.json", { redirect: "manual",headers:{"user-agent":"Limen compatibility service","accept":"application/json"}, signal: AbortSignal.timeout(30000) });
  if (!response.ok || Number(response.headers.get("content-length")) > 4*1024*1024) throw new Error("anti-cheat fetch failed");
  const bytes = await readBody(new Request("https://data.invalid", {method:"POST",body:response.body,duplex:"half"} as RequestInit),4*1024*1024);
  if (!bytes) throw new Error("anti-cheat data too large");
  const parsed = JSON.parse(new TextDecoder().decode(bytes)) as {storeIds?:{steam?:string};status?:string}[];
  if (!Array.isArray(parsed) || parsed.length < 100 || parsed.length > 10000) throw new Error("invalid anti-cheat data");
  const rows = parsed.filter((r) => /^[1-9][0-9]{0,9}$/.test(r.storeIds?.steam ?? "") && ["Denied","Broken","Supported","Running","Planned"].includes(r.status ?? ""));
  if (rows.length < 50) throw new Error("invalid anti-cheat catalogue");
  const statements = [env.DB.prepare("DELETE FROM anti_cheat")];
  // D1 allows at most 100 bound parameters per statement. Small multi-row
  // inserts also keep a full catalogue refresh within the Worker's CPU budget.
  for(let offset=0;offset<rows.length;offset+=30) {
    const chunk=rows.slice(offset,offset+30);
    statements.push(env.DB.prepare("INSERT OR REPLACE INTO anti_cheat VALUES "+chunk.map(()=>"(?,?,?)").join(",")).bind(...chunk.flatMap((r)=>[Number(r.storeIds!.steam),["Denied","Broken"].includes(r.status!)?"blocked":"not-blocked",dayNumber(now)])));
  }
  await env.DB.batch(statements);
}
