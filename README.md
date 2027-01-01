# agentgrid

Distributed orchestrator for coding agents. A control plane dispatches tasks to
node daemons, each running an LLM agent adapter (Claude Code / Codex / OpenCode)
in an isolated git worktree. SQLite WAL on local disk, single active
control-plane instance.

> Status: v0.5.3 — see [CHANGELOG.md](CHANGELOG.md).

## Install on a Linux server

Run `./install.sh` from a Git checkout with Python 3.12+, Docker and Compose.
For prerequisites, initial login, backup scheduling, migration and rollback,
see the [single-host deployment guide](docs/production-compose.md).

## Why this instead of k8s Jobs + cron + a queue?

Those tools assume the workload is code you trust. A fleet of autonomous
coding agents is different:

- **Agents are untrusted code doing file I/O on your repos** — agentgrid gives
  each attempt its own git worktree and process group, optional Docker/Podman
  sandbox with network/secrets policy, per-attempt fencing tokens, and a
  command allow/deny guard. A k8s Job with `--dangerously-skip-permissions`
  gives you none of that.
- **Every run is a reviewable artifact, not a log line** — `changes.patch`,
  validation logs and the full agent event stream (idempotent, resumable,
  FTS-searchable) per attempt, plus audit-only guards (secret scans in diffs,
  claimed-finish-vs-actual-commit checks, unrequested-hash scope-creep flags).
- **One binary, one SQLite file, zero runtime deps** — control plane is a
  single Rust binary with bundled SQLite (rustls TLS, no external DB, no
  Docker required at runtime). Install = copy a binary + `./install-*.sh`.
  No k8s API server, no Redis, no Postgres operator.
- **Human gates where they matter** — patch-review approvals (web/TUI/mobile),
  multi-adapter consensus review, read-only verifier sessions, and a built-in
  executor–verifier loop so an agent never grades its own work.

If you already run k8s and just need a cron-shaped container, use k8s. If you
run fleets of coding agents against real repositories, that's the gap this
fills.

## Feature maturity

| Area | Status | Notes |
|------|--------|-------|
| tasks / nodes / attempts / events / Git worktrees / adapters / artifacts | **stable** | core lifecycle, cross-node isolation, fencing tokens, retention |
| auth (JWT, setup-token bootstrap), CLI (`ag`), web UI | **beta** | usable, APIs still settling pre-1.0; UI embedded in the control-plane binary |
| WebSocket node transport (default), long-poll fallback | **stable** | `AGENTGRID_TRANSPORT=ws\|poll\|auto`; see runbook |
| opencode profiles (revisions, TTL, A/B, pinned skills, drift auto-heal) | **beta** | CP-hosted config + WS push apply; UI + CLI surface stable |
| `ag index` symbol index + digest injector | **beta** | tree-sitter extraction (rust/ts/tsx/js/python/go/java/c/cpp), `--find` lookup; digest opt-in via `AGENTGRID_REPO_INDEX` |
| workflows (DAG / schedule / run projection) | **beta** | contract frozen by ADR 0013; additive-only evolution |
| ACP gateway / Telegram gateway | **experimental** | separate binaries, not in the minimal release by default |
| skills / MCP registry | **beta** | contract frozen by ADR 0013; server is source of truth |
| schedules / plan expansion / zeroshot / context provider | **beta** | contract frozen by ADR 0014 |
| Docker/Podman sandbox backend | **beta** | the worktree is **not** a security sandbox — run untrusted agents in the Docker sandbox with a restrictive network/secrets policy |

Untrusted agents must run under the Docker/Podman sandbox with `permission_interception` and a network/secrets policy. A plain git worktree is **not** isolation against hostile code — see [`docs/decisions/threat-model.md`](docs/decisions/threat-model.md). The project's answer to the external security review — which findings are closed and which five still carry a documented residual risk — is in [`docs/security-review-response.md`](docs/security-review-response.md).

## Architecture

- **control-plane** (Axum + SQLite): task/attempt state machine, scheduler,
  node assignment over WebSocket or long-poll, idempotent event ingest,
  artifacts, auth (JWT). The web UI is **embedded in the binary** (rust-embed),
  so the release artifact is self-contained — no side files.
- **node-daemon**: WebSocket control channel (default; falls back to long-poll),
  adapter subprocess per attempt in its own worktree + process group, streams
  stdout/stderr as events, reports completion.
- **adapters**: `mock` (no LLM), `claude`, `codex`, `opencode`, `aider`, `pi` — translate the agent's
  JSON events into the agentgrid contract.
- **cli** (`ag`): submit/inspect tasks, list nodes, mint tokens, run server,
  index a repo into a symbol packet for system-prompt injection
  (`ag index`, `ag index --find <name>`).
- **web**: TypeScript UI (Vite + React) served by the control plane.

