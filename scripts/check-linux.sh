#!/usr/bin/env bash
# Runs clippy and every test on Linux in Docker (there's no CI). The rendered
# UI tests use lavapipe, Mesa's software Vulkan driver.
#
#   scripts/check-linux.sh          # check
#   scripts/check-linux.sh clean    # remove the image and cache volumes it made
#
# The first run pulls rust:1-bookworm (~1.5 GB) and builds from scratch; the
# build cache is kept in two Docker volumes for later runs (~2 GB).
set -euo pipefail

cd "$(dirname "$0")/.."
IMAGE=rust:1-bookworm
VOLUMES=(bytesprawl-linux-target bytesprawl-linux-cargo)

if [[ "${1:-}" == clean ]]; then
  docker volume rm "${VOLUMES[@]}" 2>/dev/null || true
  docker image rm "$IMAGE" 2>/dev/null || true
  exit 0
fi

docker run --rm \
  -v "$PWD":/src:ro \
  -v bytesprawl-linux-target:/target \
  -v bytesprawl-linux-cargo:/usr/local/cargo/registry \
  -e CARGO_TARGET_DIR=/target \
  -w /src "$IMAGE" bash -c '
    set -euo pipefail
    apt-get update -qq >/dev/null
    apt-get install -y -qq mesa-vulkan-drivers libvulkan1 libxkbcommon-dev libwayland-dev >/dev/null
    rustup component add clippy >/dev/null 2>&1
    rustc --version
    cargo clippy --locked --workspace --all-targets --release -- -D warnings
    cargo test --locked --workspace --release
  '
