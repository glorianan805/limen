// Curated objects and quarantined recordings live in separate R2 prefixes.
// Only the curator (Wrangler's authenticated R2 client) publishes packages.
import { Hono } from "hono";
import type { App } from "./index";
import { authorized } from "./index";
const HASH = /^[0-9a-f]{64}$/;
export const MAX_SHADER_UPLOAD = 64 * 1024 * 1024;
export const DAILY_SHADER_BYTES = 2 * 1024 * 1024 * 1024;
export const DAILY_SHADER_UPLOADS = 1000;
const PRIVATE = { "cache-control": "no-store" };
export function shaderRoutes() {
  return new Hono<App>()
    .use("/v1/shaders/*", async (c,next) => {
      const address = c.req.header("cf-connecting-ip");
      const limit = c.req.method === "POST" ? c.env.REPORT_LIMIT : c.env.READ_LIMIT;
      if (!address || !limit) return c.json({error:"unavailable"},503,PRIVATE);
      if (!(await limit.limit({key:address})).success) return c.json({error:"too many requests"},429,{...PRIVATE,"retry-after":"60"});
      await next();
    })
    .get("/v1/shaders/index",async(c)=>{
      const object = await c.env.RAW.get("shader-packages/index.json");
      if (!object) return c.json({error:"not found"},404,PRIVATE);
      return c.body(object.body,200,{"content-type":"application/json","cache-control":"public, max-age=3600","access-control-allow-origin":"*",etag:object.httpEtag});
    })
    .get("/v1/shaders/packages/:hash",async(c)=>{
      const hash=c.req.param("hash");
      if (!HASH.test(hash)) return c.json({error:"not found"},404,PRIVATE);
      const range=c.req.header("range");
      // R2 streams the requested range; never buffer a package in the Worker.
      if (range && !/^bytes=\d+-\d*$/.test(range)) return c.json({error:"invalid range"},416,PRIVATE);
      if (range) {
        const parts=range.slice(6).split("-").map(Number);
        const head=await c.env.RAW.head(`shader-packages/packages/${hash}`);
        if(!head)return c.json({error:"not found"},404,PRIVATE);
        if(!Number.isSafeInteger(parts[0])||parts[0]>=head.size||(range.endsWith("-")?false:!Number.isSafeInteger(parts[1])||parts[1]<parts[0]))return c.json({error:"invalid range"},416,{...PRIVATE,"content-range":`bytes */${head.size}`});
      }
      const object=await c.env.RAW.get(`shader-packages/packages/${hash}`,range?{range:c.req.raw.headers}:{});
      if (!object) return c.json({error:"not found"},404,PRIVATE);
      const headers:Record<string,string>={"content-type":"application/octet-stream","cache-control":"public, max-age=31536000, immutable","access-control-allow-origin":"*","accept-ranges":"bytes",etag:object.httpEtag};
      if(range && object.range && "offset" in object.range && object.range.offset !== undefined && object.range.length !== undefined) {
        headers["content-range"]=`bytes ${object.range.offset}-${object.range.offset+object.range.length-1}/${object.size}`;
        headers["content-length"]=String(object.range.length);
        return c.body(object.body,206,headers);
      }
      headers["content-length"]=String(object.size);
      return c.body(object.body,200,headers);
    })
    .post("/v1/shaders/uploads",async(c)=>{
      if(c.env.UPLOADS_ENABLED==="false" || !c.env.GLOBAL_UPLOAD_LIMIT) return c.json({error:"uploads unavailable"},503,PRIVATE);
      const paused=await c.env.DB.prepare("SELECT value FROM controls WHERE name IN ('uploads','shader-uploads')").all<{value:string}>();
      if(paused.results.some((r)=>r.value==="paused")) return c.json({error:"uploads paused"},503,PRIVATE);
      if(!(await c.env.GLOBAL_UPLOAD_LIMIT.limit({key:"all"})).success) return c.json({error:"too many requests"},429,PRIVATE);
      if(c.req.header("content-type")!=="application/octet-stream") return c.json({error:"expected binary recording"},415,PRIVATE);
      const size=Number(c.req.header("content-length"));
      if(!Number.isSafeInteger(size)||size<16||size>MAX_SHADER_UPLOAD) return c.json({error:"recording too large or missing size"},413,PRIVATE);
      // Reserve capacity atomically, even if the sender later aborts. A
      // global requests/minute limiter alone permits tens of TiB per day.
      const quota=await c.env.DB.prepare("INSERT INTO daily_shader_uploads(day,uploads,bytes) VALUES (?,1,?) ON CONFLICT(day) DO UPDATE SET uploads=uploads+1,bytes=bytes+excluded.bytes WHERE bytes+excluded.bytes<=? AND uploads<? RETURNING bytes")
        .bind(Math.floor(c.var.now/86400000),size,DAILY_SHADER_BYTES,DAILY_SHADER_UPLOADS).first();
      if(!quota)return c.json({error:"daily shader capacity reached"},429,{...PRIVATE,"retry-after":"3600"});
      // Quarantine is opaque and never replayed/served. Enforce the declared
      // length while streaming; R2 aborts the object if its stream fails.
      let received=0;
      const stream=c.req.raw.body?.pipeThrough(new TransformStream<Uint8Array,Uint8Array>({
        transform(chunk,controller){received+=chunk.byteLength;if(received>size)throw new Error("upload bound");controller.enqueue(chunk);},
        flush(){if(received!==size)throw new Error("upload length");},
      }));
      if(!stream) return c.json({error:"missing recording"},400,PRIVATE);
      const fixed=new FixedLengthStream(size);
      const copy=stream.pipeTo(fixed.writable);
      const id=crypto.randomUUID();
      const key=`shader-uploads/${new Date(c.var.now).toISOString().slice(0,10)}/${id}`;
      try { await Promise.all([copy,c.env.RAW.put(key,fixed.readable,{httpMetadata:{contentType:"application/octet-stream"}})]); }
      catch { await c.env.RAW.delete(key); return c.json({error:"invalid recording"},400,PRIVATE); }
      return c.json({id},201,PRIVATE);
    })
    .get("/v1/admin/shaders/uploads",async(c)=>{
      if(!authorized(c.req.header("authorization"),c.env))return c.json({error:"not found"},404,PRIVATE);
      const ip=c.req.header("cf-connecting-ip");
      if(!ip||!c.env.READ_LIMIT)return c.json({error:"unavailable"},503,PRIVATE);
      if(!(await c.env.READ_LIMIT.limit({key:ip})).success)return c.json({error:"too many requests"},429,PRIVATE);
      const listing=await c.env.RAW.list({prefix:"shader-uploads/",limit:1000,cursor:c.req.query("cursor")});
      return c.json({uploads:listing.objects.map((o)=>({key:o.key,size:o.size,uploaded:o.uploaded.toISOString()})),cursor:listing.truncated?listing.cursor:null},200,PRIVATE);
    });
}