## Quickstart: single binary

The control plane ships as a static musl binary with the web UI embedded:

    curl -LO https://github.com/Fongobongo/agentgrid/releases/latest/download/agentgrid-x86_64-unknown-linux-musl.tar.gz
    tar xzf agentgrid-*.tar.gz
    ./agentgrid-control-plane            # listens on 127.0.0.1:7800, logs a one-time setup token

Pick the `musl` tarball. It is statically linked and runs on any distro. The
`x86_64-unknown-linux-gnu` tarball is the fallback for hosts where musl
misbehaves with DNS or a proxy; it needs no more than glibc 2.31 (the current
build needs 2.18), so Debian 11+ and Ubuntu 20.04+ are covered.

Open http://127.0.0.1:7800, switch to **setup**, paste the setup token from
the server log, and create the first admin. Then `ag login` from the bundled
CLI (`./ag login admin <password>`) and submit a task. The binary keeps all state in `./control-plane.db` plus an
`./artifacts/` dir next to it (relocate via `AGENTGRID_DB`).

## Quickstart (Docker)

Images are prebuilt as `ag-cp:test` / `ag-node:test` (or `docker compose build`).
Bring the stack up — this bootstraps a user, mints node enrollment tokens, and
writes a gitignored, mode-0600 `.env` in the repo root (the file Compose
auto-loads, so later `docker compose ps`/`down` also work from a fresh shell):

    ./deploy/compose/up.sh

`up.sh` starts all three services; there is no second `docker compose up -d`.
Control plane: http://127.0.0.1:7800. `up.sh` generates a random admin
password and prints it once (no baked-in `admin/changeme`). Two node daemons
(mock adapters) come online; submit a task:

    export AGENTGRID_SERVER=http://127.0.0.1:7800
    ag login admin <password-printed-by-up.sh>
    ag run <repo> "your prompt here" --adapter mock

Tear down: `./deploy/compose/down.sh` (or `docker compose down`).

