#!/bin/bash
# Keep the running images reachable across a rebuild, even if latest is moved.
set -euo pipefail
cd "$(dirname "$0")/../.."
dc=deploy/compose/production.sh
root=${1:-"$HOME/agentgrid-run"}
folder=$(deploy/compose/backup.py --root "$root")
echo "State backup: $folder"
umask 077
"$dc" config --services >"$folder/services"
while read -r service; do
    id=$("$dc" ps -q "$service")
    test -n "$id" || { echo "Missing running service: $service" >&2; exit 1; }
    ref=$(docker inspect -f '{{.Config.Image}}' "$id")
    digest=$(docker inspect -f '{{.Image}}' "$id")
    tag="${ref%:latest}:backup-$(basename "$folder")"
    docker tag "$digest" "$tag"
    printf '%s %s\n' "$tag" "$ref" >>"$folder/images.tmp"
done <"$folder/services"
mv "$folder/images.tmp" "$folder/images"
echo "Image tags: $folder/images"
# The per-task image runs outside the Compose service list.
node=$("$dc" ps -q node)
runtime=$(docker inspect -f '{{range .Config.Env}}{{println .}}{{end}}' "$node" |
    sed -n 's/^AGENTGRID_SANDBOX_IMAGE=//p')
if [[ -n "$runtime" ]]; then
    project=$(docker inspect -f '{{index .Config.Labels "com.docker.compose.project"}}' "$node")
    tag="$project-runtime:backup-$(basename "$folder")"
    docker tag "$runtime" "$tag"
    printf '%s %s\n' "$tag" "$runtime" >"$folder/runtime"
fi
