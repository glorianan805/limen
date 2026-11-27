import { env } from "cloudflare:test";
import { beforeEach, expect, it } from "vitest";
import { handle, retain } from "../src/index";
import { MAX_SHADER_UPLOAD, DAILY_SHADER_BYTES, DAILY_SHADER_UPLOADS } from "../src/shaders";
let ip=0;
const now=Date.now();
function request(path:string,init:RequestInit={}){
  return handle(new Request(`https://shader.test${path}`,{...init,headers:{"cf-connecting-ip":`192.0.2.${++ip}`,...init.headers}}),env,now);
}
beforeEach(async()=>{
 await env.DB.prepare('DELETE FROM daily_shader_uploads').run();
 const list=await env.RAW.list(); if(list.objects.length)await env.RAW.delete(list.objects.map((o)=>o.key));
});
it("streams immutable objects including ranges and keeps quarantine private",async()=>{
 const hash="a".repeat(64);
 await env.RAW.put(`shader-packages/packages/${hash}`,"0123456789abcdef");
 let r=await request(`/v1/shaders/packages/${hash}`);expect(r.status).toBe(200);expect(await r.text()).toBe("0123456789abcdef");
 expect(r.headers.get("cache-control")).toContain("immutable");
 r=await request(`/v1/shaders/packages/${hash}`,{headers:{range:"bytes=2-5"}});expect(r.status).toBe(206);expect(await r.text()).toBe("2345");expect(r.headers.get("content-range")).toBe("bytes 2-5/16");
 expect((await request(`/v1/shaders/packages/${hash}`,{headers:{range:"bytes=0-1,4-5"}})).status).toBe(416);
 expect((await request("/v1/shaders/packages/bad")).status).toBe(404);
 expect((await request("/v1/shaders/index")).status).toBe(404);
 await env.RAW.put("shader-packages/index.json","signed-index");
 expect(await (await request("/v1/shaders/index")).text()).toBe("signed-index");
 const upload=await request("/v1/shaders/uploads",{method:"POST",headers:{"content-type":"application/octet-stream","content-length":"16"},body:"0123456789abcdef"});
 expect(upload.status).toBe(201);const {id}=await upload.json() as {id:string};
 expect((await request(`/v1/shaders/uploads/${id}`)).status).toBe(404);
 expect((await request("/v1/admin/shaders/uploads")).status).toBe(404);
 expect((await request("/v1/admin/shaders/uploads",{headers:{authorization:`Bearer ${env.ADMIN_TOKEN}`}})).status).toBe(200);
 await retain(env,now+31*86400000);
 expect((await env.RAW.list({prefix:"shader-uploads/"})).objects).toHaveLength(0);
 expect(await env.RAW.get(`shader-packages/packages/${hash}`)).not.toBeNull();
});
it("rejects oversized, wrong-type and paused recording uploads",async()=>{
 expect((await request("/v1/shaders/uploads",{method:"POST",headers:{"content-type":"application/octet-stream","content-length":String(MAX_SHADER_UPLOAD+1)},body:"x"})).status).toBe(413);
 expect((await request("/v1/shaders/uploads",{method:"POST",body:"x"})).status).toBe(415);
 const response=await handle(new Request("https://shader.test/v1/shaders/uploads",{method:"POST",headers:{"cf-connecting-ip":"192.0.2.255"}}),{...env,UPLOADS_ENABLED:"false"},now);
 expect(response.status).toBe(503);
 expect((await env.RAW.list({prefix:"shader-uploads/"})).objects).toHaveLength(0);
});
it('caps daily bytes and object count before any R2 stream is stored',async()=>{
 const day=Math.floor(now/86400000);
 await env.DB.prepare('INSERT INTO daily_shader_uploads VALUES (?,1,?)').bind(day,DAILY_SHADER_BYTES-15).run();
 const upload=()=>request('/v1/shaders/uploads',{method:'POST',headers:{'content-type':'application/octet-stream','content-length':'16'},body:'0123456789abcdef'});
 expect((await upload()).status).toBe(429);
 expect((await env.RAW.list({prefix:'shader-uploads/'})).objects).toHaveLength(0);
 await env.DB.prepare('UPDATE daily_shader_uploads SET uploads=?,bytes=0').bind(DAILY_SHADER_UPLOADS).run();
 expect((await upload()).status).toBe(429);
 await env.DB.prepare('UPDATE daily_shader_uploads SET uploads=0,bytes=0').run();
 expect((await upload()).status).toBe(201);
 expect(await env.DB.prepare('SELECT bytes FROM daily_shader_uploads').first('bytes')).toBe(16);
 await retain(env,now+31*86400000);
 expect(await env.DB.prepare('SELECT COUNT(*) FROM daily_shader_uploads').first('COUNT(*)')).toBe(0);
});
