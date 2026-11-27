import { Hono } from "hono";
import type { App } from "./index";
import { authorized } from "./index";
import { compatibility } from "./community";
import { dayNumber } from "./aggregate";
const PRIVATE={"cache-control":"no-store","referrer-policy":"no-referrer","x-content-type-options":"nosniff"};

export function dashboardRoutes() {
 return new Hono<App>()
 .get("/admin",(c)=>{
  const nonce=crypto.randomUUID();
  return c.html(`<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width"><title>Limen developer dashboard</title>
<style nonce="${nonce}">:root{color-scheme:light dark;font:16px/1.5 system-ui}body{max-width:1100px;margin:40px auto;padding:0 24px}input,button{font:inherit;padding:8px}button{cursor:pointer}section{margin:32px 0}table{border-collapse:collapse;width:100%;font-variant-numeric:tabular-nums}td,th{text-align:left;border-bottom:1px solid #8886;padding:8px}caption{text-align:left;font-weight:600}progress{width:140px}p{max-width:70ch}.error{color:#ce3446}pre{white-space:pre-wrap;overflow-wrap:anywhere}a{color:inherit}</style>
<h1>Limen developer dashboard</h1><p>Private session totals and reports. Your token stays in this tab's session storage.</p>
<form id="access"><label>Admin token <input id="token" type="password" autocomplete="off" required></label> <button>Load dashboard</button> <button id="forget" type="button">Forget token</button></form><p id="message" role="status"></p><main id="content"></main>
<script nonce="${nonce}">
const token=document.querySelector('#token'),content=document.querySelector('#content'),message=document.querySelector('#message');
token.value=sessionStorage.getItem('limen-admin-token')||'';
function text(tag,value,parent){const n=document.createElement(tag);n.textContent=String(value??'Unavailable');parent.append(n);return n;}
function section(title){const s=document.createElement('section');text('h2',title,s);content.append(s);return s;}
function insights(d){table('First-run setup',d.setup,['step','failure','elapsed','signed_in','count']);table('Health, conditions and changed settings',d.conditions,['kind','value','sessions','worked']);}
function table(title,rows,columns){const s=section(title);if(!rows.length){text('p','No data yet.',s);return;}const t=document.createElement('table');const head=t.createTHead().insertRow();for(const col of columns)text('th',col,head);const body=t.createTBody();for(const row of rows){const tr=body.insertRow();for(const col of columns){const cell=tr.insertCell();text('span',typeof row[col]==='object'?JSON.stringify(row[col]):row[col],cell);if(col==='worked'&&typeof row[col]==='number'){const p=document.createElement('progress');p.max=1;p.value=row[col];p.setAttribute('aria-label','Worked share '+Math.round(row[col]*100)+' percent');cell.append(' ',p);}}}s.append(t);}
async function load(){message.textContent='Loading…';content.replaceChildren();sessionStorage.setItem('limen-admin-token',token.value);try{const r=await fetch('/v1/admin/dashboard',{headers:{authorization:'Bearer '+token.value},cache:'no-store',credentials:'omit'});if(!r.ok)throw Error('Token rejected or service unavailable.');const d=await r.json();insights(d);table('Alerts',d.alerts,['day','kind','detail']);table('Limen versions',d.versions,['version','sessions','worked']);table('Mac chip tiers',d.chips,['chip','sessions','worked']);table('Games',d.games,['steam_app_id','sessions','worked','status','ratings']);table('Crashes and launch failures',d.crashes,['steam_app_id','crashes','hangs','failed_launches','renderer_failures']);table('Windows errors',d.errors,['app_id','exception','count']);table('Shader preparation',d.shaders,['converted','fallback','shader_wait_us']);table('Ratings',d.ratings,['rating','count']);table('Game requests',d.requests,['steam_app_id','votes']);table('Prepared shader coverage',d.packages,['steam_app_id','build_id','route','pipeline_count','size']);const s=section('Problem reports');for(const report of d.reports){const b=text('button',report.id+' · '+report.sent,s);b.addEventListener('click',async()=>{const r=await fetch('/v1/admin/reports/'+report.id,{headers:{authorization:'Bearer '+token.value},cache:'no-store',credentials:'omit'});text('pre',JSON.stringify(await r.json(),null,2),s);});}message.textContent='Updated '+new Date().toLocaleString();}catch(e){message.textContent=e.message;}}
document.querySelector('#access').addEventListener('submit',e=>{e.preventDefault();load();});document.querySelector('#forget').addEventListener('click',()=>{sessionStorage.removeItem('limen-admin-token');token.value='';content.replaceChildren();message.textContent='Token forgotten.';});if(token.value)load();
</script></html>`,200,{...PRIVATE,"content-security-policy":`default-src 'none'; script-src 'nonce-${nonce}'; style-src 'nonce-${nonce}'; connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'`});
 })
 .get("/v1/admin/dashboard",async(c)=>{
  if(!authorized(c.req.header("authorization"),c.env))return c.json({error:"not found"},404,PRIVATE);
  const ip=c.req.header("cf-connecting-ip");
  if(!ip||!c.env.READ_LIMIT)return c.json({error:"unavailable"},503,PRIVATE);
  if(!(await c.env.READ_LIMIT.limit({key:ip})).success)return c.json({error:"too many requests"},429,PRIVATE);
  const since=dayNumber(c.var.now)-90;
  const [doc,alerts,versions,chips,errors,shaders,ratings,requests,reports,index,setup,conditions,crashes]=await Promise.all([
   compatibility(c.env,c.var.db,c.var.now,{sessions:1,sources:1}),
   c.env.DB.prepare("SELECT day,kind,detail,delivered FROM alerts ORDER BY day DESC,id LIMIT 100").all(),
   c.env.DB.prepare("SELECT value AS version,SUM(sessions) AS sessions,1.0*SUM(worked)/MAX(1,SUM(sessions)-SUM(interrupted)) AS worked FROM daily_slices WHERE kind='version' AND day>=? GROUP BY value ORDER BY sessions DESC").bind(since).all(),
   c.env.DB.prepare("SELECT value AS chip,SUM(sessions) AS sessions,1.0*SUM(worked)/MAX(1,SUM(sessions)-SUM(interrupted)) AS worked FROM daily_slices WHERE kind='chip' AND day>=? GROUP BY value ORDER BY sessions DESC").bind(since).all(),
   c.env.DB.prepare("SELECT app_id,exception,SUM(count) AS count FROM daily_exceptions WHERE day>=? GROUP BY app_id,exception ORDER BY count DESC LIMIT 50").bind(since).all(),
   c.env.DB.prepare("SELECT SUM(converted) AS converted,SUM(fallback) AS fallback,SUM(shader_wait_us) AS shader_wait_us FROM daily_slices WHERE kind='all' AND day>=?").bind(since).all(),
   c.env.DB.prepare("SELECT rating,SUM(count) AS count FROM daily_ratings WHERE day>=? GROUP BY rating").bind(since).all(),
   c.env.DB.prepare("SELECT app_id AS steam_app_id,SUM(votes) AS votes FROM daily_requests WHERE day>=? GROUP BY app_id ORDER BY votes DESC LIMIT 100").bind(since).all(),
   c.env.RAW.list({prefix:"reports/",limit:1000}),c.env.RAW.get("shader-packages/index.json"),
   c.env.DB.prepare("SELECT step,failure,elapsed,signed_in,SUM(count) AS count FROM daily_setup WHERE day>=? GROUP BY step,failure,elapsed,signed_in ORDER BY step").bind(since).all(),
   c.env.DB.prepare("SELECT kind,value,SUM(sessions) AS sessions,1.0*SUM(worked)/MAX(1,SUM(sessions)-SUM(interrupted)) AS worked FROM daily_slices WHERE day>=? AND kind IN ('vm-start','resolution','refresh','window','power','low-power','thermal-pressure','vm-failed','limen-failed','force-stopped','memory-pressure','out-of-memory','route-mismatch','setting-change') GROUP BY kind,value ORDER BY kind,sessions DESC").bind(since).all(),
   c.env.DB.prepare("SELECT app_id AS steam_app_id,SUM(game_crash) AS crashes,SUM(hang) AS hangs,SUM(launch_failure) AS failed_launches,SUM(renderer_failure) AS renderer_failures FROM daily_stats WHERE day>=? GROUP BY app_id HAVING SUM(game_crash+hang+launch_failure+renderer_failure)>0 ORDER BY SUM(game_crash+hang+launch_failure+renderer_failure) DESC LIMIT 50").bind(since).all(),
  ]);
  let packages:unknown[]=[];
  if(index&&index.size<=2*1024*1024){try{const signed=await index.json() as {payload:string};const payload=JSON.parse(atob(signed.payload));packages=payload.packages.map((p:{key:object;pipeline_count:number;size:number})=>({...p.key,pipeline_count:p.pipeline_count,size:p.size}));}catch{/* A malformed index must not prevent reading alerts. */}}
  return c.json({alerts:alerts.results,versions:versions.results,chips:chips.results,games:doc.games,crashes:crashes.results,errors:errors.results,shaders:shaders.results,ratings:ratings.results,requests:requests.results,setup:setup.results,conditions:conditions.results,reports:reports.objects.map((r)=>({id:r.key.slice(8,-5),sent:r.uploaded.toISOString(),bytes:r.size})),packages},200,PRIVATE);
 });
}
