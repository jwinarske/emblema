#version 450
layout(set = 0, binding = 0) uniform Scene {
    mat4 transform;
    vec4 light;
} scene;
layout(location = 0) in vec3 v_normal;
layout(location = 0) out vec4 out_color;
void main() {
    float lambert = max(dot(normalize(v_normal), scene.light.xyz), 0.0);
    out_color = vec4(lambert, lambert, lambert, 1.0);
}
