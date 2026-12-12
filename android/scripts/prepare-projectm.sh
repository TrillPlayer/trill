#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../../android-tv"
dir=.tooling/projectm
if [[ ! -e $dir ]]; then
    git clone --depth 1 --branch v4.1.8 https://github.com/projectM-visualizer/projectm.git "$dir"
fi
test "$(git -C "$dir" rev-parse HEAD)" = 4967dc003e5206d7df3ff447287f7609c47d2343
git -C "$dir" submodule update --init --depth 1 vendor/projectm-eval
test "$(git -C "$dir/vendor/projectm-eval" rev-parse HEAD)" = e8c311e86f4d8c082e96e02b6a33525034eee6d4
