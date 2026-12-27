#!/usr/bin/env bash
# Regression suite: every bug fixed in the dialogue history, in one command.
# Works with `cargo` on PATH, or falls back to the local rust docker setup.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TARGET_DIR="${AG_TARGET_DIR:-$HOME/ag-target}"
REGISTRY="${CARGO_HOME:-$HOME/cargo-registry}"

run() {
  if command -v cargo >/dev/null 2>&1; then
    (cd "$ROOT" && cargo "$@")
  else
    local cmd="cargo $*"
    sg docker -c "docker run --rm --dns 1.1.1.1 \
      -v $ROOT:/work -v $TARGET_DIR:/target \
      -v $REGISTRY:/usr/local/cargo/registry \
      -v ${CARGO_GIT_DIR:-$HOME/cargo-git}:/usr/local/cargo/git \
      -e CARGO_TARGET_DIR=/target -w /work rust:1.99.1 sh -c '$cmd'"
  fi
}

echo "== repository PATCH (main -> master, no re-register) =="
run test --locked -p agentgrid-control-plane --test api repos::repository_patch
echo "== /model applies to the live conversation (not only future /new) =="
run test --locked -p agentgrid-control-plane --lib conversation_model_tests
run test --locked -p agentgrid-gateway model_reply_says_whether_the_live_chat_switched
echo "== project environments + prompts + chat session switch/delete =="
run test --locked -p agentgrid-control-plane --lib project_chat_tests
run test --locked -p agentgrid-control-plane --lib project_prompt_reaches_the_assignment_and_can_be_cleared
run test --locked -p agentgrid-control-plane --lib project_models_fall_back_to_the_front_model
run test --locked -p agentgrid-gateway chat_id_resolves_index_uuid_and_prefix
echo "== agent subprocess PATH exposes the rust toolchain =="
run test --locked -p agentgrid-adapters child_path_keeps_daemon_path_and_adds_cargo_bin
echo "== project toolchains: whitelist and assignment delivery =="
run test --locked -p agentgrid-control-plane --lib project_toolchains_are_whitelisted_and_reach_the_assignment
run test --locked -p agentgrid-node-daemon toolchain::tests
echo "== provider identity spoofing (RooCode headers for agentrouter) =="
run test --locked -p agentgrid-common client_identity
echo "== DSH restores the RooCode identity for AgentRouter routes =="
run test --locked -p agentgrid-adapters --bin adapter-dsh
echo "== plan step can request a specialized worker role (role:<name>) =="
run test --locked -p agentgrid-control-plane --lib plan_step_can_request_a_specific_worker_role
echo "== explicit worker model applies in brain/executor runs =="
run test --locked -p agentgrid-control-plane --lib explicit_worker_model_overrides_the_node_default
echo "== input gate verdicts (sufficient / search / need info) =="
run test --locked -p agentgrid-common front_gate_verdicts
echo "== per-role fallback chains rotate a failed task to the next model =="
run test --locked -p agentgrid-control-plane --lib fallback_tests
echo "== route health: blocks, history and cooldown recheck =="
run test --locked -p agentgrid-control-plane --lib route_health_tests
run test --locked -p agentgrid-gateway chat_reply_ignores_model_fallback_audit_notes
echo "== task timeout is configurable, not hardcoded =="
run test --locked -p agentgrid-control-plane --lib timeout_tests
echo "== task role_id survives GET + list =="
run test --locked -p agentgrid-control-plane --test api task_role_id_round_trips
echo "== specialized roles (seed, workflow mapping, config on assignment) =="
run test --locked -p agentgrid-control-plane --lib roles_tests
echo "== no false silent-success note when HEAD did not move =="
run test --locked -p agentgrid-control-plane --test api verification_note_flags
echo "== scope-creep does not flag 'checksums.sh' =="
run test --locked -p agentgrid-control-plane --lib scope_scan
echo "== gateway: audit notes / voice errors / wizard / answer + progress timing =="
run test --locked -p agentgrid-gateway
run test --locked -p agentgrid-gateway answer_survives_a_final_empty_event_page
run test --locked -p agentgrid-gateway final_stdout_beats_earlier_progress_commentary
run test --locked -p agentgrid-gateway progress_notice_only_for_long_nonterminal_runs
run test --locked -p agentgrid-gateway wait_bound_follows_the_task_timeout_not_a_fixed_five_minutes
run test --locked -p agentgrid-gateway typing_action_body_and_which_messages_need_it
echo "== read-only intake and reviewed publication =="
run test --locked -p agentgrid-control-plane --lib -- front_gate_and_research assembly_publication_targets assembly_series_recovers project_plans_isolate
run test --locked -p agentgrid-node-daemon --bin agentgrid-node-daemon -- text_only_attempts reviewed_push_respects discover_plans_by_content
echo "== telegram gateway e2e (typing status + approvals + CP config) =="
run build --locked -p agentgrid-gateway -p agentgrid-control-plane --bin agentgrid-gateway --bin agentgrid-control-plane
if command -v cargo >/dev/null 2>&1; then
  BIN_DIR="${CARGO_TARGET_DIR:-$ROOT/target}/debug"
else
  BIN_DIR="$TARGET_DIR/debug"
fi
CARGO_TARGET_DIR="$(dirname "$BIN_DIR")" bash "$ROOT/tests/e2e/run-telegram-gateway.sh"
python3 "$ROOT/tests/e2e/telegram_ordered_plan.py" "$BIN_DIR/agentgrid-gateway"
python3 "$ROOT/tests/e2e/telegram_workers.py" "$BIN_DIR/agentgrid-gateway"
python3 "$ROOT/tests/e2e/telegram_typing.py" "$BIN_DIR/agentgrid-gateway"
python3 "$ROOT/tests/e2e/telegram_recovery.py" "$BIN_DIR/agentgrid-gateway"
python3 "$ROOT/tests/e2e/telegram_panel.py" "$BIN_DIR/agentgrid-gateway"
echo "== node: GigaAM installs torch =="
run test --locked -p agentgrid-node-daemon gigaam_runtime
echo "== DTO/SDK/OpenAPI contract parity =="
run test --locked -p agentgrid-control-plane --test contract
echo "ALL REGRESSIONS PASSED"
