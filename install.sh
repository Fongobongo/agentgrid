#!/bin/sh
set -eu
exec python3 "$(dirname "$0")/deploy/compose/install.py" "$@"
