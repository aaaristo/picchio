#!/bin/sh
# Runs the check inside the image that the clouds would use, with the limits of a `medium` job. Needs Docker.
#   experiments/step0/measure.sh https://example.com/ https://en.wikipedia.org/wiki/Woodpecker
set -eu
cd "$(dirname "$0")/../.."
image=$(sed -n 's/.*base = "\([^"]*\)".*/\1/p' experiments/step0/app/src/lib.rs)
# caches of their own, so that the builds of this computer stay as they are
docker run --rm -v "$PWD":/src:ro -v picchio-step0-target:/target -v picchio-step0-cargo:/usr/local/cargo/registry \
  -w /src -e CARGO_TARGET_DIR=/target rust:1-alpine sh -c \
  'apk add -q --no-cache build-base cmake perl && cargo build -q --release --locked -p picchio-step0 --example measure' >&2
# RONDINE_JOB: something to find in the settings, as in a real job
docker run --rm -v picchio-step0-target:/target:ro --memory 4g --memory-swap 4g --cpus 2 -e RONDINE_JOB=measure \
  ${MEASURE_DOCKER_ARGS:-} --entrypoint /target/release/examples/measure "$image" "$@"
