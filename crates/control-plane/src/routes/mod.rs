//! HTTP route handlers, grouped by resource. Handlers stay thin:
//! auth (middleware/extensions) → validate → store call → response.

#[path = "internal/adapter_env.rs"]
pub mod adapter_env;
#[path = "internal/adapter_setup.rs"]
pub mod adapter_setup;
#[path = "internal/agents.rs"]
pub mod agents;
#[path = "internal/approvals.rs"]
pub mod approvals;
#[path = "internal/artifacts.rs"]
pub mod artifacts;
pub mod attempts;
#[path = "internal/conversations.rs"]
pub mod conversations;
pub mod cp_migration;
pub mod events;
#[path = "internal/join.rs"]
pub mod join;
#[path = "internal/learnings.rs"]
pub mod learnings;
#[path = "internal/model_catalog.rs"]
pub mod model_catalog;
pub mod maintenance;
pub mod nodes;
pub mod opencode;
pub mod profiles;
pub mod provision;
#[path = "internal/projects.rs"]
pub mod projects;
#[path = "internal/proxies.rs"]
pub mod proxies;
pub mod repositories;
#[path = "internal/roles.rs"]
pub mod roles;
pub mod shared_context;
#[path = "internal/stt.rs"]
pub mod stt;
#[path = "internal/telegram_integration.rs"]
pub mod telegram_integration;
pub mod tasks;
pub mod users;
pub mod webhooks;
pub mod workflows;

/// Hardening P2 item 20: keyset pagination query (`after_created_at` +
/// `after_id` cursor + server page cap). Shared by nodes/workflows/repos.
#[derive(Debug, Default, serde::Deserialize)]
pub struct WorkflowRunsQuery {
    #[serde(default)]
    pub after_created_at: Option<String>,
    #[serde(default)]
    pub after_id: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
}

