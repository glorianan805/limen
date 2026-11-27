import { env } from "cloudflare:test";
import { beforeEach, expect, it } from "vitest";
import { handle, retain } from "../src/index";
import { compatibilityStatus, refreshAntiCheat } from "../src/community";
import { detectAlerts } from "../src/alerts";
import fixture from "./fixtures/upload-event-full.json";
const now = Date.UTC(2026,10,3,12), day = Math.floor(now/86400000);
let counter = 0;
const ip = () => `198.18.${++counter >> 8}.${counter & 255}`;
async function request(path: string, value?: unknown, address = ip(), at = now) {
  return handle(new Request(`https://community.test${path}`, {method:value ? "POST":"GET",headers:{"cf-connecting-ip":address,"content-type":"application/json"},body:value ? JSON.stringify(value):undefined}),env,at);
}
beforeEach(async () => {
  await env.DB.batch(["daily_ratings","ratings","rating_sessions","request_votes","daily_requests","slice_sources","daily_slices","anti_cheat","setup_seen","daily_setup","alerts","daily_stats","daily_app_sources","daily_exceptions","daily_rejects","seen_events","source_caps","source_configs","daily_sources","configs"].map((t)=>env.DB.prepare(`DELETE FROM ${t}`)));
  await caches.default.delete(new Request("https://community.test/cache/compat-v3/5/3"));
});
it("uses the documented status thresholds and anti-cheat priority",()=>{
  expect(compatibilityStatus(1,{},false,false)).toBe("Not enough reports");
  expect(compatibilityStatus(1,{},false,true)).toBe("Blocked by anti-cheat");
  expect(compatibilityStatus(.8,{broken:1,perfect:9},true,false)).toBe("Runs");
  expect(compatibilityStatus(.4,{},true,false)).toBe("Runs with issues");
  expect(compatibilityStatus(.399,{},true,false)).toBe("Fails");
  expect(compatibilityStatus(1,{broken:5,perfect:5},true,false)).toBe("Fails");
});
it("joins ratings only to accepted sessions, replaces once, rejects expired and strict bodies",async()=>{
  const id = crypto.randomUUID().replaceAll("-","");
  const rating = {schema_version:1,event_id:id,rating:"perfect"};
  expect((await request("/v1/ratings",rating)).status).toBe(404);
  expect((await request("/v1/events",{schema_version:1,events:[{...fixture,event_id:id}]})).status).toBe(200);
  expect((await request("/v1/ratings",rating)).status).toBe(200);
  expect((await request("/v1/ratings",{...rating,rating:"broken"})).status).toBe(200);
  expect((await request("/v1/ratings",{...rating,rating:"broken"})).status).toBe(200);
  const rows = await env.DB.prepare("SELECT rating,count FROM daily_ratings ORDER BY rating").all();
  expect(rows.results).toEqual([{rating:"broken",count:1},{rating:"perfect",count:0}]);
  expect((await request("/v1/ratings",{...rating,extra:1})).status).toBe(400);
  expect((await request("/v1/ratings",rating,ip(),now+8*86400000)).status).toBe(404);
  await retain(env,now+8*86400000);
  expect(await env.DB.prepare("SELECT count(*) AS n FROM ratings").first("n")).toBe(0);
  expect(await env.DB.prepare("SELECT SUM(count) AS n FROM daily_ratings").first("n")).toBe(1);
});
it("counts one request per sender, game and day and enforces daily global cap",async()=>{
  const address = ip();
  expect(await (await request("/v1/requests",{steam_app_id:570},address)).json()).toEqual({counted:true});
  expect(await (await request("/v1/requests",{steam_app_id:570},address)).json()).toEqual({counted:false});
  expect(await (await request("/v1/requests",{steam_app_id:570},address,now+86400000)).json()).toEqual({counted:true});
  await env.DB.prepare("UPDATE daily_requests SET votes=10000 WHERE day=?").bind(day).run();
  expect(await (await request("/v1/requests",{steam_app_id:730})).json()).toEqual({counted:false});
  expect((await request("/v1/requests",{steam_app_id:480})).status).toBe(400);
  expect((await request("/v1/requests")).status).toBe(200);
});
it("rejects foreign origins and fails closed without rate bindings",async()=>{
  expect((await handle(new Request("https://community.test/v1/requests",{method:"POST",headers:{origin:"https://bad.test"},body:"{}"}),env,now)).status).toBe(403);
  expect((await handle(new Request("https://community.test/v1/compat"),{...env,READ_LIMIT:undefined},now)).status).toBe(503);
});
it("refreshes anti-cheat atomically, keeps old data after malformed downloads",async()=>{
  expect((await request('/v1/admin/community/refresh',{})).status).toBe(404);
  const data = Array.from({length:110},(_,i)=>({storeIds:{steam:String(7000+i)},status:i===0?"Denied":"Supported"}));
  await refreshAntiCheat(env,now, (async(_url:unknown,init:RequestInit)=>{expect(init.redirect).toBe('manual');return Response.json(data);}) as typeof fetch);
  expect(await env.DB.prepare("SELECT status FROM anti_cheat WHERE app_id=7000").first("status")).toBe("blocked");
  const game = await (await request("/v1/compat/7000")).json();
  expect(game).toMatchObject({status:"Blocked by anti-cheat"});
  await expect(refreshAntiCheat(env,now,(async()=>Response.json([])) as typeof fetch)).rejects.toThrow();
  expect(await env.DB.prepare("SELECT count(*) AS n FROM anti_cheat").first("n")).toBe(110);
});
it("accepts coarse hardware, rejects fine identifiers, and folds below-floor chip results into all Macs",async()=>{
  const events=Array.from({length:5},()=>({...fixture,event_id:crypto.randomUUID().replaceAll("-","")}));
  for(let i=0;i<events.length;i++)expect((await request("/v1/events",{schema_version:1,events:[events[i]]},ip())).status).toBe(200);
  let result=await (await request("/v1/compat/570")).json() as any;
  expect(result.sessions).toBe(5);expect(result.chips).toContainEqual(expect.objectContaining({tier:"M5 Max",sessions:5}));
  const catalogue=await (await request("/v1/compat")).json() as any;
  expect(catalogue.buyer_view).toContainEqual(expect.objectContaining({tier:"M5 Max",tested_games:1}));
  expect(result.recent).toContainEqual(expect.objectContaining({days:7,sessions:5}));
  expect(result.newly_working).toBeNull();
  const old={...events[0],event_id:"ab".repeat(16)} as any;
  for(const k of ["mac_class","health","conditions","route_mismatch","setting_changes"])delete old[k];
  expect((await request("/v1/events",{schema_version:1,events:[old]})).status).toBe(200);
  for(const mac_class of [{...fixture.mac_class,memory_gb:63},{...fixture.mac_class,chip:"Apple M5 Max serial"},{...fixture.mac_class,model_identifier:"Mac16,9"}]){
    expect((await request("/v1/events",{schema_version:1,events:[{...old,mac_class}]})).status).toBe(400);
  }
  expect((await request("/v1/events",{schema_version:1,events:[{...old,event_id:"cd".repeat(16),mac_class:{...fixture.mac_class,chip:"M1"}}]})).status).toBe(200);
  await caches.default.delete(new Request("https://community.test/cache/compat-v3/5/3"));
  result=await (await request("/v1/compat/570")).json();expect(result.sessions).toBe(7);expect(result.chips.some((c:any)=>c.tier==="M1")).toBe(false);
});
it("never lets unrelated games' sender tags clear another game's public floor",async()=>{
  const same=ip();
  expect((await request("/v1/events",{schema_version:1,events:Array.from({length:5},()=>({...fixture,event_id:crypto.randomUUID().replaceAll("-","")}))},same)).status).toBe(200);
  for(let i=0;i<4;i++)expect((await request("/v1/events",{schema_version:1,events:[{...fixture,event_id:crypto.randomUUID().replaceAll("-",""),steam_app_id:730}]},ip())).status).toBe(200);
  const data=await (await request("/v1/compat")).json() as any;
  expect(data.games).toEqual([]);
  const titles=await (await request("/v1/titles")).json() as any;
  expect(titles.titles).toEqual([]);
});
it("withholds chip frame rates and first-frame bands when only their parent clears floors",async()=>{
  for(let i=0;i<5;i++){
    const event={...fixture,event_id:crypto.randomUUID().replaceAll('-',''),performance:{...fixture.performance,game_frame_times:i<2?fixture.performance.game_frame_times:null,time_to_first_frame_ms:i<2?8400:null}};
    expect((await request('/v1/events',{schema_version:1,events:[event]},ip())).status).toBe(200);
  }
  const game=await (await request('/v1/compat/570')).json() as any;
  expect(game.sessions).toBe(5);
  expect(game.chips.find((c:any)=>c.tier==='M5 Max').frame_rate_band).toBeNull();
  expect(game.time_to_first_frame_band).toBeNull();
});
it("counts setup steps once, validates their field list and retains only aggregates after 30 days",async()=>{
 const setup={schema_version:1,install_id:"12".repeat(16),step:"setup-started",elapsed_seconds:0,failure_kind:null,steam_signed_in:null};
 expect(await (await request("/v1/setup-events",setup)).json()).toEqual({counted:true});
 expect(await (await request("/v1/setup-events",setup)).json()).toEqual({counted:false});
 expect((await request("/v1/setup-events",{...setup,account:"test"})).status).toBe(400);
 expect((await request("/v1/setup-events",{...setup,steam_signed_in:true})).status).toBe(400);
 expect((await request("/v1/setup-events",{...setup,step:"steam-signed-in",steam_signed_in:false})).status).toBe(200);
 await retain(env,now+31*86400000);
 expect(await env.DB.prepare("SELECT count(*) AS n FROM setup_seen").first("n")).toBe(0);
 expect(await env.DB.prepare("SELECT SUM(count) AS n FROM daily_setup").first("n")).toBe(2);
});
it("detects daily regressions and new errors once, and only delivers when a webhook is set",async()=>{
 await env.DB.batch([
  env.DB.prepare("INSERT INTO daily_stats(day,app_id,config_id,runtime_version,sessions,worked) VALUES (?,570,'x','r',20,20)").bind(day-2),
  env.DB.prepare("INSERT INTO daily_stats(day,app_id,config_id,runtime_version,sessions,worked) VALUES (?,570,'x','r',10,5)").bind(day-1),
  env.DB.prepare("INSERT INTO daily_exceptions VALUES (?,570,'c0000005',1)").bind(day-1),
  env.DB.prepare("INSERT INTO daily_rejects VALUES (?,'report-invalid',25)").bind(day-1),
 ]);
 let calls=0;const fake=(async(_url:unknown,init:RequestInit)=>{calls++;expect(JSON.parse(init.body as string)).toHaveProperty("text");expect(JSON.parse(init.body as string)).toHaveProperty("content");return new Response("ok");}) as typeof fetch;
 await detectAlerts(env,now,fake);await detectAlerts(env,now,fake);
 expect(calls).toBe(0);expect(await env.DB.prepare("SELECT count(*) AS n FROM alerts").first("n")).toBe(3);
 await detectAlerts({...env,ALERT_WEBHOOK_URL:"https://hooks.slack.com/services/test"},now,fake);expect(calls).toBe(3);
 await detectAlerts({...env,ALERT_WEBHOOK_URL:"https://hooks.slack.com/services/test"},now,fake);expect(calls).toBe(3);
});
it("keeps dashboard data private and token storage local to the browser session",async()=>{
 const page=await request("/admin");expect(page.status).toBe(200);expect(await page.text()).toContain("sessionStorage");expect(page.headers.get("content-security-policy")).toContain("frame-ancestors 'none'");
 expect((await request("/v1/admin/dashboard")).status).toBe(404);
 const response=await handle(new Request("https://community.test/v1/admin/dashboard",{headers:{"cf-connecting-ip":ip(),authorization:`Bearer ${env.ADMIN_TOKEN}`}}),env,now);
 expect(response.status).toBe(200);expect(response.headers.get("cache-control")).toBe("no-store");expect(await response.json()).toHaveProperty("setup");
});
