#version 450
#ifndef SPACING
#define SPACING equal_spacing
#endif
layout(triangles,SPACING,cw) in;
layout(set=0,binding=0,std430) buffer Results { uint words[]; } result;
layout(push_constant) uniform Config { vec4 factors; uint patches; uint instances; int first; int baseInstance; } cfg;
layout(location=0) in vec4 tcPosition[];
layout(location=1) flat in int tcInstance[];
void main() {
    vec3 b=gl_TessCoord;
    vec4 p=b.x*tcPosition[0]+b.y*tcPosition[1]+b.z*tcPosition[2];
    vec2 local=p.xy-vec2(gl_PrimitiveID*2,tcInstance[0]*2);
    atomicAdd(result.words[2],1);
    if(gl_PrimitiveID<0 || gl_PrimitiveID>=int(cfg.patches)) atomicAdd(result.words[5],1);
    if(any(isnan(b)) || any(isinf(b)) || any(lessThan(b,vec3(-0.0001))) || any(greaterThan(b,vec3(1.0001))) || abs(b.x+b.y+b.z-1)>0.0001)
        atomicAdd(result.words[6],1);
    // A valid domain point must remain inside this patch's known unit triangle.
    // This also detects valid barycentrics paired with the wrong/unwritten TCS row.
    if(any(isnan(p)) || any(isinf(p)) || any(lessThan(local,vec2(-0.001))) || local.x+local.y>1.001 || abs(p.z-.25)>.001 || abs(p.w-1)>.001 || distance(local,b.yz)>.001)
        atomicAdd(result.words[7],1);
    gl_Position=p;
}
