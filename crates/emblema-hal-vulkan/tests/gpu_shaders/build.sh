#!/bin/sh
# Compiles the GLSL here to the SPIR-V beside it, which is what the tests
# load: `include_bytes!` of a file a build machine need not be able to make.
# Run after changing a shader; needs glslangValidator, and spirv-as for the
# few modules written as SPIR-V assembly, which GLSL cannot express.
#
# GLSL and not the WGSL the rest of this workspace is written in, because
# what these tests stand in for is impellerc's output, whose sampler2D is one
# combined binding, and WGSL has no such thing.
set -eu
cd "$(dirname "$0")"
for source in *.vert *.frag; do
    glslangValidator --quiet -V --target-env vulkan1.0 "$source" -o "$source.spv"
done
for source in *.spvasm; do
    spirv-as --target-env vulkan1.0 "$source" -o "${source%.spvasm}.spv"
done
