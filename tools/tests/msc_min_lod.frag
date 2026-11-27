#version 450
#ifdef NONUNIFORM
#extension GL_EXT_nonuniform_qualifier : require
#define INDEX(i) nonuniformEXT((i) ^ (int(gl_FragCoord.x) & 1))
#else
#define INDEX(i) (i)
#endif
#ifdef SEPARATE
layout(set=0, binding=0) uniform texture2D image_views[2];
layout(set=0, binding=1) uniform sampler image_samplers[2];
#define IMAGE(i) sampler2D(image_views[INDEX(i)], image_samplers[INDEX(i)])
#else
layout(set=0, binding=0) uniform sampler2D images[2];
#define IMAGE(i) images[INDEX(i)]
#endif
#ifdef NONUNIFORM_QUERIES
#define QUERY(i) IMAGE(i)
#elif defined(SEPARATE)
#define QUERY(i) sampler2D(image_views[i], image_samplers[i])
#else
#define QUERY(i) images[i]
#endif
layout(location=0) out vec4 color;
void main()
{
#ifdef CUSTOM_MINMAX_QUERY
    /* Uniform descriptors and straight-line queries preserve the same
     * derivatives in every quad. lambda_base = column - 4 - baseMipLevel. */
    vec4 values[24];
#define QUERY_PAIR(column, scale) \
    values[column] = vec4(textureQueryLod(QUERY(0), gl_FragCoord.xy * scale), 0, 1); \
    values[12 + column] = vec4(textureQueryLod(QUERY(1), gl_FragCoord.xy * scale), 0, 1);
    QUERY_PAIR(0,  0.0078125)
    QUERY_PAIR(1,  0.015625)
    QUERY_PAIR(2,  0.03125)
    QUERY_PAIR(3,  0.0625)
    QUERY_PAIR(4,  0.125)
    QUERY_PAIR(5,  0.25)
    QUERY_PAIR(6,  0.5)
    QUERY_PAIR(7,  1.0)
    QUERY_PAIR(8,  2.0)
    QUERY_PAIR(9,  4.0)
    QUERY_PAIR(10, 8.0)
    QUERY_PAIR(11, 16.0)
#undef QUERY_PAIR
#else
    vec2 uv = gl_FragCoord.xy * 0.125;
#ifdef FILTER_PATTERN
    uv += vec2(0.03, 0.07);
#endif
    vec4 values[24];
    values[0] = textureLod(IMAGE(0), uv, 0.0);
    values[1] = textureLod(IMAGE(0), uv, 0.5);
    values[2] = texture(IMAGE(0), uv);
    values[3] = texelFetch(IMAGE(0), ivec2(0), 0);
    values[4] = texelFetch(IMAGE(0), ivec2(0), 1);
    values[5] = textureGather(IMAGE(0), uv, 0);
    values[6] = vec4(textureQueryLod(QUERY(0), uv), 0.0, 1.0);
    values[7] = vec4(textureSize(QUERY(0), 0), textureQueryLevels(QUERY(0)), 1.0);
    values[8] = texelFetch(IMAGE(0), ivec2(0), -1);
    values[9] = texelFetch(IMAGE(0), ivec2(0), 1234567);
    values[10] = texelFetch(IMAGE(0), ivec2(0), 3);
    values[11] = texelFetch(IMAGE(0), ivec2(1234567), 0);
    values[12] = textureLod(IMAGE(1), uv, 0.0);
    values[13] = textureLod(IMAGE(1), uv, 0.5);
    values[14] = texture(IMAGE(1), uv);
    values[15] = texelFetch(IMAGE(1), ivec2(0), 0);
    values[16] = texelFetch(IMAGE(1), ivec2(0), 1);
    values[17] = textureGather(IMAGE(1), uv, 0);
    values[18] = vec4(textureQueryLod(QUERY(1), uv), 0.0, 1.0);
    values[19] = vec4(textureSize(QUERY(1), 0), textureQueryLevels(QUERY(1)), 1.0);
    values[20] = texelFetch(IMAGE(1), ivec2(0), -1);
    values[21] = texelFetch(IMAGE(1), ivec2(0), 1234567);
    values[22] = texelFetch(IMAGE(1), ivec2(0), 3);
    values[23] = texelFetch(IMAGE(1), ivec2(1234567), 0);
#ifdef FILTER_PATTERN
    values[3] = textureGrad(IMAGE(0), vec2(0.24, 0.38), vec2(0.5, 0.0), vec2(0.0, 0.0625));
    values[4] = textureLod(IMAGE(0), uv, 3.0);
    values[5] = textureLod(IMAGE(0), uv, -1.0);
    values[15] = textureGrad(IMAGE(1), vec2(0.24, 0.38), vec2(0.5, 0.0), vec2(0.0, 0.0625));
    values[16] = textureLod(IMAGE(1), uv, 3.0);
    values[17] = textureLod(IMAGE(1), uv, -1.0);
#endif
#ifdef NONUNIFORM
    values[2] = textureGrad(IMAGE(0), uv, vec2(.125, 0), vec2(0, .125));
    values[14] = textureGrad(IMAGE(1), uv, vec2(.125, 0), vec2(0, .125));
#endif
#ifdef VARYING_FOOTPRINT
    vec2 varying_uv = vec2(gl_FragCoord.x * gl_FragCoord.y, gl_FragCoord.y) * .125;
    values[2] = texture(IMAGE(0), varying_uv);
    values[14] = texture(IMAGE(1), varying_uv);
#endif
#ifdef BIAS_BOUNDARY
    vec2 tiny = vec2(.24, .38) + gl_FragCoord.xy / 262144.0;
    values[2] = texture(IMAGE(0), tiny, 15.0);
    values[14] = texture(IMAGE(1), tiny, 15.0);
    values[6] = values[18] = vec4(0, 0, 0, 1);
#endif
#endif /* CUSTOM_MINMAX_QUERY */
    color = values[int(gl_FragCoord.x) + 12 * int(gl_FragCoord.y)];
}