> This is the **demo/eval** path: `docker-compose.demo.yml` makes the control
> plane reachable on the loopback address and runs mock adapters. For an
> existing single-host installation, see the [production Compose stack](docs/production-compose.md).
> A fresh single-host install can also use the systemd installers —
> `deploy/install-control-plane.sh` (binds `127.0.0.1:7800` by default; pass
> `--listen 0.0.0.0` only with TLS) and `deploy/install-node.sh` (creates an
> unprivileged `agentgrid` user, installs a hardened systemd unit, and scrubs the
> enrollment token after first connect). Both are idempotent.
>
> Adding a host the control plane cannot ssh *into* (NAT, no sshd, another
> team's machine) is one line, minted by the panel under
> `Nodes → Install node…`:
> `curl -fsSL <cp>/v1/node/join.sh | sudo bash -s -- --token <t>`. The host
> pulls the daemon and the adapters from the control plane, verifies every byte
> against the bundle's SHA-256, and then runs the same installer — so the pull
> and push paths cannot drift. Needs `AGENTGRID_NODE_DIST` on the control plane;
> see [`docs/agent-ops.md`](docs/agent-ops.md#adding-a-node).
>
> Node transport defaults to **WebSocket** with automatic fallback to long
> polling (set `AGENTGRID_TRANSPORT=poll|ws|auto` on a node to pin one).
> See [`docs/runbook-transport.md`](docs/runbook-transport.md) for the
> poll-vs-ws tradeoffs, fallback semantics, and node migration guidance.

## Quickstart: first real task (~15 minutes)

The mock quickstart proves the plumbing; this one runs a real coding agent.
Only the `claude` adapter is wired end-to-end today (see
[`docs/adapters.md`](docs/adapters.md) for the contract).

1. Install the Claude Code CLI and export a key so the node can forward it:

       npm install -g @anthropic-ai/claude-code
       export ANTHROPIC_API_KEY=sk-ant-...

2. On the node host, run the daemon with the `claude` adapter and forward the
   key through `AGENTGRID_ADAPTER_ENV` (the daemon redacts it from streamed
   output):

       AGENTGRID_ADAPTER_ENV="ANTHROPIC_API_KEY=$ANTHROPIC_API_KEY" \
       AGENTGRID_ADAPTERS="mock,claude" \
       agentgrid-node-daemon

3. Submit a real task against a repository the node can clone:

       ag run https://github.com/you/repo.git "Create hello.py printing 'hi' and commit it" --adapter claude

4. Watch it live and collect the diff artifact when it succeeds:

       ag logs <task-id> --follow
       ag task show <task-id>

5. Search past work — task prompts or agent event payloads (FTS5):

       ag search "login bug"
       ag search --events "checkpoint saved"

6. Persist project memory across attempts (optional):

       ag brain <repo>            # writes AGENTS-BRAIN.md from task history
       # commit it; every attempt then appends the file as a "Project brain"
       # block to the prompt (absent file = no block, never a hard dependency)

Docker is the default agent sandbox for every registered project. Build its
runtime image on each Docker-capable node with `deploy/build-agent-sandbox.sh` (or
set `AGENTGRID_SANDBOX_IMAGE` to a prebuilt equivalent). Project containers survive
individual tasks and are removed after the project is deleted in the control
plane. For provider APIs, configure the node egress policy as appropriate, e.g.
`AGENTGRID_SANDBOX_NETWORK=unrestricted`. Explicit sandbox overrides remain
available for nodes using other isolation backends.

By default the adapter runs **without** permission bypass, so an unattended
run will pause at the first interactive prompt. For unattended operation use a
sandbox (`AGENTGRID_SANDBOX=docker`) plus the explicit opt-in
`AGENTGRID_UNSAFE_UNATTENDED=1` **and** the acknowledgement
`AGENTGRID_I_UNDERSTAND_UNSAFE=1` — the node refuses to start in unsafe mode
without both. See the threat model note above.

## OpenCode node (optional)

The `opencode` CLI is operator-provided by default. To bake it into a portable
node image:

    docker build --build-arg OPENCODE_VERSION=1.17.16 -f Dockerfile.node-daemon -t ag-node-opencode .

Then set `AGENTGRID_ADAPTER=adapter-opencode` / `AGENTGRID_ADAPTERS=opencode` on
the node, and provide the model key (e.g. `GOOGLE_GENERATIVE_AI_API_KEY`). See
`docs/deploy/reverse-proxy.md` for TLS termination in front of the plain-HTTP
control plane.

**Custom adapter runtime images.** The base node image does NOT ship a coding
agent runtime — adapters are operator-provided on the host or layered into a
derivative image, matching the `permissionInterception`/sandbox threat model.
For `opencode` use the `OPENCODE_VERSION` build-arg above. For a custom
runtime (Claude Code, an internal agent, etc.) extend the base image with a
`Dockerfile` like:

    FROM ag-node:test
    # install your runtime / adapter binary, then:
    ENV AGENTGRID_ADAPTERS=your-adapter

and run it with the same `docker-compose` hardening (`read_only`,
`cap_drop: ALL`, `security_opt: no-new-privileges`, workspace/repo on a
writable volume). See `Dockerfile.node-daemon` for the build-time
`OPENCODE_VERSION` pattern to mimic.

**Unattended permission bypass (unsafe).** By default the `claude` and
`opencode` adapters run **safe**: they do NOT pass `--dangerously-skip-permissions`
/ `--auto`, so an unattended run blocks on the first interactive prompt rather
than auto-running destructive tools. To allow an unattended agent to proceed
without prompts you must opt in explicitly with
`AGENTGRID_UNSAFE_UNATTENDED=1` (or the per-adapter `AGENTGRID_OPENCODE_AUTO`
knob for opencode). The adapter prints a stderr warning when the bypass is on.
Agent must run in a sandbox before enabling the bypass. Wrapper adapters
(`adapter-claude` / `adapter-opencode`) drive the agent CLI as a subprocess:
their `permission_interception` capability is `wrapper`, **not** structured —
the bypass flag is the only knob they apply, so an unsandboxed wrapper adapter in
unsafe mode gives the agent full host access. Only structured-interception /
container backends count as isolation; the worktree is **not** a security
boundary. Nodes running with the bypass are visible at a glance: the heartbeat
advertises `unsafe_active` + `permission_interception`, and `ag nodes` /
`ag node doctor` / the TUI node pane / the web Nodes table show an `UNSAFE` /
`⚠ unsafe` badge for them.

## Build from source

Requires Rust (edition 2021), git, and a C toolchain. SQLite is bundled and TLS
is rustls-only — no system OpenSSL/SQLite. Linux only (x86_64 tier 1,
aarch64 tier 2).

The compiler is pinned by `rust-toolchain.toml` (rustup auto-installs it on
first `cargo` invocation), so every machine — dev host, CI, release build —
compiles with the same toolchain. The workspace `rust-version` (the MSRV,
enforced by the `msrv` CI job) is the floor of the current `Cargo.lock`;
bump both together.

    cargo build --release
    cargo test --workspace

Binaries: `agentgrid-control-plane`, `agentgrid-node-daemon`, `ag`,
`adapter-{mock,claude,opencode}`.

### Reproducibility limitations (hardening P2 item 29)

Release builds are **not bit-reproducible** today. Known non-deterministic
inputs:

- **Build metadata**: Rust embeds the compiler version, crate hashes and
  path-dependent metadata into binaries; `-C metadata`/`remap-path-prefix` are
  not configured, so two builds on different machines yield different bytes.
- **Embedded timestamps**: `CHANGELOG.md`/version strings and any `env!`-based
  compile-time values may carry wall-clock data.
- **SQLite bundled builds**: `libsqlite3-sys` compiles C from source; the C
  compiler's version/optimizations leak into the final artifact.
- **Web bundle**: `vite build` outputs are content-hashed but the surrounding
  `index.html` embeds asset paths that depend on the build environment.

What IS reproducible: the **SHA256SUMS** published with each GitHub Release are
computed on the exact artifacts uploaded, so consumers can verify integrity of
what they download (not that a rebuild matches). The compiler itself is pinned
(`rust-toolchain.toml`); for bit-identical rebuilds a future pass would add
`remap-path-prefix` and reproduce the web bundle in a pinned container image.

## Windows

Windows is not a supported **deployment** target (nodes and control planes
are Linux — see `docs/compatibility-matrix.md`). Two supported paths from a
Windows workstation:

- **Dev host** — the workspace compiles and the pure unit tests run natively
  on Windows (unix-shell tests are `#[cfg(unix)]`-gated and skip). See
  "Local development on a Windows host" under Dev / ops notes.
- **WSL2 node** — run `agentgrid-node-daemon` inside a WSL2 distro
  (systemd-enabled or `nohup`), and keep each attempt's worktree inside the
  WSL ext4 filesystem (`~/...`), not on `/mnt/c/...` (NTFS mount kills git
  performance and breaks file modes). Linux kernel >= 5.10 applies (stock
  WSL2 yes).

## Dev / ops notes

- Only one control-plane instance per SQLite DB: a second launch is refused via
  an exclusive flock. Never run two against the same data dir.
- The node daemon emits an `attempt started` event on spawn; a slow agent that
  is silent past the 30s assignment lease no longer triggers a duplicate attempt.
- A warning is logged when an adapter exits 0 but produces no events, surfacing
  silent agents that yield empty "succeeded" tasks.

### `ag` exit codes

`ag` categorizes failures so scripts and CI can branch without parsing
stderr (Plan 1.10 #3):

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | generic failure (unexpected error) |
| 2 | usage error (bad arguments — clap convention) |
| 3 | auth failed (401/403, login rejected, bad token) |
| 4 | not found (unknown task/node/repo id) |
| 5 | control plane unreachable (connect/timeout) |
| 6 | request rejected by the server (409 conflict / 422 validation) |
| 7 | rate limited (429) |
| 10 | server error (5xx) |

### Local development on a Windows host

The workspace compiles and the pure unit tests run on Windows (dev-host
convenience only — nodes/control planes are Linux deployments). Unix-shell
tests (`sh -c` validation, flock, process-group kills) are `#[cfg(unix)]`-gated
and skip on Windows. Git-based tests neutralize the host's
`core.autocrlf` via a hermetic empty `GIT_CONFIG_SYSTEM/GLOBAL` so byte-exact
patch assertions hold regardless of the host's git defaults.

### Pre-commit hook (optional)

To run `cargo fmt --check` + `cargo clippy -D warnings` locally before each
commit (the same gates CI enforces):

```bash
git config core.hooksPath .githooks
```

The hook (`.githooks/pre-commit`) only fires when staged `.rs` files exist;
full `cargo test --workspace` stays in CI.

### Monitoring

The control plane serves Prometheus metrics at `GET /metrics`; see
`docs/monitoring.md` for the metric reference, alerting suggestions and a
ready-to-import Grafana dashboard (`deploy/grafana-dashboard.json`).

For daemon runtime configuration, `ag doctor runtime`, graceful shutdown, and
backup/restore rehearsal, see `docs/runtime-config.md`. The configuration
decision itself is recorded in
[`docs/decisions/0030-typed-runtime-config.md`](docs/decisions/0030-typed-runtime-config.md);
the release branch and tag flow is in
[`docs/release-process.md`](docs/release-process.md).


### Project assemblies in the web UI and Telegram

In **Platform → Projects**, select a repository and save its push mode under
**Project push settings**. **Workflows → Assemble** uses the same setting.
Select **Skip push for this run** to keep one result local. Collector publication
is an explicit alternative that runs before final review. **Runs** shows the
reported push outcome and offers a patch download when available.

A Telegram project build or `/assemble` with a selected project requests automatic
publication to the registered GitHub repository's default branch. The project
**Publication approval** setting applies to new assemblies. The default
(`automatic`) publishes the final collector commit after successful checks.
Disabling push or changing its destination mode before assignment or redelivery
withholds publication. Plan approval and verification tasks remain independent.
Choose `verifier` to require an extra read-only review with an explicit
`APPROVE` on an unchanged commit. Choose `manual` to also inspect and allow
the inputs to that review in **Approvals** or Telegram `/approvals`. Denial
or expiry after 24 hours blocks publication. The node uses its GitHub token or existing
Git credential helper. No force push or PR is involved.

| Telegram command | Applies to new runs of project `demo` |
| --- | --- |
| `/project push demo` | Show the current mode |
| `/project push demo default` | Push to the configured default branch |
| `/project push demo branch` | Push to `assembly/<run-id>` |
| `/project push demo off` | Keep results on the node |

Project chat intake, repository research and planning receive read-only
assignments. The node discards worktree changes from these stages. Workers
edit and test files, and the node creates commits outside the agent sandbox.

In project chat, ask “Что дальше?” or “Что осталось?” to check the current
checkout. The node searches tracked text documents in nested directories by
name, section headings and checklists. File names matching `*plan*` in any
letter case, including `ProjectPlanV2.md`, are candidates. Examples include `ROADMAP.md`,
`plans/release.md`, `TODO` and `strategy/next.txt`. A plan request or an
ordered publication refreshes the list. Only paths and scan status are kept
in project settings. Automatic matches are candidates for the agent to read.

In **Projects → Project plans**, enter one repository-relative path per line
to select specific documents, or save an empty field for automatic discovery.
Use **Reload** to see the last scan. If a selected file moves, the gateway
reports missing paths and alternatives and pauses new plan work until the
selection is corrected. The scanner skips symbolic links, reads up to 256 KiB
per candidate and 32 MiB per scan, and returns at most 32 paths. The admin
API is `GET` and `PUT /v1/projects/{repository}/plans`.

For ordered publication, ask “Делай всё по очереди с коммитами и пушами”.
The gateway requires an explicit `SUFFICIENT` decision with an ordered list of
goals. In `default` mode the control plane saves the entire list and the first
run together in SQLite. Only one series can run per project. Each successful
assembly with a confirmed push starts the next goal from the published SHA. A failed
run, missing push confirmation or change of project, branch or push mode stops
the sequence. In `branch` and `off` modes one assembly handles the list so all
steps share the same history.

Once registered, a series continues while the gateway is offline and resumes
after a control plane restart. Redelivery of the same Telegram message returns
the existing series. The gateway retries pending reports on reconnect. A crash
between Telegram accepting a report and the gateway acknowledging delivery can
repeat that report. Queues from older gateway versions cannot be recovered.

Admins can read or set the same mode with `GET` or `PUT /v1/projects/demo/push-mode`.
The PUT body is a JSON string and preserves the approval policy.
Use `GET` or `PUT /v1/projects/demo/push-settings` for both fields together,
for example `{"mode":"branch","approval":"manual"}`. API clients opt in with
`auto_push: true` on `POST /v1/assembly`. Explicit `post_merge_review: true`
adds a verifier even for automatic publication. The explicit `github_push`
collector and PR workflow is a separate option.

The Telegram report distinguishes build success from publication. If the branch
has diverged or access is denied, use the authenticated `changes.patch` link.
The node keeps collected commits in its mirror under `refs/agentgrid/results/<task-id>`.
Docker agents can inspect the most recent 32 commits and compare the merged
tree with `agentgrid-base`. Git metadata is mounted read-only and the node
records edits after the agent finishes.

### Model catalog (paid / free)

**Platform → Model catalog** keeps two lists of model endpoints. Each entry
stores a provider (e.g. `openai`, `anthropic`, `openrouter`), an address/base
URL, a write-only token and the model id. Any entry can be selected as the
**input/front model**, the **brain/planner**, or the **default model for workers
on nodes**; explicit front/brain options in an assembly request and explicit
per-task model overrides still win.

A daily checker (`AGENTGRID_MODEL_CHECK_INTERVAL_SECS`, default 86400; HA
leader only) probes each enabled free entry against its provider's
`GET {base_url}/models`. One failed check only records a reason and increments
a counter; an entry is retired only after **three consecutive** failures
(`probe_failures` is shown in the UI). Transport failures are recorded but
never retire on their own. Newly seen upstream models are queued for review,
and the UI can add
or dismiss them. `POST /v1/model-catalog/check` runs a pass immediately and
`GET /v1/model-catalog/check/status` shows the last run. Daily checks can be
enabled per tier with `GET/PUT /v1/model-catalog/check/settings`
(`check_free` defaults to true, `check_paid` to false, `probe_daily` to true).
`POST /v1/model-catalog/probe` is a manual functional probe: it sends a tiny
`chat/completions` request to chosen (or all enabled) models and records
latency and redacted errors in the catalog view. Paid models are never probed
by the daily job unless `check_paid` is explicitly enabled.

A probe proves the endpoint answers, not that a particular adapter works with
it. When a real task fails with a provider `401`/`429` (auth rejected or rate
limited), the control plane marks that catalog entry `probe_status=error` and
records the redacted reason, so role selection and the fallback chain skip it
on the next task. Three consecutive runtime failures retire it just like three
failed daily checks; a later successful probe reactivates it. The reason is
also written to `task_events` as a `model_catalog/runtime_failure` audit note.

The **Model route health** section of the catalog page tracks the same signal
per `(adapter, provider, model, base_url)` combination, not just per catalog
entry. Each outcome records `adapter_probe_status`, a failure count, a bounded
error history and a temporary block (15 minutes by default). Blocked routes are
skipped by fallback chains; the block expires on its own and the next task
rechecks the route. Operators can recheck or change the cooldown from the UI or
via `GET/POST /v1/model-catalog/route-health`.

CRUD and selection are served by `GET/POST /v1/model-catalog`,
`PUT/DELETE /v1/model-catalog/{id}` and `PUT /v1/model-catalog/selection`
(admin-only). Tokens are encrypted at rest under `AGENTGRID_JWT_SECRET` (like
the Telegram token, with a different AAD) and never returned to the UI — only
`token_set` and a four-character tail. When an entry is saved, its token is
projected into the existing sealed per-node `adapter-env` channel
(`adapter = "*"`), so nodes receive it through the normal WS/poll path; the
model and base URL are attached to new tasks as `adapter_env_overrides` (or
`OpencodeOverride.model` for opencode adapters). Deleting an entry clears the
role selection and removes the delivered credential.

### Operator notifications (webhook / Telegram)

Set `AGENTGRID_NOTIFY_WEBHOOK` on the control plane and terminal task states
(completed / failed / awaiting review) push a best-effort notification:

- **Telegram** — `https://api.telegram.org/bot<token>/sendMessage?chat_id=<n>`
  sends the native Bot API shape (`chat_id` + human-readable status line, e.g.
  `❌ task failed 3f2a1b… — /show 3f2a1b`).
- **Generic JSON** — any other URL (e.g. `https://ntfy.sh/mytopic`) gets the
  raw `{"task_id","attempt_id","status","url"}` document.

### Telegram gateway (experimental)

`agentgrid-gateway` bridges a Telegram chat to the control-plane API so an
operator can drive the grid from a phone: `/nodes /tasks /approvals
/allow <id> /deny <id> /show <id> /cancel <id> /logs <id> /run <repo>
<adapter> <prompt...>`, plus plain-text messages routed to a chat session
(`/new <adapter> [repo]`). `/approvals` attaches an inline `✅ Allow /
❌ Deny` keyboard per pending entry — a tap answers the approval directly.
Auth is an allowlist of chat ids (`agentgrid-gateway allow <id>` after
`/start` shows your chat id); the allowlist file is re-read on every
message. `AGENTGRID_TELEGRAM_API` overrides the Bot API base for
self-hosted Bot API servers.

The bot token and admin chat ids can instead be configured in the web UI
(**Platform → Telegram**). Run the gateway with `--from-control-plane` and it
reads them from `GET /v1/integrations/telegram/client`; the UI-facing GET only
returns a boolean and the token's last four characters. The gateway refreshes
the config every 30 seconds (`--config-refresh-secs`), so saving in the UI
takes effect without a restart. This mode needs only an admin JWT — no
`--telegram` flag, no allowlist file, and no inbound port or firewall rule.
The token is encrypted at rest with a key derived from `AGENTGRID_JWT_SECRET`;
if that secret is rotated, re-enter the token in the UI.

The control plane can also supervise that process: **Start gateway / Stop
gateway** on the same page call `POST /v1/integrations/telegram/start|stop`,
and `GET .../status|logs` show the pid/start time and the child's log tail.
`Start the gateway automatically with the control plane` makes the HA leader
spawn it at boot. The binary defaults to `agentgrid-gateway` next to the CP
binary; override with `AGENTGRID_GATEWAY_BIN`, `AGENTGRID_GATEWAY_LOG` and
`AGENTGRID_GATEWAY_SERVER` if needed.

Telegram voice messages are downloaded by the gateway, sent to CP and
transcribed by a local speech-to-text model on a node; the resulting text is
fed into the selected input model as a normal chat turn. The STT catalog is
Handy-style: Whisper small/medium/large-v3/turbo, SenseVoice, Moonshine,
Parakeet and `ai-sage/GigaAM-v4` (Transformers/RNN-T). In Telegram, `/stt`
lists models, `/stt <id>` selects one for the chat, and `/stt setup` installs
its runtime on a node. The UI has the same catalog on the Telegram page and
allows adding any Hugging Face model id. Python venvs and HF weights live on
the node under `AGENTGRID_STT_ROOT` (gitignored).

The **Setup adapters on all nodes** action pushes the selected model's
OpenAI/Anthropic credentials to online nodes and, when checked, installs only
the chosen adapter's missing CLI (`dsh`, `opencode`, `claude`, `codex`, `pi`).
Aider is intentionally excluded. In Telegram, choosing an adapter in `/new`
triggers the same install for that adapter alone. Install commands are a fixed
allowlist — CP never runs arbitrary remote shell. Runtime token/env files
(`gateway.token`, `adapter-setup.env`, `agent-clis/`) are gitignored.

**Project directory:** the Telegram page selects one registered project
(repository) as the default; `/projects` lists them, `/project <name>` selects
one for a chat, and `/project new <name>` creates a fresh local git directory
under `AGENTGRID_PROJECT_ROOT` and registers it. New conversations for a chat
use that project, so all its work stays in one repository.

New Telegram chats use the web UI's **Input / front model** by default.
`/models` lists verified free models. In a direct chat, `/model <catalog-id>`
switches the next turn without clearing history. The active conversation keeps
its choice across gateway restarts. The gateway also uses that choice for
`/new` until it restarts. With `dsh` or `opencode`, each turn uses the catalog
endpoint for both the main and small models. Project chats use the role
settings under `/agents`.

### GitHub write-back (push + PR + issue comment)

A task created with `github_push: true` (issue webhook with the `agent` label,
or `ag issue run <N> --push`) makes the node push the agent branch to the
origin remote, open a PR and comment on the linked issue after a successful
finish. The node needs `AGENTGRID_GITHUB_TOKEN` (a GitHub PAT with repo +
PR write scope) — without it the attempt emits a
`github_writeback_skipped` log event and stays successful. Write-back is
best-effort: a push/PR failure never fails the task, it only emits a log
event. The token is used solely for the push URL and REST calls; it is never
logged, stored in git config, or forwarded to the adapter.

### Trust & ownership model

The control plane is the trust root. A node is only trusted for the attempt it
was assigned: every `/v1/node/attempts/*` mutation checks authenticated node
**ownership** of the target attempt (a foreign attempt yields `403`/`404`) and
a per-attempt **fencing token** (`X-AgentGrid-Fencing-Token`); a stale token from
a superseded attempt/lease yields `409`. A revoked node fails auth at
`require_node_auth`. See [`docs/decisions/threat-model.md`](docs/decisions/threat-model.md).

### Event delivery semantics

Node → control-plane events are **idempotent** (`ON CONFLICT (attempt_id,
sequence) DO NOTHING`) and **durable**: the node persists each event to an on-disk
outbox before sending, so a kill `-9` or CP outage does not lose in-flight
events; on reconnect the un-acked tail is replayed. Event batches are bounded
(`AGENTGRID_MAX_EVENT_BATCH` count, `AGENTGRID_MAX_EVENT_BATCH_KB` bytes), and
events for a terminal attempt are rejected. An assignment never
  double-delivers a task to two nodes (`WHERE status='queued'` CAS — true for
  both WS push and long-poll transports).

Since migration 0037 every event also carries a **global monotonic `ingest_id`**
(allocated from a single-row counter at ingest), so the SSE `id:`/`Last-Event-ID`
and the `after_ingest`/`limit` query params resume on a cursor that is ordered
**across attempts** — a retried attempt's seq-1 events always render after the
previous attempt's tail, never interleaved with it. Legacy `after_sequence`
clients and pre-0037 servers keep working (the field serde-defaults to 0).
`GET /v1/tasks` uses the same keyset idea: `after_created_at` + `after_id`
page through tasks in stable `(created_at, id)` order, with a server-side
`limit` cap.

Because the cursor is arrival order, the node guarantees that arrival order is
**ascending `sequence` within an attempt**: its three send paths (`flush`,
`flush_quick`, `drain_outbox`) are serialised against each other and each batch
is sorted before it is chunked. Without that, two overlapping sends could store
`4,5,6` before `1,2,3` and a reader paging by `ingest_id` would see a gap that
does not exist — the events are all there, just out of order.

The completion path is crash-safe too: the node records the full
`CompleteAttemptRequest` (exit code, commit, error code, resolved base, remote
HEAD snapshots, plan, provenance, pending artifacts) into a durable
`completions.jsonl` with atomic temp+rename+fsync, and replays it on startup if
the CP never acked — nothing is dropped on redelivery. The outbox has a global
spool quota (`AGENTGRID_OUTBOX_QUOTA_BYTES`/`_MB`, default 1 GiB) in addition to
the per-attempt cap, and corrupt spool lines are moved to a `quarantine/`
directory instead of being silently lost.

Produced artifacts (`changes.patch`, `validation.log`, raw adapter output) are
**staged into a durable local spool** (`AGENTGRID_DATA_DIR/artifact-spool/`)
before upload, so a CP outage mid-upload cannot lose them: the staged copy
survives the worktree cleanup and is retried on the next daemon startup. The
completion reports which artifacts are still owed (`pending_artifacts`).

### Artifact retention, backup, upgrade & rollback

- **Artifacts:** per-attempt under `AGENTGRID_ARTIFACT_ROOT/<attempt_id>/<name>`
  (default: `<directory of AGENTGRID_DB>/artifacts`);
  atomic upload (temp+rename) with server-side SHA-256 verification
  (client hash mismatch → 422). `cleanup_artifacts(<hours>)` drops the metadata
  row **and** the backing file, then removes now-empty attempt dirs. Upload size
  is capped (`AGENTGRID_MAX_ARTIFACT_MB`).
- **Storage GC:** `ag storage gc` (or `POST /v1/admin/storage-gc`) reconciles
  the artifact tree against the metadata table: orphan files (no row) are
  unlinked and dangling metadata rows (no file) pruned. `--dry-run` reports
  `orphan_files`/`orphan_bytes`/`metadata_without_file`/`free_mb` without
  deleting. `ag storage disk` shows free space.
- By default tasks have no total time limit. New stdout, stderr, tool,
  artifact or result events reset the one-hour inactivity timer. Status
  updates and heartbeats do not. Monitored assembly workers and integrators
  use the front monitor. A positive `timeout_secs` sets a fixed task limit.
  `AGENTGRID_DEFAULT_TASK_TIMEOUT_SECS` defaults to 0 and accepts a fixed
  default of 60–86400 seconds. The gateway also extends the answer wait
  when it receives progress.
- The control plane refuses new assignments below
  `AGENTGRID_DISK_CRITICAL_MB` (default 512 MiB) on its artifact volume.
  The node checks workspace and outbox space before launch. During execution
  and validation, checks range from 30 seconds with ample space to 250 ms
  near the critical floor. Rapid consumption shortens the interval. Heartbeat
  warnings wake the disk check early. Sudden bursts can still fill a disk
  between samples. Below
  `AGENTGRID_DISK_LOW_MB` (default 1024 MiB), it stops the attempt with
  `disk_low`. A full disk counts as zero free space. The node reserves 8 MiB
  when possible to persist completion reports after ENOSPC. It retries
  pending final reports every minute once the runner has exited.
- **Backup:** `VACUUM INTO '<path>'` on the SQLite DB; back up the DB file plus
  the `AGENTGRID_ARTIFACT_ROOT` tree.
- **Upgrade:** forward-only migrations run on startup (`sqlx::migrate`); restart
  the control plane after replacing the binary. A node re-enrolls only if its
  persisted credential is gone.
- **Rollback:** keep the pre-upgrade DB snapshot; a downgraded binary fails loud
  against a DB with newer migrations. See
  [`docs/upgrade-0.1.0-to-0.1.1.md`](docs/upgrade-0.1.0-to-0.1.1.md).

See `docs/decisions/0001-mvp-scope.md` (ADR) and `docs/decisions/threat-model.md`.

### Compatibility matrix

| Component | Requirement | Status |
|-----------|-------------|--------|
| OS | Linux only — x86_64 tier 1 (Ubuntu 24.04, Debian 12/13), aarch64 tier 2. No kernel < 5.10, 32-bit, big-endian, or NFS workspaces. | enforced |
| SQLite | bundled `libsqlite3-sys` (3.40+); WAL, `synchronous=NORMAL`, `busy_timeout=5000`. No system SQLite lib. | bundled |
| TLS | `rustls` only — no system OpenSSL. | enforced |
| Runtime deps | none required — no Docker/Node/Python/Java/external DB at runtime (Node.js only for building the web UI). | documented |
| Rust | edition 2021, stable toolchain. | enforced |
| Transport (node channel) | WebSocket default with long-poll fallback (`AGENTGRID_TRANSPORT=ws\|poll\|auto`); data plane over HTTP `/v1`. | as documented |
| Migrations | forward-only; downgrades fail loud against a newer-DB. | enforced |
| Release targets | `x86_64`/`aarch64`-`unknown-linux-musl` (statically linked — any distro) + `x86_64-gnu`, built against glibc 2.31 (Debian 11+, Ubuntu 20.04+) and gated by a glibc-ceiling check in `release.yml`. | in `release.yml` |

OpenAPI is not yet auto-generated; the `/v1` HTTP surface is documented inline in
`crates/control-plane/src/lib.rs` route declarations and `docs/decisions/`. A
hand-maintained OpenAPI 3.0 summary of the public surface lives at
[`docs/openapi.yaml`](docs/openapi.yaml). Track `#21` (Typed API errors /
OpenAPI) for the generated document.

## License

MIT — see [LICENSE](LICENSE).
