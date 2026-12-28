#!/usr/bin/env bash
# A CUDA toolkit or GPU on the build host is optional.
set -euo pipefail
cd "$(dirname "$0")/.."
revision=$(git rev-parse HEAD)
image=${1:-pagehound:$(git rev-parse --short HEAD)-cuda}
args=()
if [[ -n ${CUDAARCHS:-} ]]; then
    args+=(--build-arg "CUDAARCHS=$CUDAARCHS")
fi
docker build --target cuda "${args[@]}" \
    --label "org.opencontainers.image.revision=$revision" -t "$image" .
