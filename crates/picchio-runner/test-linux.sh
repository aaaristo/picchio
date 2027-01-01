#!/bin/sh
# Runs the tests of the runner and the service as the clouds would run it: on Linux, as root, in the image with Chrome. Needs Docker.
set -eu
cd "$(dirname "$0")/../.."
image=$(sed -n 's/.*base = "\([^"]*\)".*/\1/p' experiments/step0/app/src/lib.rs)
# caches of their own, so that the builds of this computer stay as they are
docker run --rm -v "$PWD":/src:ro -v picchio-step0-target:/target -v picchio-step0-cargo:/usr/local/cargo/registry -v picchio-step0-apk:/etc/apk/cache \
  -w /src -e CARGO_TARGET_DIR=/target rust:1-alpine sh -c \
  'apk add -q build-base && cargo test -q --no-run --locked -p picchio-runner -p picchio-service --message-format=json |
   grep "\"test\":true},\"features\"" | sed -n "s/.*\"executable\":\"\([^\"]*\)\".*/\1/p" > /target/tests'
docker run --rm -v picchio-step0-target:/target:ro --memory 4g --memory-swap 4g --cpus 2 --init --entrypoint /bin/sh "$image" \
  -c 'set -e; for t in $(cat /target/tests); do "$t"; done'
