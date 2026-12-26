#!/usr/bin/env bash
# Run the Rust installer and companion against a loopback model on both libcs.
# The same statically linked test harness detects the loader of each host.
set -euo pipefail
case "$(uname -m)" in
  x86_64) arch=amd64 ;;
  aarch64) arch=arm64 ;;
  *) echo 'Unsupported release runner' >&2; exit 1 ;;
esac
dir=$(realpath "${1:?provide the directory containing both staged AI archives}")
target=$(uname -m)-unknown-linux-musl
runner=$(CARGO_PROFILE_DEV_DEBUG=0 cargo zigbuild -p harbor-core --locked --tests \
  --no-default-features --target "$target" --message-format=json \
  | jq -er 'select(.target.name=="harbor_core" and .executable != null) | .executable')
test -x "$runner"
glibc="$dir/harbor-ai-linux-$arch-glibc.zst"
musl="$dir/harbor-ai-linux-$arch-musl.zst"
test -s "$glibc" && test -s "$musl" || exit 1
(cd "$dir" && sha256sum -c ./*.sha256)
HARBOR_AI_TEST_ARCHIVE="$glibc" "$runner" compiled_companion_roundtrip --ignored
docker run --rm --network=none --read-only --tmpfs /tmp:exec,size=512m \
  -u "$(id -u):$(id -g)" -e HOME=/tmp -e HARBOR_AI_TEST_ARCHIVE=/companion.zst \
  -v "$runner:/test:ro" -v "$musl:/companion.zst:ro" \
  --entrypoint /test oven/bun:alpine compiled_companion_roundtrip --ignored
