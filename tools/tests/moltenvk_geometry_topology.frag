#version 450
layout(set = 0, binding = 0) uniform sampler2D image;
layout(location = 0) in vec2 uv;
layout(location = 1) flat in int primitive;
layout(location = 0) out vec4 color;
void main() {
    color = texture(image, uv);
    color.rgb *= float(primitive % 3 + 1) / 3.0;
}
