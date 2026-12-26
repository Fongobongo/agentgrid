# ADR 0032: Front/brain assembly, hybrid watchdog, same-actor verifier

Status: accepted

## Context

ADR 0019/0020 gave one-button assembly: free-text goal → architect plan →
worker tasks on nodes → collector merge. Three gaps remained for unattended
runs: no cheap intake model, retries were purely deterministic, and the
post-merge check was not guaranteed to be the same actor that made the plan.

## Decision

1. **Two intake steps.** `POST /v1/assembly` builds an ephemeral template with
   a non-expandable `front` architect (cheap model, normalises the goal) and
   an `expandable` `arch` architect (smart model, emits the machine plan).
   Handoff is the existing orchestrator-mediated mailbox.
2. **Model selection is operator-owned.** No model name is hard-coded:
   `front_adapter`/`front_model` and `brain_adapter`/`brain_model` are run
   options. opencode uses the existing per-task `opencode_override`; every
   other adapter gets a per-task env override (`*_MODEL`, `*_BASE_URL`).
   Credential keys are rejected (ADR 0029), and the node repeats the guard.
3. **Hybrid watchdog.** `watchdog_after` defaults to 100 for new assemblies.
   Workers without an explicit step retry policy get one initial attempt and
   up to that many automatic retries on the same task. Zero disables this
   retry budget and escalation. Role fallback chains and explicit step
   policies retain their own budgets. After exhaustion, reception gets the error and the original
   prompt and must answer `RETRY: <corrected prompt>` or `ABORT: <reason>`.
   Unparseable answers block the run — never an implicit retry.
4. **Verifier is the brain.** With `post_merge_review`, the run appends a
   `verifier` step after the collector, pinned to the architect's node and
   resuming its ACP session with the same adapter/model config. A rejection
   carrying a machine repair plan appends repair worker steps plus a fresh
   verifier (same identity); the rejected verifier is `Skipped`, not `Failed`.
   Repair rounds are capped at 3.
5. **Proactive monitoring.** `monitor_interval_secs` (default 0 = off) makes
   the workflow ticker hand each long-running worker step to the cheap front
   model once per interval. Its compact verdict is `OK:` (no action),
   `RETRY: <corrected prompt>` (cancel the stuck worker, respawn with the
   corrected prompt) or `ABORT:` (block). All state transitions stay in the
   control plane; the model only recommends. Concurrent ticks use a CAS claim
   so no step gets two health-check tasks.
6. **Fail closed.** Unknown models, malformed plans, missing front verdicts,
   and an unavailable brain node leave the run `PlanReady`/`Blocked` for an
   operator — no silent fallback to a different model.

## Parallel work and publication

Workers start when their execution prerequisites succeed. For automatic
assemblies the control plane checks whether a plan with at least three
workers and no other roles permits only one execution order. If the draft
and the original prompt fit in 60,000 bytes, the architect gets one extra
pass to separate independent changes and assign shared checklist edits to
one dependent worker. A genuinely serial plan can stay serial. Manual
approval and already expanded workflows retain their original dependencies.

The system collector merges commits in topological order, breaking ties by
the declared plan position. Workers can finish in any order. The final
verifier publishes the reviewed tree. A series requiring separate pushes
still waits for the previous publication receipt before starting its next
assembly on the confirmed commit.

Production Compose sets `AGENTGRID_WORKER_MEMORY_MB=1024`. The control
plane divides available memory by this estimate and checks CPU headroom
before assigning more ordinary work. It subtracts occupied slots, preserves
the configured reception reservation and keeps existing hard admission
checks. A value of zero disables this additional forecast.
`AGENTGRID_WORKER_BUILD_JOBS=1` sets parallelism for Cargo, Rust tests,
Rayon, CMake and Go in worker assignments. Zero leaves those settings
alone. These estimates and build defaults do not enforce a memory ceiling.

## Consequences

- The full loop runs unattended: cheap intake → smart plan → heterogeneous
  workers → merge → smart self-review → bounded repair.
- Per-task env overrides widen model choice beyond opencode without weakening
  credential isolation; third-party providers ride the existing adapter env
  and profile machinery.
- Provider addresses/keys are managed in the new **Models** UI, backed by the
  existing sealed `/v1/adapter-env` store; secrets are never returned to the
  browser (only a fingerprint) and never stored in a run body.
- Proof: store tests for two-step templates, role config and the monitor
  claim/healthy path; common tests for verdict parsing/env validation;
  `tests/e2e/run-autoassembly.sh` extended with front + post-merge verifier.
