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
