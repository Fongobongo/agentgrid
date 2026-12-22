# Single-host AgentGrid with Docker Compose

This deployment runs an existing Linux installation with one enrolled node.
The wrapper selects `docker-compose.production.yml` and reads
`~/agentgrid-run/compose/compose.env`. Set `AG_COMPOSE_ENV` to change that path.
Run these commands from the repository root.

```bash
dc=deploy/compose/production.sh
"$dc" ps
"$dc" logs --tail 50 control-plane node
"$dc" exec -T control-plane tail -n 50 /state/gateway.log
"$dc" up -d --wait --no-build
```

Docker must start at boot. The services use `restart: unless-stopped`.
An intentional stop persists until you start the service again. Health checks
report failures. Docker restarts processes that exit. Check unhealthy services
with `ps` and `logs` before restarting them. An OS reboot can start containers
in any order, so the gateway bridge reconnects and the node retries CP access.

## Components and trust

- The control plane listens on loopback. It serves the bundled UI and uses a
  dedicated SQLite directory. The JWT key must match the existing database.
- The gateway runs in a separate container. The Telegram integration's start,
  stop, autostart, token refresh and logs still belong to CP. The CP child in
  the status API is a local bridge. Its Unix socket connection controls the
  actual long-poll process. The gateway container remains available when the
  operator stops polling. To check the actual process, run
  `"$dc" exec -T gateway pgrep -x agentgrid-gatew`.
- Only the trusted node mounts the Docker socket. This gives it administrative
  control over the host Docker engine. Keep the node, its configuration and
  image sources trusted. Agent work runs in separate project containers created
  on demand. Keep their runtime image available on the host. The node's
  workspace, repository mirrors and temporary socket directory must have the
  same absolute paths on the host and in the node container.
- The OpenCode server uses a dedicated home on a bridge network with no
  published ports. The node's local proxy launches the CLI via Docker exec
  in this service and shares temporary request directories. Existing interactive
  OpenCode sessions on the host remain independent.
- The optional `tunnel` profile publishes CP using a Cloudflare Quick Tunnel.
  Enabling it makes the login page reachable from the internet. Use it only
  with an already configured, authenticated instance. The address can change
  when cloudflared restarts. In an approved Telegram chat, send `/panel` or
  `/cp` to get the current HTTPS link. The gateway checks the local tunnel
  readiness and hostname each time. From the host, find it with
  `"$dc" logs cloudflared | grep -Eo 'https://[-a-z0-9]+\.trycloudflare\.com' | tail -1`.
  Disable the profile and remove the old container with
  `"$dc" up -d --no-build --remove-orphans` to return to local access.

## Prepare an existing installation

1. Copy [production.env.example](../deploy/compose/production.env.example)
   outside the checkout. Use `id -u`, `id -g` and `stat -c %g /var/run/docker.sock`
   for the three IDs. Keep this directory private. Set `AG_ROOT` to the live
   installation and `AG_STATE` to its `compose` subdirectory. Configure an
   additional local repository mount if needed. Other local repos need matching
   bind mounts. Keep the node's server URL consistent with `AG_PORT`.
2. Create directories `cp`, `bridge`, `opencode` and `tmp` under `AG_STATE`,
   owned by the configured user with mode 0700. Store just the existing JWT
   secret in `AG_STATE/jwt` with mode 0600. Place the desired OpenCode
   configuration in `opencode/.config/opencode/opencode.json`. Keep Docker,
   Git and model credentials out of the build context.
3. Preserve `AG_ROOT/node1`, including `credential.json`, `adapter-setup.env`
   and the trusted shell configuration `node.env`. Keep artifacts and projects
   under `AG_ROOT`. The Git credentials file is mounted read-only on the node.
   Set up the runtime image, installed adapter binaries, Docker CLI, OpenCode v2
   and cloudflared. Use `AG_ADAPTER_DIR`, `AG_OPENCODE_BIN` and `AG_TUNNEL_BIN`
   to override the defaults in `prepare.sh`.
4. Build the images as below. Check for active tasks and pending workflows.
   Back up the old installation with `deploy/compose/backup.py --before-migration`.
   Stop the original CP, node and tunnel. Take a final SQLite backup with
   Python's SQLite backup API into `AG_STATE/cp/control-plane.db`. Keep the old
   installation for rollback. Never run two Telegram clients with the same
   token, or two nodes sharing an enrollment. Start the stack and verify the
   node identity, project list, integration status and health checks.
5. On this migrated layout, existing host paths for the database, lock, gateway
   token and logs may be symbolic links. Back up the real directories. Keep
   SQLite WAL and SHM files beside the actual database.

## Updates and rollback

At an idle point run `deploy/compose/checkpoint.sh` before rebuilding. Pass
the installation root as the first argument for a custom location. It rejects
active work, verifies a SQLite snapshot, archives essential state and tags
the running images. Checkpoints are private and contain secrets. Copy them
to protected storage. Back up external repositories, the OpenCode session
database, host Git credentials and the runtime image separately. The state
archive omits replaceable toolchains and CLI installations.

```bash
(cd web && npm ci && npm run build)
cargo build --release --locked -p agentgrid-control-plane -p agentgrid-gateway -p agentgrid-node-daemon -p agentgrid-adapters --bins
deploy/compose/prepare.sh
dc=deploy/compose/production.sh
"$dc" config --quiet
COMPOSE_PARALLEL_LIMIT=1 "$dc" build
"$dc" up -d --wait --no-build
"$dc" ps
```

To roll back the binaries with a compatible schema, select a complete
checkpoint, return to its Compose configuration and use its saved image tags.

```bash
test -f "$checkpoint/complete" && test -s "$checkpoint/images" || exit 1
while read -r previous current; do docker tag "$previous" "$current" || exit 1; done < "$checkpoint/images"
deploy/compose/production.sh up -d --no-build --wait
```

If the old binary requires the earlier schema, stop the stack first. Save
the current database directory intact, restore the verified snapshot to a
fresh directory with the original owner, and restore matching secrets and
artifacts before starting. A database restore discards changes made after
the checkpoint. Inspect the archive in a separate directory before restoring
any additional files.
