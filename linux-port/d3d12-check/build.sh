#!/bin/bash
# Usage: build.sh VKD3D [OUT]   VKD3D: vkd3d-proton's tree, built with meson in build-linux
set -e; V=$1; L=$V/build-linux
gcc -O2 -Wall -Wno-missing-braces -I$V/include -I$L/include -I$V/khronos/Vulkan-Headers/include "$(dirname "$0")/d3d12_check.c" -o "${2:-d3d12_check}" \
  -L$L/libs/d3d12 -l:libvkd3d-proton-d3d12.so -Wl,-rpath,$L/libs/d3d12:$L/libs/d3d12core
