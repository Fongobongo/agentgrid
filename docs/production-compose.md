# Single-host AgentGrid with Docker Compose

## Install from a Git checkout

Run as a non-root user on a Linux x86-64 host with Git, Python 3.12 or
newer, local Docker Engine on /var/run/docker.sock, BuildKit and the Compose
plugin. The user needs Docker access. Enable Docker at boot. Check free disk
space for Rust build caches and runtime images. The first build downloads
packages from Docker Hub, npm, crates.io, GitHub and Node.js. Rust and Node.js
run inside the builders. Only Git-tracked working tree files enter the build.

```bash
./install.sh
./install.sh --doctor
```

By default the state directory is `~/agentgrid-run`, the project is
`agentgrid-production` and the panel is [local](http://127.0.0.1:7800/#/admin).
For a remote host use an SSH forward such as
`ssh -L 7800:127.0.0.1:7800 user@server`. Log in as `admin` with the generated
password from `~/agentgrid-run/compose/admin-password` (mode 0600). Change
the password and remove that file when the node is enrolled. New installs
create the SQLite database, signing secret, first administrator, one-time node
enrollment and Docker sandbox runtime. An interrupted build can be retried
with `./install.sh` and the same `--root`. Existing settings are read from
`compose/compose.env` under that root.

Initial options can be combined as needed.

- `--root /srv/ag --project grid2 --port 8800` selects a separate empty state
  directory, Compose project and panel port. Choose short absolute paths
  without spaces. Use the same `--root` for subsequent operations.
  The node proxy and tunnel metrics default to 19481 and 20242 for port 7800,
  or the next two ports for another panel port. Override with `--proxy-port`
  and `--metrics-port`.
- `--local-repo /srv/code --git-credentials /srv/secrets/git-credentials`
  mounts a local project read-only and a Git credential-store file. By
  default the mount directory and credential file are empty.
- `--panel-url https://grid.example.org` configures the Telegram /panel link.
  Point DNS and an HTTPS reverse proxy to the loopback service separately.
  Alternatively `--quick-tunnel` publishes a temporary public URL after setup.
  Neither external access nor Telegram polling is enabled by default.
- `--prebuilt` uses an existing `target/compose-context` from prepare.sh and
  the local runtime image. Use only with trusted compatible binaries.

In **Admin → Server setup**, check the online node, register repositories
and configure model provider keys, model probes, role selections and fallback
order. Configure provider access and allowed sandbox network policy in the
node settings before using external services. Enable Telegram only after
setting the bot token and permitted chats. The installer leaves unattended
unsafe execution off on new installs. The diagnostic runs adapter version
checks without contacting providers. It warns about missing repository paths
and broken Git worktree pointers.

**Admin → Transfer model settings** exports provider, tier, model names,
selections and fallback order. It excludes credentials and URLs. Preview the
file on the destination. Missing models can be added disabled. Configure
endpoints, add keys, enable models and probe fallback targets before opening
the file again. Applying the preview replaces the three selections and the
listed chains. Other chains remain unchanged. The UI writes in separate API
calls, so review any partially applied import after an error.

For voice messages, choose a speech model and run `/stt setup` in an approved
chat. The node image includes Python and venv support. Node virtual environments
and downloaded weights under `node1/stt` stay outside portable backups. Repeat
setup after migration. The first transcription may download model weights.
For an offline migration, also transfer the trusted Hugging Face model cache
to `node1/stt/huggingface` on the destination.

Telegram assemblies use inactivity monitoring by default. After 90 seconds
without a worker tool or output event, the control plane can schedule a
read-only check by the intake model (`reception`). The check receives the age
of the last event and a short tool history. If work resumes while the check
runs, the control plane discards any stale request to stop or retry.
Checks need a free execution slot. If none is available, the check waits
in the queue. A failed or inconclusive check leaves the worker running.

New tasks of every role have no fixed wall-clock limit by default. The
node stops the adapter after an hour without stdout, stderr, tool, artifact
or result events. Monitored workers and integrators use the front monitor
instead. Automatic assemblies have no default four-hour cap.

To set a fixed default, configure `AGENTGRID_DEFAULT_TASK_TIMEOUT_SECS`
in the Compose environment and recreate the control plane. Set
`AGENTGRID_ASSEMBLY_WORKER_TIMEOUT_SECS` to override the monitor policy
for workers and integrators. Both settings default to 0 and accept a
positive duration of 60–86400 seconds. Explicit run budgets, manual
cancellation, validation timeouts and resource limits still apply.
Upgrade the node alongside the control plane. Older nodes use the finite
compatibility timeout carried by each assignment.

After a worker or integrator timeout, assembly recovery can continue once
on the same route. A saved commit with a nonempty cumulative patch becomes
the starting tree for the retry. It grants no review or publication approval.
Further timeouts permit switching to unused verified free routes.
Integrators without a configured fallback chain can use the front chain.
If no eligible route remains, recovery pauses for operator review.

When an adapter reports output exhaustion on a failed worker or integrator
task, KRIBot automatically requests a split. This works with a single model
and requires no planning call. The first edit inherits the saved snapshot.
Independent review sections become up to eight sequential edits. A single
finding or a plain task gets one edit followed by a fresh context for tests
and acceptance checks. The original step retains its downstream dependencies
and review requirements. Generated edits cannot recursively split themselves.
A dedicated conflict merge retains its own recovery policy.

The gateway checks every 30 seconds for ordinary project assemblies resumed
via the API. It restores notifications only for an unambiguous recovery ticket
in an allowed chat. A restored watcher reports the current stage immediately.
For ordinary assemblies, stage or assignment changes trigger an update at
most once a minute. Unchanged runs retain the 30-minute progress interval.
Ordered series keep their own delivery queue.

Telegram progress and `/show` list assigned, running and validating executors
across roles, including review, integration, monitoring and triage. The
implementation task count is separate from the total step count. The regular
slot count reflects configured concurrency and the front reserve. Placement
can still be limited by node health, resources and dependencies. Work from
other chats is counted anonymously.
Use `/show wfr-…` with the full run ID for a current step breakdown. Intermediate
agent instructions and plans remain available in the control plane.
For a failed assembly, use `/why wfr-…` with the full run ID to see the failed
step, adapter, duration, attempt count, last tool and error codes when available.
The gateway reads stored events without restarting the assembly. Older DSH
attempts can lack a provider status.

### Recovering a stopped assembly in Telegram

For a Telegram assembly or an ordered series, the gateway checks the failed
step against the control plane's recovery policy. The architect can request
a retry, a targeted correction or a switch to a verified free fallback.
Recognized transport and configuration errors use the recorded diagnosis.
Billing failures, throttling and recognized provider outages skip ordinary
retries. If a smaller edit also exhausts its output, it can use the same
fallback policy. Each switch rechecks the configured chain and selects an
enabled, probe-verified free route that is currently unblocked. The control
plane excludes routes already tried on this step, including after a restart.
Workers, integrators and collectors without a configured chain can inherit
the front chain. An explicitly empty chain disables inheritance.

### Assembly step limit

In **Model catalog**, set **Assembly step limit** and click **Save limits**.
Zero (the default) leaves the number of steps unlimited. A positive value
counts started steps including repairs and verification. The setting is
stored as `assembly_step_limit` on `/v1/model-catalog/check/settings`.
New auto-approved assemblies inherit it unless they specify their own budget.
Existing budgets and the separate timer and cost settings are preserved.

An administrator can explicitly apply the current step limit to a standalone
assembly stopped by `max_rounds` during its final review. Use `resume-rounds`
on the workflow recovery endpoint with the cancelled verifier task ID.
The review must be the only unfinished step and publication must not have
started. The scheduler repeats the review with the original dependencies.

### Waiting for free routes

In Control Plane, open **Model catalog** and set **Free route retry limit**.
The default of **0** waits indefinitely. A positive value pauses a step after
that many rounds without a usable route. The setting is also available as
`route_retry_limit` on `/v1/model-catalog/check/settings`.

Once the eligible free routes have failed, the assembly stays running and
the step waits without occupying a worker. The first check is due after one
minute. Subsequent checks back off to two, four, eight and then sixteen
minutes. A round probes the enabled free entries in the configured chain,
including previously attempted entries. A cooldown skips that entry. If all
are cooling down, the scheduler checks again later without counting a round.
The scheduler rechecks the chain, tier and failed task before dispatching.
A probe followed by another provider failure keeps the step's counter.

SQLite preserves the schedule across restarts. Telegram shows the waiting
step and check count. Cancellation, explicit retry restrictions, workflow
budgets and publication checks still apply. An empty chain or a chain with
no enabled free entries requires configuration. Inspecting options alone
never probes. Older stopped runs can use the refresh action to recheck
throttled routes.

Other task retries still follow the project's configured model chain,
including any paid models already in that chain.

The control plane records each automatic action in the audit log in the
same transaction as the restart. Retries, corrections and splits can each run once
per step, even after a gateway restart. Review corrections continue while
the reports show fresh progress and the workflow budget allows it. Repeated
findings require a regression test that fails before the fix and passes after it.
The bot sends a progress notice when it resumes work.

For a rejected review the architect sees the complete latest report and,
when available, the previous report. It selects up to eight consecutive
groups by line number. The control plane takes the text directly from the
stored report. Each correction starts from the preceding commit. A conflict
review keeps its original merge task. The original read-only review must
pass before dependent work or publication can proceed.

After the first round, the control plane compares successive cumulative
patches and the latest verifier's tool output. A changed implementation and
a changed test with a matching passing result can show partial progress
when both reports mention the affected symbol. The architect checks relevance
and can request a split by report headings without citing a fully resolved
finding. Each symbol counts once per review step. A new named regression
test can provide further evidence for a previously credited function if the
implementation changed again, the test calls that function and contains an
assertion, and the verifier recorded the named test passing. The test name
must start with the function name and an underscore. The audit log prevents
reusing that evidence after a restart. Passing checks alone never approve
the changes.

The gateway saves the stop reason with the failed task for the recovery
notification and `/why`. The architect can flag conflicting requirements,
unsafe changes, missing prerequisites, a required user decision, lack of
progress or unrelated checks. A bare `PAUSE` is reported as unexplained.
The gateway reports invalid plans, rejected citations and service failures
separately. It never forwards arbitrary model text as a diagnosis.

If the patch is unavailable, exceeds 8 MiB, or the test output is unrecognized,
the architect must cite a resolved finding and confirmation in the new report.
The control plane rejects repeated evidence, commits or nonempty patch digests.
If reports repeat, evidence is
missing, requirements conflict, the architect cannot return a valid plan,
or the budget is exhausted, automatic correction stops. Reports that exceed
the configured planning request size are never silently shortened.

The gateway asks for a decision when safe actions are exhausted, the cause
is unclear or the operation requires operator attention, including credential
failures and uncertain publication. Use `/why wfr-…` in the original chat
to reopen the menu. Viewing details never restarts work. Actions are tied
to the failed task so an old button cannot restart its replacement.

* **Apply recommended fix** requests a focused correction. A rejected review
  must pass again before dependent work or publication can proceed.
* **Replan affected work** requests a revised plan for the failed step only.
  **Retry affected step** keeps the original prerequisites.
* **Try another model** requires an available, probe-verified fallback.
  Check the displayed provider and model for possible charges.
* **Provide instructions** opens a reply prompt. You can also reply directly
  to the menu with text or voice. Avoid sending credentials.
* **Show details** and **Keep paused** leave the run unchanged.
  **Cancel assembly** requires a second confirmation.

Resuming an ordered series retains its current item. The next item still
requires a verified push receipt. Runs with a recorded push, legacy direct
publication or incompatible series policy require manual review.

When the planning architect uses the same adapter and model as `front`,
it inherits the `front` fallback chain unless a separate `brain` chain is
configured. A dedicated planning model or adapter keeps its own retry policy.
Check the cost of each configured fallback before enabling automatic retries.

## Parallel assembly workers

The scheduler can run independent steps in separate worktrees. It honours
dependencies and ordered publication. To run up to four workers and keep
one slot for intake and monitoring, set these values in `compose/compose.env`
and recreate the node and control plane.

```dotenv
AGENTGRID_MAX_CONCURRENCY=5
AGENTGRID_RESERVE_FRONT_SLOT=1
AGENTGRID_MAX_RSS_MIB=2048
AGENTGRID_NVIDIA_WORKER_KEY_ROLES=programmer,designer,integrator,collector
```

The last setting opts the listed roles into sharing their NVIDIA credentials
for OMP workflow workers, integrators and collectors on the same node.
Only enable it for interchangeable credentials with the same permissions.
Configure the corresponding `NVIDIA_API_KEY_<ROLE>` entries in the control
plane. Each attempt prefers its own role and leases a free key for repair
rounds too. If the pool is unavailable the ordinary role key is used.
The node keeps capacity checks enabled. Reduce concurrency on smaller hosts.
Backup restore carries these settings over. Fresh installations default to
two slots and no credential sharing.

## Back up and move a server

```bash
./install.sh --backup
./install.sh --schedule 03:15
./install.sh --schedule off
```

The first command prints a private archive path under `backups/`. Verify a
trusted archive offline with `./install.sh --verify-backup /secure/backup.tar.gz`. The next
two enable and disable a daily user cron job in server local time. Cron must
be running and the checkout must stay in place. The job verifies each archive before rotation and keeps seven successful
daily archives, preserves manual backups and appends to `backup.log` in the
state directory. Active work prevents a snapshot. Check the log for skips.

Each update checkpoint keeps a compressed `backup.tar.gz` beside its Docker
metadata. These checkpoints are independent of daily rotation. The scheduled
restore check uses temporary space under `backups/` for the unpacked files
and a second database copy. Allow space for both.

On first startup with schema 136, the control plane rebuilds event search
and compresses existing stdout, stderr, tool and log payloads between 1 KiB
and 16 MiB when zstd reduces their size. Allow extra startup time and free
space for the migration WAL. SQLite reuses freed pages inside the live file.
The event API still returns JSON. Direct SQLite reads of `task_events.payload`
may now return a zstd BLOB. The `decoded_task_events` view requires the
control plane's SQLite functions. For rollback to an older binary, restore
the matching pre-upgrade checkpoint in a separate directory.

Archives contain plaintext secrets including the database encryption key,
node credentials and possibly model, Git or bot credentials inside project
files. Protect them like administrator access and transfer them over a secure
channel. Keep a separate encrypted off-host copy. Only restore trusted
archives. In particular node.env is executable shell configuration.

1. Pause incoming work, wait for idle and stop the old stack with
   `deploy/compose/production.sh stop`. Run `./install.sh --backup` again.
   Transfer the archive, external repositories and host Git credentials
   separately. Do not start two hosts with the same node credentials.
2. On the destination use a compatible checkout and an empty directory.

   ```bash
   ./install.sh --restore /secure/backup.tar.gz --local-repo /srv/code --git-credentials /srv/secrets/git-credentials
   ./install.sh --doctor
   ```

   Omit the optional mounts if unused. A completed Compose checkpoint
   directory also works, including older directories with uncompressed
   `state.tar` and `control-plane.db` files. The installer checks SQLite integrity,
   remaps managed paths, resets web sessions, preserves user accounts and
   node identity, and disables Telegram autostart. Log in with your existing
   password. Review project paths, sandbox settings, keys and push permissions.
3. Reconfigure the public route and backup schedule on the new host. Verify
   the source is stopped before manually starting Telegram and enabling
   autostart. Keep the old host offline until the migration is verified.

State includes the main database and history, JWT secret, configured models,
roles, workflows, project files under the state directory, node repositories,
worktrees, artifacts and OpenCode configuration and session database when
present. External paths, host credentials, certificates, toolchains and
container images require separate provisioning. Recheck custom absolute
paths in project commands, hooks and provider configuration.

## Update the installed checkout

```bash
git pull --ff-only
./install.sh --update
./install.sh --rollback "$HOME/agentgrid-run/backups/20261222T115612Z"
```

Use the checkpoint directory printed during your update in the rollback
command. The installer saves state and tags running images before building.
Rollback restores local image tags and recreates services, including the
tunnel when enabled. It keeps current data. For incompatible schema changes,
restore a matching checkpoint in a separate empty root using the previous
checkout. Keep image tags until you have verified the new release.

## Operate the stack

This deployment runs one enrolled node on Linux.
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
- AgentGrid reuses project containers by slot and sandbox settings. Read-only
  checks and writable tasks use separate containers. With the default numeric
  user, each attempt mounts a fresh disk-backed `/tmp`. Cargo package archives
  and npm content caches survive across slots of the same project and policy.
  Build trees and temporary source copies are discarded when the attempt ends.
  A read-only root keeps its existing tmpfs. Custom sandbox users with a
  different UID keep the container's own temporary directory.
- Every 30 seconds the node checks for disk pressure. Below 2 GiB above the
  configured disk floor (7 GiB free by default), it removes stopped project
  containers on that node, skipping leased slots. If space is still low, it
  can discard package caches when no project leases are active. The 5 GiB
  default scheduling floor is unchanged. Telegram shows queued verification
  steps and reports available disk space for a degraded node.
- The node runs an ephemeral OpenCode client for each proxy request. Set
  `AG_OPENCODE_HOST_SERVICE=/home/user/.local/state/opencode/service.json`
  in `compose.env` to reuse a trusted local OpenCode v2 server owned by
  `AG_UID`. The client mounts only its request directory and the read-only
  service file, authenticates on loopback and checks the server PID.
  Archived requests then use the host's provider accounts, quotas and history.
  AgentGrid never starts or stops the host server.
- With this setting unset or the host service unavailable, the CLI runs
  with `--standalone` on a bridge network using `AG_STATE/opencode`.
  Both modes remove the client container after the request. Model errors
  are returned directly. On upgrade, stop the old OpenCode service after
  active requests finish and disable its restart policy. Rebuild the node
  before deploying the new wrapper.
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

### Updating Control Plane while workers are busy

For an installation with a verified backup and a schema compatible
with both releases, stage the release with `prepare.sh` as shown below. Start
the updater from the repository root.

```bash
systemd-run --user --unit=agentgrid-update-cp --working-directory="$PWD" \
  "$PWD/deploy/compose/update_cp.py" --build
journalctl --user -fu agentgrid-update-cp
```

The `--build` option tags the running images for rollback before Compose
replaces their tags. Omit it only for prebuilt images with the previous
images still available locally. If an old image ID has disappeared, supply
`--rollback-tag TAG` for trusted local images rebuilt from the prior release.
The updater checks their binaries against the running containers.
Append `--with-gateway` or `--with-node` to include those local services.
Use `--node-only` for just the local Compose node. Add `--checkpoint` to
save a compressed backup after active work finishes and before activation. Remote nodes participate
in the scheduling pause and retain their installed binaries. To run in the foreground, execute
`deploy/compose/update_cp.py --build` directly. The updater uses the Compose environment
selected by `production.sh`. With systemd, pass a custom environment path using
`--setenv=AG_COMPOSE_ENV=/absolute/path` before the executable. Supply
`--credentials FILE` for a custom private file containing `ADMIN_USER` and
`ADMIN_PASS` (default `$AG_ROOT/credentials.env` for the standard layout).

Both `./install.sh --update` and the staged updater request an administrative
scheduling pause from the CP. The CP blocks new assignments transactionally
on all nodes, including nodes joining during the pause. It informs nodes in
heartbeat responses. Existing assignments finish normally, queued work stays
queued, and manual drains are preserved. The updater waits without a task
deadline. The pause survives CP restarts and expires 30 minutes after its
last renewal if the updater dies. Renewals run every five minutes.
A pre-0137 CP needs a single enrolled, connected and undrained node for
the first automated upgrade. It uses that node's legacy drain.

The full installer checkpoints the paused deployment before building.
The staged updater builds first, checks the container and image IDs again
after the wait, verifies readiness and binary hashes, and attempts image
rollback on failure. Both release the pause on exit.
The configurable `--startup-timeout` (900 seconds,
0 for unlimited) applies only to readiness after restart. Monitor the journal
until scheduling is restored. The transient unit requires a running user
manager and does not survive a host reboot.

### Full stack update

At an idle point run `deploy/compose/checkpoint.sh` before rebuilding. Pass
the installation root as the first argument for a custom location. It rejects
active work, verifies a SQLite snapshot, archives essential state and tags
the running images. Checkpoints are private and contain secrets. Copy them
to protected storage. Back up external repositories, host Git credentials and the runtime image separately. The state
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
