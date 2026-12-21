# Adapter contract

An **adapter** is the bridge between agentgrid and a real coding agent
(Claude Code, opencode, …). It is a plain executable launched as a subprocess
by the node daemon; everything it reports travels as newline-delimited JSON
(NDJSON) on **stdout**. This document is complete enough to write a new
adapter from scratch.

## Discovery and probing

- Binary name: `adapter-<id>` on `$PATH`, where `<id>` is the adapter id with
  underscores replaced by dashes (`claude_code` → `adapter-claude-code`).
  The exception is `zeroshot`, a built-in cluster adapter backed by the
  container runtime.
- The daemon probes each configured adapter at startup by resolving the
  binary and running `adapter-<id> --version` (stdout, optional — a missing
  or non-standard version just yields `version = null`).
- A missing adapter marks the node **degraded**, not crashed. When the node
  runs a Docker sandbox, the daemon additionally checks the adapter binary
  exists inside the sandbox image.

## Invocation

```
adapter-<id> --prompt "<task prompt>"
```

- `cwd` is the per-attempt git worktree prepared by the daemon. The adapter
  should make all file changes relative to `cwd`.
- API keys and other secrets arrive through the environment, forwarded by the
  daemon from `AGENTGRID_ADAPTER_ENV` (e.g. `ANTHROPIC_API_KEY`). Never read
  them from files outside the worktree.
- `--version` must print a version string and exit 0 (used by the probe).

## Event stream (stdout)

One JSON object per line:

```json
{"type": "<event type>", "payload": { ... }}
```

| `type`        | Stored as | Payload fields                                   | Meaning |
|---------------|-----------|--------------------------------------------------|---------|
| `log`         | `stdout`  | `{"text": string}`                               | Free-form agent output / commentary. |
| `tool_call`   | `tool`    | `{"name": string, "input": object}` or `{"result": value}` | A tool invocation or its result. |
| `file_change` | `artifact`| adapter-defined (e.g. `{"path": string}`)        | A file the agent created/modified. |
| `progress`    | `metric`  | adapter-defined (e.g. token/cost counters)       | Metering / progress signals. |
| `result`      | `result`  | `{"text": string}`                               | Final answer. Emit once, near the end. |
| `error`       | `error`   | `{"text": string}`                               | Fatal failure description. |

Rules:

- `payload` is optional and defaults to `{}`.
- **Unknown `type` values are never fatal**: the daemon stores them as raw
  `stdout` log lines. A future format change degrades, it does not break.
- A non-JSON stdout line is likewise preserved as a raw log line.
- Write line-by-line and flush after each event — the daemon streams them
  live to the control plane.
- The daemon keeps the complete raw stdout as the `agent-raw-output.log`
  artifact regardless of parsing.
- Events flow through the daemon's secret redactor before upload; still, do
  not echo secrets into events.

## stderr

Anything on stderr is forwarded to the daemon log. Use it for diagnostics
(warnings, spawn errors), not for contract events.

## Exit codes

| Exit               | Daemon interpretation |
|--------------------|-----------------------|
| `0`                | attempt succeeded (unless a `result` event carried `is_error`) |
| non-zero           | attempt failed with `error_code = "agent_failed:exit <code>"` |
| killed by signal   | `error_code = "agent_failed:killed by <signal>"` (cancel/timeout path) |
| `127` (convention) | upstream agent binary not found / not spawnable |

## Cancellation and timeouts

- The daemon enforces the task `timeout_secs` itself and cancels by sending
  SIGTERM to the adapter's **process group**, then SIGKILL after a 10 s grace
  period. Adapters need no signal handling, but should spawn children in the
  same process group so the whole tree dies together.
- Do not detach children into new sessions; they will be orphaned on cancel.

## Safety knobs (hardening P0)

- `AGENTGRID_UNSAFE_UNATTENDED=1` — the only switch that may enable
  "skip interactive permissions / auto-run everything" flags
  (e.g. `--dangerously-skip-permissions` for Claude). **Default off.**
  The node daemon refuses to start with this set unless the operator also
  sets `AGENTGRID_I_UNDERSTAND_UNSAFE=1` (explicit acknowledgement).
