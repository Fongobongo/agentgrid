#[path = "internal/compress.rs"]
pub mod compress;
#[path = "internal/contracts.rs"]
pub mod contracts;
pub mod deploy_env;
pub mod plans;
pub mod policy;
pub mod runtime_config;
#[path = "internal/seal.rs"]
pub mod seal;
pub mod workflow;
pub mod ws;
pub use deploy_env::{
    deploy_env_fail_closed, deploy_env_from_process, parse_deploy_env, DeployEnv,
};
pub use policy::{
    AutonomyLevel, BuiltinPolicyProvider, CommandPolicyProvider, PolicyDecision, PolicyError,
    PolicyVerdict, RiskClass,
};
pub use runtime_config::{RuntimeConfig, RuntimeConfigError};
pub use workflow::{
    assembly_architect_prompt, assembly_code_search_prompt, assembly_collector_prompt,
    assembly_front_gate_prompt, assembly_front_prompt, assembly_monitor_prompt,
    assembly_verifier_prompt, assembly_web_search_prompt, build_handoff_payload,
    compute_budget_usage, default_assembly_budget, default_watchdog_after, parse_front_verdict,
    parse_plan_steps, parse_retry_verdict,
    ratify_l4_schedule, render_handoff_block, AgentMessage, AgentMessageKind, AssemblyRequest,
    BudgetBreach, BudgetSnapshot, BudgetUsage, CreateWorkflowRequest, CreateWorkflowRunRequest,
    FrontVerdict, HandoffPackage, RetryVerdict, RoleRunStatus, StepProjection, WorkflowBudget,
    WorkflowProjection, WorkflowRole, WorkflowRun, WorkflowRunStatus, WorkflowRunWithSteps,
    WorkflowSchedule, WorkflowScheduleCreate, WorkflowStep, WorkflowStepRun, WorkflowStepStatus,
    WorkflowTemplate,
};

pub use contracts::*;

use serde::{Deserialize, Serialize};
pub mod approval;
pub mod client_identity;
pub mod cluster;
pub mod context;
pub mod mcp;
pub mod profile;
#[path = "internal/skills_trust.rs"]
pub mod skills_trust;
#[path = "internal/state_machine.rs"]
mod state_machine;
pub mod version;

pub use approval::{
    next_approval, ApprovalEvent, ApprovalStatus, ApprovalView, InvalidApprovalTransition,
};
pub use client_identity::{
    is_agentrouter_url, needs_roo_identity, provider_identity_headers, roo_identity_env,
    roo_identity_for_base_url, AGENTROUTER_HOSTS, ANTHROPIC_VERSION, ROO_REFERER, ROO_TITLE,
    ROO_USER_AGENT,
};
pub use cluster::{probe_decision, ClusterHandle, ClusterStep, ProbedExecutor};
pub use context::{cache_key_for, ContextError, ContextPack, ContextProvider, NoopContextProvider};
pub use mcp::{McpServer, McpServerCreate};
pub use profile::{ActivateProfile, AgentProfile, AgentProfileCreate, SecretRequirement};
pub use skills_trust::SkillTrustView;
pub use state_machine::{
    next_attempt_status, next_task_status, AttemptTransition, InvalidTransition, TaskTransition,
};
pub use version::{valid_version_req, version_matches_req};

mod dto;

#[cfg(test)]
mod tests;

pub use dto::*;
