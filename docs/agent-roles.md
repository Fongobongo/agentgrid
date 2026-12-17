# Specialized node agents (Stage 20)

A single "smart" model should not write code *and* check it in the same head.
A plan that says "implement the change, then verify it" dispatches two
different node agents:

| Workflow step role | Specialized role | Defaults |
| --- | --- | --- |
| `architect` | `architect` | plans, emits steps with a role and file list |
| `worker` | `programmer` | writable, runs the repo's validation command |
| `verifier` | `tester` | read-only, runs/regression-tests, reports defects |
| `reviewer` | `reviewer` | read-only, prioritised findings |
| `integrator` / `collector` | `integrator` / `collector` | merge / assemble |

The mapping is by role **name**, so an operator can replace a role's config
from the UI (`#/agent-roles`) or `PATCH /v1/agent-roles/{id}` without changing
a workflow definition. Six roles are seeded idempotently on first start.

A role carries:

- `system_prompt` — wins over the adapter-wide profile and is injected into
  `AGENTGRID_SYSTEM_PROMPT` / `AGENTS.md` (plus a pinned-skills brief).
- `pinned_skills` — named in the prompt; only these are made visible to the
  agent for the session.
- `mcp_server_ids` — subset of the CP MCP registry handed to `session/new`.
- `guard_allow` / `guard_deny` — per-attempt command guard, overriding the
  node-wide policy.
- `network_mode` / `read_only` — inherited by the task and the assignment.
- `adapter` / `model_id` — empty adapter inherits the step's adapter; an
  explicit model overrides the worker catalog default.

The control plane resolves all of this at task-create time and embeds the
whole config in the `Assignment.role` field, so the node never makes a second
request and cannot run a different config than the planner chose.

## Inspiration (starred repositories)

The role-file pattern comes from these repositories in the project owner's
GitHub stars:

- `DueGin/orca-ensemble` — lead agent plus members, each with its own CLI,
  model, workspace and brief; shared task board and peer review.
- `Orkas-AI/Orkas` — Commander plus specialist agents with their own memory,
  skills and tools, coordinated on a shared project.
- `jnMetaCode/agency-orchestrator` — hundreds of YAML roles, DAG execution,
  role → system prompt binding, skills per step.
- `omnigent-ai/omnigent`, `HKUDS/DeepCode` — planner/executor/critic splits.

None of these are vendored: this project implements the same idea natively on
top of its existing workflow engine, skill registry, MCP registry and command
guard.

## Per-worker model overrides

Default executor model is the `worker` selection (overridable per project and
per run). A plan step can request a different specialized worker by setting
its adapter to `role:<name>`, e.g.:

```yaml
- id: mockups
  prompt: "Design the landing page and produce a visual spec"
  role: worker
  adapter: role:designer
```

The named role's `model_id`, system prompt, skills, MCP subset and guard are
then applied to that step's task. `designer` is seeded by default; bind an
image-capable model to it (Settings → Roles, or `/agents model designer <id>`).
