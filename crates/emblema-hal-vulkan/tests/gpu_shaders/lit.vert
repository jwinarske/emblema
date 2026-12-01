#version 450
// A lit solid: a transform and a light, a position and a normal.
layout(set = 0, binding = 0) uniform Scene {
    mat4 transform;
    vec4 light;
} scene;
layout(location = 0) in vec3 position;
layout(location = 1) in vec3 normal;
layout(location = 0) out vec3 v_normal;
void main() {
    gl_Position = scene.transform * vec4(position, 1.0);
    v_normal = mat3(scene.transform) * normal;
}