- Per-adapter knobs (e.g. `AGENTGRID_OPENCODE_AUTO`) may also enable auto-run
  and are loudly warned; prefer the single unsafe knob behind a sandbox.
- In safe mode an unattended run is expected to block on the first
  interactive prompt; that is the safe default.

## Existing adapters

- `adapter-mock` — deterministic fake agent; used by all E2E tests.
- `adapter-claude` — wraps the Claude Code CLI headless
  (`claude -p … --output-format stream-json --verbose`), translates
  `assistant`/`user`/`result` stream-json messages into contract events;
  unknown lines fall through as `log`. Binary overridable via
  `AGENTGRID_CLAUDE_BIN`.
- `adapter-opencode` — same pattern for the opencode CLI.
- `adapter-dsh` — runs DeepSeek Harness' official `headless` profile with
  `--json`, translating committed text, tool, and final events. It uses a
  private temporary `DSH_HOME` for each attempt, so machine profile settings
  cannot override the assigned model or persist task sessions. Catalog model
  routes are passed through a temporary profile overlay and use the scoped
  `AGENTGRID_CATALOG_API_KEY`. The adapter disables DSH telemetry and
  DeepSeek session-log uploads for AgentGrid runs. Adapter setup installs the
  pinned `@deepseek-ai/dsh@0.2.1-rc.3` CLI and requires Node.js 24.9 or newer;
  a Docker image can bundle a chosen version with `--build-arg
  DSH_VERSION=<version>`. For project-chat tasks, DSH also accepts AgentGrid's
  generic `MODEL` route and the configured `OPENAI_BASE_URL`/`OPENAI_API_KEY`.
  AgentRouter routes are special: that gateway allowlists known coding-client
  `User-Agent` values, while DSH stamps its own attribution header on every
  request and discards a configured `user-agent`. For `agentrouter.org` /
  `agentrouter.ai` base URLs the adapter therefore uses the same
  `anthropic-messages` wire protocol and `/v1/messages` endpoint as the
  control-plane probe (dropping the catalog's trailing `/v1`), and preloads a
  small Node hook (via `NODE_OPTIONS --require`) that restores the same RooCode
  identity. It touches only AgentRouter requests and removes
  its own flag from `NODE_OPTIONS`/`execArgv` at preload time, so Node tools
  spawned later by the agent do not inherit it; unrelated options and other
  routes are preserved.
- `adapter-pi` — wraps [pi](https://pkggo.dev/pi.mjs.dev/pi) via
  `pi --mode json -p "<prompt>"`; translates the documented
  `JsonAgentSessionEvent` stream (tool_execution_start/end → `tool_call`,
  assistant `message_end` → `log`, `agent_end` → `result` + token `progress`).
  `AGENTGRID_PI_MODEL` / `AGENTGRID_PI_THINK`, `AGENTGRID_PI_BIN`. Pi has no
  bypass flag — gate nodes through sandboxes/policies as usual.
- `adapter-aider` — wraps [Aider](https://aider.chat) in unattended
  prompt mode (`aider -m "<prompt>"`). Output is plain text → the adapter
  surfaces the session as a transcript (`log` events); the edit trail stays
  in `changes.patch`. `AIDER_MODEL`/litellm envs (`OPENAI_API_KEY`,
  `OPENAI_BASE_URL`, `DEEPSEEK_API_KEY`, ...) reach the attempt either from
  node-local `AGENTGRID_ADAPTER_ENV` or CP-managed adapter-env
  (`ag adapter-env set aider OPENAI_API_KEY ...`).
  Known provider quirk: agentrouter only whitelists claude-cli / opencode
  user agents — aider's litellm client is blocked upstream (their policy,
  not the adapter's).
- `adapter-codex` — wraps the Codex CLI (`codex exec --json`), translating its
  `item.completed` / `turn.completed` events into contract events. Safe
  default is `--sandbox workspace-write`; `AGENTGRID_UNSAFE_UNATTENDED=1`
  switches to `--dangerously-bypass-approvals-and-sandbox`, mirroring the
  claude adapter's safety ladder. Binary overridable via
  `AGENTGRID_CODEX_BIN`; model via `CODEX_MODEL`.

### Using the OpenCode v2 daemon with DSH

The optional node proxy exposes one free route, `deepseek-v4.1-flash-free`.
The assigned adapter stays `dsh`. Each request runs the node user's
`opencode run --archived --agent ag-bridge` in a fresh temporary directory.
The CLI connects to its background service and starts it on demand.
The generated agent denies all host tool actions. The OpenCode service
can retain archived messages in its own local database. Use a dedicated
node account and treat that database as sensitive.

1. Install OpenCode v2 on the node's PATH. Check that `opencode models`
   includes `opencode/deepseek-v4.1-flash-free`.
2. Set `AGENTGRID_OPENCODE_PROXY_LISTEN` to a loopback address such as
   `127.0.0.1:19481`. Run the catalog probe on the same host. For Docker,
   the node mounts only the proxy socket into unrestricted DSH containers
   using this provider. A small Node.js relay inside the container forwards
   loopback connections to the socket. Restricted and offline containers
   never get that mount.
3. Set `AGENTGRID_OPENCODE_PROXY_TOKEN` to a random secret of at least
   32 characters in the node's protected environment and restart the node.
   The proxy is disabled when the listen setting is absent.
4. Add a free catalog entry with provider `opencode-local`, model
   `deepseek-v4.1-flash-free`, base URL `http://<address>:<port>/v1`
   and the proxy token. Activate the entry for sealed delivery to DSH.
   Verify the inference probe before adding it to the front fallback chain.
   Ensure every eligible node can reach the intended endpoint.

Both `GET /v1/models` and `POST /v1/chat/completions` require bearer
authentication. The proxy supports text messages, normal and SSE responses,
and automatic or disabled function selection. It translates a single JSON
function request into a declared DSH tool call. This is a prompt-based
translation. Tool results return in the next message history. Model sampling
parameters and arbitrary OpenAI extensions are not forwarded. Limits are
two concurrent completions, 120 seconds each, and 1 MiB per request.
Quota errors before the first text part return HTTP 429 so the normal
fallback policy can run. To disable, remove the route from the chain,
disable the catalog entry, unset both node variables and restart the node.

### Codex configuration ("configurator")

codex reads `$CODEX_HOME/config.toml` per attempt. CP-managed adapter env
covers credentials & home selection; the TOML profile itself is a node-local
file:

    # one-time on each node (or shipped by provisioning):
    mkdir -p /opt/agentgrid/codex-home
    cat >/opt/agentgrid/codex-home/config.toml <<'EOF'
    model = "glm-5.3"
    model_provider = "ar"
    [model_providers.ar]
    name = "agentrouter"
    base_url = "https://agentrouter.org/v1"
    env_key = "AR_KEY"
    wire_api = "responses"
    EOF

    # CP-managed push to every codex node:
    ag adapter-env set codex CODEX_HOME /opt/agentgrid/codex-home
    ag adapter-env set codex AR_KEY sk-...

codex 0.150+ requires the Responses API on custom providers; gateways that
only expose chat-completions (agentrouter today) will 404 — use the real
OpenAI endpoint, a proxy that speaks Responses, or a self-hosted provider
that supports it.

## Writing a new adapter: checklist

1. Executable named `adapter-<id>` supporting `--version` and
   `--prompt "<text>"`.
2. Emit NDJSON contract events on stdout; flush per line.
3. Gate any permission-bypass flag on `AGENTGRID_UNSAFE_UNATTENDED`
   (helper: `agentgrid_adapters::unsafe_unattended_from_env`); print the
   matching warning via `warn_unsafe`.
4. Keep children in the adapter's process group; exit non-zero on failure.
5. Add unit tests translating recorded samples of the upstream CLI output.
