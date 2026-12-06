The shaders the stencil write mask probe draws with (`../probe.rs`): a
position and a color per vertex, passed through. The same GLSL as
`tests/gpu_shaders/flat.vert` and `flat.frag`, kept here so that the library
does not read from its tests, and compiled the same way:

    glslangValidator --quiet -V --target-env vulkan1.0 flat.vert -o flat.vert.spv
    glslangValidator --quiet -V --target-env vulkan1.0 flat.frag -o flat.frag.spv
