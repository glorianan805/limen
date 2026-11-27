import type { Env } from "./index";
import { dayNumber } from "./aggregate";

/** Idempotent finished-day comparisons. No sender tags or session IDs. */
export async function detectAlerts(env:Env,now:number,fetcher:typeof fetch=fetch) {
  const day=dayNumber(now)-1;
  const [today,baseline,errors,versions,rejects,reports]=await Promise.all([
    env.DB.prepare("SELECT app_id,SUM(sessions)-SUM(interrupted) AS n,SUM(worked) AS worked FROM daily_stats WHERE day=? GROUP BY app_id").bind(day).all<{app_id:number;n:number;worked:number}>(),
    env.DB.prepare("SELECT app_id,SUM(sessions)-SUM(interrupted) AS n,SUM(worked) AS worked FROM daily_stats WHERE day>=? AND day<? GROUP BY app_id").bind(day-14,day).all<{app_id:number;n:number;worked:number}>(),
    env.DB.prepare("SELECT app_id,exception,SUM(count) AS n FROM daily_exceptions WHERE day=? GROUP BY app_id,exception HAVING NOT EXISTS (SELECT 1 FROM daily_exceptions p WHERE p.app_id=daily_exceptions.app_id AND p.exception=daily_exceptions.exception AND p.day>=? AND p.day<?)").bind(day,day-14,day).all<{app_id:number;exception:string;n:number}>(),
    env.DB.prepare("SELECT value AS version,SUM(sessions)-SUM(interrupted) AS n,SUM(worked) AS worked,MIN(day) AS first_day FROM daily_slices WHERE kind='version' AND day>=? AND day<=? GROUP BY value ORDER BY first_day DESC,version DESC LIMIT 2").bind(day-90,day).all<{version:string;n:number;worked:number}>(),
    env.DB.prepare("SELECT reason,SUM(CASE WHEN day=? THEN count ELSE 0 END) AS today,SUM(CASE WHEN day<? THEN count ELSE 0 END) AS previous FROM daily_rejects WHERE day>=? AND day<=? GROUP BY reason").bind(day,day,day-14,day).all<{reason:string;today:number;previous:number}>(),
    env.RAW.list({prefix:"reports/",limit:1000}),
  ]);
  const found:{kind:string;key:string;detail:unknown}[]=[];
  for(const r of today.results) {
    const previous=baseline.results.find((p)=>p.app_id===r.app_id);
    if(previous && r.n>=10 && previous.n>=10 && previous.worked/previous.n-r.worked/r.n>=.2-1e-9)
      found.push({kind:"worked-drop",key:String(r.app_id),detail:{steam_app_id:r.app_id,sessions:r.n,worked:r.worked/r.n,previous_worked:previous.worked/previous.n}});
  }
  for(const r of errors.results) {
    const sessions=today.results.find((t)=>t.app_id===r.app_id)?.n??0;
    if(sessions && r.n/sessions>=.05)found.push({kind:"new-windows-error",key:`${r.app_id}:${r.exception}`,detail:{steam_app_id:r.app_id,code:r.exception,share:r.n/sessions,sessions}});
  }
  const [current,previous]=versions.results;
  if(current && previous && current.n>=10 && previous.n>=10 && current.worked/current.n<previous.worked/previous.n)
    found.push({kind:"version-regression",key:current.version,detail:{version:current.version,worked:current.worked/current.n,previous_version:previous.version,previous_worked:previous.worked/previous.n}});
  for(const r of rejects.results)if(r.today>=10 && r.today>=Math.max(10,3*r.previous/14))found.push({kind:"reject-spike",key:r.reason,detail:{reason:r.reason,count:r.today,previous_daily:r.previous/14}});
  const newReports=reports.objects.filter((r)=>dayNumber(r.uploaded.getTime())===day);
  if(newReports.length)found.push({kind:"new-reports",key:"reports",detail:{count:newReports.length,reader:"/admin"}});
  for(const alert of found)await env.DB.prepare("INSERT OR IGNORE INTO alerts (id,day,kind,detail,delivered) VALUES (?,?,?,?,0)").bind(`${day}:${alert.kind}:${alert.key}`,day,alert.kind,JSON.stringify(alert.detail)).run();
  if(!env.ALERT_WEBHOOK_URL)return;
  const url=new URL(env.ALERT_WEBHOOK_URL);
  if(url.protocol!=="https:" || url.username || url.password)throw new Error("invalid alert webhook");
  const pending=await env.DB.prepare("SELECT id,kind,detail FROM alerts WHERE delivered=0 ORDER BY day,id LIMIT 50").all<{id:string;kind:string;detail:string}>();
  for(const alert of pending.results) {
    const message=`Limen: ${alert.kind}\n${alert.detail}`.slice(0,1900);
    const response=await fetcher(url,{method:"POST",headers:{"content-type":"application/json"},body:JSON.stringify({text:message,content:message}),redirect:"manual",signal:AbortSignal.timeout(10000)});
    if(response.ok)await env.DB.prepare("UPDATE alerts SET delivered=1 WHERE id=?").bind(alert.id).run();
  }
}
