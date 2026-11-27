#version 450
#ifndef DOMAIN
#define DOMAIN triangles
#endif
#ifndef SPACING
#define SPACING equal_spacing
#endif
#ifndef WINDING
#define WINDING ccw
#endif
#ifdef POINT_MODE
layout(DOMAIN, SPACING, WINDING, point_mode) in;
#else
layout(DOMAIN, SPACING, WINDING) in;
#endif
#ifdef TES_GS
layout(location=0) out vec3 POSITION;
layout(location=1) out vec3 NORMAL;
#else
layout(location=0, xfb_buffer=0, xfb_stride=24, xfb_offset=0) out vec3 POSITION;
layout(location=1, xfb_buffer=0, xfb_stride=24, xfb_offset=12) out vec3 NORMAL;
#endif
void main() {
    POSITION = gl_TessCoord;
    NORMAL = vec3(float(gl_PrimitiveID), 1.0, 1.0);
    gl_Position = vec4(gl_TessCoord.xy * 2.0 - 1.0, 0.0, 1.0);
    gl_PointSize = 1.0;
}
