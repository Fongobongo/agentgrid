#!/usr/bin/env bash
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
image="${AGENTGRID_AGENT_SANDBOX_IMAGE:-agentgrid-agent-runtime:local}"

docker build --network host \
  --file "$repo_root/Dockerfile.agent-sandbox" \
  --tag "$image" \
  "$repo_root"

printf 'Built AgentGrid sandbox image: %s\n' "$image"
