#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
config=${AG_COMPOSE_ENV:-$HOME/agentgrid-run/compose/compose.env}
exec docker compose --env-file "$config" -f docker-compose.production.yml "$@"