/// Assemble the HTTP router. The route table is the public interface of this
/// module: callers get one `Router` and never need to know the individual
/// handlers, query shapes or pagination helpers behind it.
pub fn router(state: std::sync::Arc<crate::AppState>) -> axum::Router {
    axum::Router::new()
        .route("/health/live", axum::routing::get(crate::auth::health_live))
        .route(
            "/health/ready",
            axum::routing::get(crate::auth::health_ready),
        )
        // Plan 6.12 / 2.6: version info for doctor/smoke — public like the
        // health probes (it carries contract versions, no instance data).
        .route("/v1/version", axum::routing::get(maintenance::version_info))
        .route("/metrics", axum::routing::get(maintenance::metrics))
        .route(
            "/v1/tasks",
            axum::routing::post(tasks::create_task).get(tasks::list_tasks),
        )
        .route("/v1/tasks/{id}", axum::routing::get(tasks::show_task))
        .route("/v1/attempts/{id}", axum::routing::get(tasks::show_attempt))
        .route(
            "/v1/attempts/{id}/annotations",
            axum::routing::get(tasks::list_annotations).post(tasks::add_annotation),
        )
        .route(
            "/v1/attempts/{id}/rework",
            axum::routing::post(tasks::rework_attempt),
        )
        .route(
            "/v1/tasks/{id}/tags",
            axum::routing::get(tasks::list_task_tags),
        )
        .route(
            "/v1/tasks/{id}/tags/{tag}",
            axum::routing::post(tasks::add_task_tag).delete(tasks::remove_task_tag),
        )
        .route(
            "/v1/task-groups/{id}/context",
            axum::routing::get(shared_context::list_context),
        )
        .route(
            "/v1/task-groups/{id}/context/{key}",
            axum::routing::get(shared_context::get_context)
                .put(shared_context::set_context)
                .delete(shared_context::delete_context),
        )
        .route(
            "/v1/repos/{repo}/learnings",
            axum::routing::get(learnings::list_learnings).post(learnings::add_learning),
        )
        .route(
            "/v1/learnings/{id}/approve",
            axum::routing::post(learnings::approve_learning),
        )
        .route(
            "/v1/learnings/{id}",
            axum::routing::delete(learnings::delete_learning),
        )
        .route(
            "/v1/control-plane/migration/hosts",
            axum::routing::get(cp_migration::list_migration_hosts),
        )
        .route(
            "/v1/control-plane/migration",
            axum::routing::get(cp_migration::list_migrations).post(cp_migration::start_migration),
        )
        .route(
            "/v1/control-plane/migration/{id}",
            axum::routing::get(cp_migration::show_migration),
        )
        .route(
            "/v1/stt/models",
            axum::routing::get(stt::list_models).post(stt::add_model),
        )
        .route(
            "/v1/stt/models/{id}",
            axum::routing::delete(stt::remove_model),
        )
        .route(
            "/v1/stt/selection",
            axum::routing::get(stt::get_selection).put(stt::set_selection),
        )
        .route(
            "/v1/stt/setup",
            axum::routing::post(stt::setup_model),
        )
        .route(
            "/v1/stt/transcribe",
            axum::routing::post(stt::transcribe),
        )
        .route(
            "/v1/stt/chat/{chat_id}",
            axum::routing::get(stt::get_chat_model).put(stt::set_chat_model),
        )
        .route(
            "/v1/adapters/setup",
            axum::routing::post(adapter_setup::setup_adapters),
        )
        .route(
            "/v1/adapter-env",
            axum::routing::get(adapter_env::list_adapter_env).put(adapter_env::set_adapter_env),
        )
        .route(
            "/v1/adapter-env/{id}",
            axum::routing::delete(adapter_env::remove_adapter_env),
        )
        .route(
            "/v1/projects/selection",
            axum::routing::get(projects::get_selection).put(projects::set_selection),
        )
        .route(
            "/v1/projects/chat/{chat_id}",
            axum::routing::get(projects::get_chat_project).put(projects::set_chat_project),
        )
        .route(
            "/v1/projects/new",
            axum::routing::post(projects::new_project),
        )
        .route(
            "/v1/projects/{repository}/plans",
            axum::routing::get(projects::get_plans).put(projects::set_plans),
        )
        .route(
            "/v1/projects/{repository}/push-mode",
            axum::routing::get(projects::get_push_mode).put(projects::set_push_mode),
        )
        .route(
            "/v1/projects/{repository}/push-settings",
            axum::routing::get(projects::get_push_settings).put(projects::set_push_settings),
        )
        .route(
            "/v1/projects/{repository}/toolchains",
            axum::routing::get(projects::get_project_toolchains)
                .put(projects::set_project_toolchains),
        )
        .route(
            "/v1/projects/{repository}/models",
            axum::routing::get(projects::get_project_models),
        )
        .route(
            "/v1/projects/{repository}/models/{role}",
            axum::routing::put(projects::set_project_model),
        )
        .route(
            "/v1/projects/{repository}/prompt",
            axum::routing::get(projects::get_project_prompt)
                .put(projects::set_project_prompt),
        )
        .route(
            "/v1/projects/{repository}/env",
            axum::routing::get(projects::get_project_env)
                .put(projects::set_project_env)
                .delete(projects::delete_project_env),
        )
        .route(
            "/v1/model-catalog",
            axum::routing::get(model_catalog::list_catalog).post(model_catalog::create_entry),
        )
        .route(
            "/v1/model-catalog/selection",
            axum::routing::put(model_catalog::select_models),
        )
        .route(
            "/v1/model-catalog/fallbacks",
            axum::routing::get(model_catalog::list_fallbacks),
        )
        .route(
            "/v1/model-catalog/fallbacks/{role}",
            axum::routing::put(model_catalog::set_fallbacks)
                .delete(model_catalog::delete_fallbacks),
        )
        .route(
            "/v1/model-catalog/route-health",
            axum::routing::get(model_catalog::list_route_health),
        )
        .route(
            "/v1/model-catalog/route-health/{id}/recheck",
            axum::routing::post(model_catalog::recheck_route),
        )
        .route(
            "/v1/model-catalog/route-health/{id}/cooldown",
            axum::routing::post(model_catalog::set_route_cooldown),
        )
        .route(
            "/v1/model-catalog/probe-ok",
            axum::routing::get(model_catalog::probe_ok_models),
        )
        .route(
            "/v1/model-catalog/role/{role}",
            axum::routing::get(model_catalog::role_model),
        )
        .route(
            "/v1/model-catalog/check/settings",
            axum::routing::get(model_catalog::get_check_settings)
                .put(model_catalog::update_check_settings),
        )
        .route(
            "/v1/model-catalog/probe",
            axum::routing::post(model_catalog::probe_models),
        )
        .route(
            "/v1/model-catalog/check",
            axum::routing::post(model_catalog::run_check),
        )
        .route(
            "/v1/model-catalog/check/status",
            axum::routing::get(model_catalog::check_status),
        )
        .route(
            "/v1/model-catalog/discovered/{id}/add",
            axum::routing::post(model_catalog::add_discovered),
        )
        .route(
            "/v1/model-catalog/discovered/{id}",
            axum::routing::delete(model_catalog::dismiss_discovered),
        )
        .route(
            "/v1/model-catalog/{id}/activate",
            axum::routing::post(model_catalog::activate_entry),
        )
        .route(
            "/v1/model-catalog/{id}/reactivate",
            axum::routing::post(model_catalog::reactivate_model),
        )
        .route(
            "/v1/model-catalog/{id}",
            axum::routing::put(model_catalog::update_entry).delete(model_catalog::delete_entry),
        )
        .route(
            "/v1/integrations/telegram",
            axum::routing::get(telegram_integration::get_integration)
                .put(telegram_integration::update_integration),
        )
        .route(
            "/v1/integrations/telegram/client",
            axum::routing::get(telegram_integration::client_config),
        )
        .route(
            "/v1/integrations/telegram/start",
            axum::routing::post(telegram_integration::start_gateway),
        )
        .route(
            "/v1/integrations/telegram/stop",
            axum::routing::post(telegram_integration::stop_gateway),
        )
        .route(
            "/v1/integrations/telegram/status",
            axum::routing::get(telegram_integration::gateway_status),
        )
        .route(
            "/v1/integrations/telegram/logs",
            axum::routing::get(telegram_integration::gateway_logs),
        )
        .route(
            "/v1/proxies",
            axum::routing::get(proxies::list_proxies).post(proxies::add_proxy),
        )
        .route(
            "/v1/proxies/{id}",
            axum::routing::delete(proxies::remove_proxy),
        )
        .route(
            "/v1/agent-roles",
            axum::routing::post(roles::create_role).get(roles::list_roles),
        )
        .route(
            "/v1/agent-roles/{id}",
            axum::routing::get(roles::get_role)
                .patch(roles::update_role)
                .delete(roles::delete_role),
        )
        .route(
            "/v1/agents",
            axum::routing::post(agents::create_agent).get(agents::list_agents),
        )
        .route(
            "/v1/agents/{id}/actions",
            axum::routing::get(agents::agent_actions),
        )
        .route(
            "/v1/agents/{id}/tasks",
            axum::routing::post(agents::create_agent_task),
        )
        .route(
            "/v1/webhooks/github/issues",
            axum::routing::post(webhooks::github_issue_webhook),
        )
        .route(
            "/v1/webhooks/github/check_run",
            axum::routing::post(webhooks::github_check_run_webhook),
        )
        .route(
            "/v1/webhooks/github/pull_request",
            axum::routing::post(webhooks::github_pull_request_webhook),
        )
        .route("/v1/search", axum::routing::get(tasks::search_tasks))
        .route(
            "/v1/search/events",
            axum::routing::get(tasks::search_events),
        )
        .route(
            "/v1/tasks/{id}/events",
            axum::routing::get(events::get_events),
        )
        .route(
            "/v1/tasks/{id}/events/stream",
            axum::routing::get(events::events_stream),
        )
        .route("/v1/stream", axum::routing::get(events::changes_stream))
        .route(
            "/v1/tasks/{id}/cancel",
            axum::routing::post(tasks::cancel_task_handler),
        )
        .route(
            "/v1/tasks/{id}/retry",
            axum::routing::post(tasks::retry_task_handler),
        )
        .route(
            "/v1/tasks/{id}/eligibility",
            axum::routing::get(tasks::task_eligibility_handler),
        )
        .route(
            "/v1/approvals",
            axum::routing::get(approvals::list_approvals_handler),
        )
        .route("/v1/audit", axum::routing::get(nodes::list_audit_handler))
        .route(
            "/v1/approvals/{id}",
            axum::routing::get(approvals::get_approval_handler),
        )
        .route(
            "/v1/approvals/{id}/allow",
            axum::routing::post(approvals::allow_approval_handler),
        )
        .route(
            "/v1/approvals/{id}/deny",
            axum::routing::post(approvals::deny_approval_handler),
        )
        .route(
            "/v1/tasks/{id}/approvals",
            axum::routing::post(approvals::create_approval_for_task_handler),
        )
        // Competitor plan 1.1: pending patch-review approval lookup for the
        // diff review UI.
        .route(
            "/v1/tasks/{id}/review-approval",
            axum::routing::get(tasks::get_task_review_approval_handler),
        )
        .route(
            "/v1/auth/setup",
            axum::routing::post(crate::auth::auth_setup),
        )
        .route(
            "/v1/auth/login",
            axum::routing::post(crate::auth::auth_login),
        )
        .route(
            "/v1/auth/logout",
            axum::routing::post(crate::auth::auth_logout),
        )
        .route(
            // Protected like every other non-auth route: the UI probes this on
            // boot to restore a session from the HttpOnly cookie.
            "/v1/auth/me",
            axum::routing::get(crate::auth::auth_me),
        )
        .route(
            "/v1/users",
            axum::routing::get(users::list_users_handler).post(users::create_user_handler),
        )
        // Finding 7: the lifecycle an admin needs without touching SQLite.
        .route(
            "/v1/users/{name}",
            axum::routing::delete(users::delete_user_handler).patch(users::update_user_handler),
        )
        .route(
            "/v1/policy/evaluate",
            axum::routing::post(profiles::evaluate_policy),
        )
        .route(
            "/v1/skills",
            axum::routing::get(profiles::list_skills_trust_handler),
        )
        .route(
            "/v1/skills/{name}",
            axum::routing::get(profiles::get_skill_trust_handler),
        )
        .route(
            "/v1/skills/{name}/trust",
            axum::routing::post(profiles::trust_skill_handler),
        )
        .route(
            "/v1/skills/{name}/untrust",
            axum::routing::post(profiles::untrust_skill_handler),
        )
        .route(
            "/v1/mcp-servers",
            axum::routing::get(profiles::list_mcp_servers_handler)
                .post(profiles::create_mcp_server_handler),
        )
        .route(
            "/v1/mcp-servers/{id}",
            axum::routing::delete(profiles::delete_mcp_server_handler),
        )
        .route(
            "/v1/profiles",
            axum::routing::get(profiles::list_profiles_handler),
        )
        .route(
            "/v1/profiles/{id}",
            axum::routing::get(profiles::get_profile_handler),
        )
        .route(
            "/v1/profiles/{id}",
            axum::routing::post(profiles::create_profile_handler),
        )
        .route(
            "/v1/profiles/{id}/activate",
            axum::routing::post(profiles::activate_profile_handler),
        )
        .route(
            "/v1/admin/backup",
            axum::routing::post(maintenance::admin_backup),
        )
        .route(
            "/v1/admin/storage-gc",
            axum::routing::post(maintenance::storage_gc_handler),
        )
        .route("/v1/nodes", axum::routing::get(nodes::list_nodes))
        // The peer RPC surface (`/v1/ha/…`) needs the cluster token, which a
        // panel does not have. This is the same status for an operator: read
        // only, JWT-authenticated, and the only way to see peer liveness
        // without an ssh session.
        .route(
            "/v1/cluster/status",
            axum::routing::get(crate::ha::routes::cluster_status),
        )
        .route(
            "/v1/nodes/enrollment-token",
            axum::routing::post(nodes::create_enrollment_token),
        )
        // Provisioning from the panel. Its own namespace on purpose: under
        // `/v1/nodes/…` these would collide with `/v1/nodes/{id}` and
        // `/v1/nodes/{id}/opencode-profile` — one URL, two patterns — which the
        // OpenAPI linter calls ambiguous and matchit only settles by priority.
        .route(
            "/v1/provisioning",
            axum::routing::get(provision::provisioning_info),
        )
        .route(
            "/v1/node-installs",
            axum::routing::get(provision::list_installs).post(provision::start_install),
        )
        .route(
            "/v1/node-installs/{id}",
            axum::routing::get(provision::get_install).delete(provision::forget_install),
        )
        .route(
            "/v1/nodes/{id}",
            axum::routing::get(nodes::get_node).delete(nodes::revoke_node),
        )
        .route(
            "/v1/maintenance/update",
            axum::routing::post(nodes::update_pause),
        )
        .route(
            "/v1/nodes/{id}/drain",
            axum::routing::post(nodes::drain_node_handler),
        )
        .route(
            "/v1/nodes/{id}/rekey-token",
            axum::routing::post(nodes::create_rekey_token),
        )
        .route(
            "/v1/opencode-profiles",
            axum::routing::get(opencode::list_profiles),
        )
        .route(
            "/v1/opencode-profiles/{name}",
            axum::routing::get(opencode::get_profile)
                .put(opencode::upsert_profile)
                .delete(opencode::delete_profile),
        )
        .route(
            "/v1/opencode-profiles/{name}/rollback",
            axum::routing::post(opencode::rollback_profile),
        )
        .route(
            "/v1/opencode-profiles/{name}/assign-percent",
            axum::routing::post(opencode::assign_percent),
        )
        .route(
            "/v1/nodes/{id}/opencode-profile",
            axum::routing::post(opencode::assign_node_profile),
        )
        .route(
            "/v1/nodes/{id}/opencode-audit",
            axum::routing::get(opencode::list_audit),
        )
        .route(
            "/v1/node/opencode-config/active",
            axum::routing::get(opencode::get_active_config),
        )
        .route(
            "/v1/node/opencode-config/audit",
            axum::routing::post(opencode::record_audit),
        )
        .route(
            "/v1/node/skills-trust",
            axum::routing::get(opencode::node_skills_trust),
        )
        .route(
            "/v1/nodes/{id}/accounts/usage",
            axum::routing::get(nodes::node_account_usage),
        )
        .route(
            "/v1/repositories",
            axum::routing::post(repositories::create_repository)
                .get(repositories::list_repositories),
        )
        .route(
            "/v1/repositories/{id}",
            axum::routing::patch(repositories::update_repository).delete(repositories::delete_repository),
        )
        .route("/v1/node/enroll", axum::routing::post(nodes::enroll))
        // Pull-based join: the new host fetches the script, the installer and
        // the daemon from the control plane it is joining (ADR 0027 covers the
        // push direction, which needs ssh *to* the host). Unauthenticated on
        // purpose — see `crate::auth::node_route_is_public`.
        .route("/v1/node/join.sh", axum::routing::get(join::join_script))
        .route(
            "/v1/node/install.sh",
            axum::routing::get(join::install_script),
        )
        // The one line to paste on a host that cannot reach this control plane
        // directly: names a sibling's relay as the server, and records the
        // intent so the host stays visible if it never arrives.
        .route(
            "/v1/nodes/join-command",
            axum::routing::post(join::join_command),
        )
        .route("/v1/node/bundle", axum::routing::get(join::bundle_manifest))
        .route(
            "/v1/node/bundle/{name}",
            axum::routing::get(join::bundle_file),
        )
        .route("/v1/node/poll", axum::routing::post(events::poll))
        .route("/v1/node/ws", axum::routing::get(crate::ws::node_ws))
        .route("/v1/node/project-ids", axum::routing::get(repositories::project_ids))
        .route("/v1/node/heartbeat", axum::routing::post(nodes::heartbeat))
        .route(
            "/v1/node/attempts/{id}/cancel",
            axum::routing::get(attempts::attempt_cancel_handler),
        )
        .route(
            "/v1/node/attempts/{id}/events",
            axum::routing::post(attempts::ingest_events),
        )
        .route(
            "/v1/node/attempts/{id}/complete",
            axum::routing::post(attempts::complete_attempt),
        )
        .route(
            "/v1/node/attempts/{id}/ack",
            axum::routing::post(attempts::ack_attempt_handler),
        )
        .route(
            "/v1/node/attempts/{id}/begin_validate",
            axum::routing::post(attempts::begin_validate_handler),
        )
        .route(
            "/v1/node/attempts/{id}/session",
            axum::routing::post(attempts::create_agent_session_handler),
        )
        .route(
            "/v1/node/attempts/{id}/artifacts",
            axum::routing::post(artifacts::upload_artifact)
                .layer(axum::extract::DefaultBodyLimit::max(state.limits.artifact)),
        )
        .route(
            "/v1/node/attempts/{id}/artifacts/raw",
            axum::routing::post(artifacts::upload_artifact_raw)
                .layer(axum::extract::DefaultBodyLimit::max(state.limits.artifact)),
        )
        .route(
            "/v1/tasks/{id}/artifacts",
            axum::routing::get(artifacts::list_artifacts),
        )
        .route(
            "/v1/tasks/{id}/artifacts/{name}",
            axum::routing::get(artifacts::get_artifact),
        )
        .route(
            "/v1/node/tasks/{id}/artifacts/{name}",
            axum::routing::get(artifacts::get_artifact_node),
        )
        .route(
            "/v1/conversations",
            axum::routing::post(conversations::create_conversation)
                .get(conversations::list_conversations),
        )
        .route(
            "/v1/conversations/{id}",
            axum::routing::get(conversations::show_conversation)
                .delete(conversations::delete_conversation),
        )
        .route(
            "/v1/conversations/chat/{chat_id}",
            axum::routing::get(conversations::get_chat_conversation)
                .put(conversations::set_chat_conversation),
        )
        .route(
            "/v1/conversations/{id}/model",
            axum::routing::put(conversations::set_conversation_model),
        )
        .route(
            "/v1/conversations/{id}/history",
            axum::routing::post(conversations::record_conversation_message),
        )
        .route(
            "/v1/conversations/{id}/messages",
            axum::routing::post(conversations::append_conversation_message)
                .get(conversations::list_conversation_messages),
        )
        .route(
            "/v1/workflows",
            axum::routing::post(workflows::create_workflow).get(workflows::list_workflows),
        )
        .route(
            "/v1/workflows/{id}",
            axum::routing::get(workflows::show_workflow),
        )
        .route(
            "/v1/workflows/{id}/runs",
            axum::routing::post(workflows::create_workflow_run),
        )
        // One-button assembly: goal + options in, ephemeral architect
        // template + marked run out (admin-only by middleware).
        .route(
            "/v1/assembly",
            axum::routing::post(workflows::create_assembly_run),
        )
        .route(
            "/v1/assembly-series",
            axum::routing::post(workflows::start_series).get(workflows::lookup_series),
        )
        .route(
            "/v1/assembly-series/workers",
            axum::routing::get(workflows::assembly_workers),
        )
        .route(
            "/v1/assembly-series/reports",
            axum::routing::get(workflows::series_reports),
        )
        .route(
            "/v1/assembly-series/reports/{id}/ack",
            axum::routing::post(workflows::ack_series_report),
        )
        .route(
            "/v1/workflows/{id}/schedules",
            axum::routing::post(workflows::create_workflow_schedule)
                .get(workflows::list_workflow_schedules),
        )
        .route(
            "/v1/workflows/{id}/schedules/{sid}",
            axum::routing::delete(workflows::delete_workflow_schedule),
        )
        .route(
            "/v1/workflow-runs",
            axum::routing::get(workflows::list_workflow_runs),
        )
        .route(
            "/v1/workflow-runs/{id}",
            axum::routing::get(workflows::show_workflow_run),
        )
        .route(
            "/v1/workflow-runs/{id}/projection",
            axum::routing::get(workflows::workflow_run_projection),
        )
        .route(
            "/v1/workflow-runs/{id}/recovery",
            axum::routing::post(workflows::recover_assembly),
        )
        .route(
            "/v1/workflow-runs/{id}/tick",
            axum::routing::post(workflows::tick_workflow_run),
        )
        .route(
            "/v1/workflow-runs/{id}/plan",
            axum::routing::get(workflows::workflow_run_plan),
        )
        .route(
            "/v1/workflow-runs/{id}/approve-plan",
            axum::routing::post(workflows::approve_workflow_plan_handler),
        )
        .route(
            "/v1/workflow-runs/{id}/cancel",
            axum::routing::post(workflows::cancel_workflow_run_handler),
        )
        .merge(crate::ha::routes::data_router(state.clone()))
        // Finding 14: the ceiling used to be the artifact size (50 MiB) on
        // *every* route, including `/v1/auth/login` — an unauthenticated
        // caller could make the control plane buffer 50 MiB per request. The
        // default is now the largest non-artifact body we accept (an event
        // batch); the two artifact upload routes raise it to `artifact`.
        .layer(axum::extract::DefaultBodyLimit::max(
            state.limits.event_batch_bytes.max(state.limits.event),
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_user_auth,
        ))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::auth::require_node_auth,
        ))
        // Hardening P2 item 36: default security headers on every response
        // (Referrer-Policy + a restrictive Permissions-Policy). HSTS is opt-in
        // via AGENTGRID_HSTS=1 so a plain-HTTP-control-plane-terminated TLS at
        // a reverse proxy does not pin a self-signed cert. The per-route CSP
        // (set on the SPA shell + artifact responses) stays untouched.
        .layer(axum::middleware::from_fn(
            crate::middleware::security_headers_middleware,
        ))
        // Reachability is a diagnostic both ends have to be able to read: the
        // relay stamps the request, this echoes the count back so a host can
        // prove which path its request actually took.
        .layer(axum::middleware::from_fn(
            crate::middleware::echo_relay_hops,
        ))
        // Hardening P2 item 19/35: outermost layer so every log line inside a
        // request (auth, handler, store) carries a stable `request_id`. The
        // JSON formatter attaches the current span to each event, so the id is
        // correlatable across the whole request without per-handler plumbing.
        .layer(axum::middleware::from_fn(
            crate::middleware::request_id_middleware,
        ))
        // HA: a standby answers every non-health/HA route with 503 + leader
        // hint. Must run before auth so clients see "not leader", not 401.
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::ha::routes::leader_gate,
        ))
        .fallback(crate::middleware::spa_fallback)
        // Plan 6.6: response compression for payloads above 8 KiB (event
        // batches, task details, artifacts listings). Smaller responses
        // skip the CPU cost — most API calls are tiny JSON. Brotli only
        // (feature "compression-br"); Content-Encoding negotiated per
        // client Accept-Encoding. Node->CP event ingest is a request body,
        // not a response, so this targets the UI/CLI read paths.
        .layer(
            tower_http::compression::CompressionLayer::new()
                .compress_when(tower_http::compression::predicate::SizeAbove::new(8 * 1024)),
        )
        .with_state(state)
}
