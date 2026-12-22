#!/bin/bash
# Stage only release artifacts. Never send live state or secrets to BuildKit.
set -euo pipefail
cd "$(dirname "$0")/../.."
out=target/compose-context
stage=$(mktemp -d target/compose-stage.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
mkdir "$stage/bin"
bin=${AG_BIN_DIR:-target/release}
adapters=${AG_ADAPTER_DIR:-$bin}
install -m 755 "$bin"/agentgrid-{control-plane,gateway,node-daemon} "$stage/bin/"
for adapter in mock opencode dsh claude codex pi omp; do
    install -m 755 "$adapters/adapter-$adapter" "$stage/bin/"
done
install -m 755 "$(command -v docker)" "$stage/bin/docker"
install -m 755 "${AG_OPENCODE_BIN:-$HOME/.opencode/bin/opencode}" "$stage/bin/opencode"
install -m 755 "${AG_TUNNEL_BIN:-$HOME/agentgrid-run/cloudflared}" "$stage/bin/cloudflared"
install -m 755 deploy/compose/{cp-entrypoint,node-entrypoint,gateway-bridge.py,opencode} "$stage/"
test -f web/dist/index.html
cp -R web/dist "$stage/web"
cp deploy/compose/Dockerfile "$stage/"
if [ -e "$out" ]; then mv "$out" "$stage.old"; fi
mv "$stage" "$out"
rm -rf "$stage.old"
