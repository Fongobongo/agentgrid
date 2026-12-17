//! Specialized agent roles (Stage 20). A role is the unit of agent
//! specialization: its own system prompt, pinned skills, MCP subset, command
//! guard and network policy. Roles are attached to tasks at create time and
//! shipped to the node inside the assignment, so the executor needs no extra
//! round-trip and cannot drift from the planner's decision.

use super::{is_safe_opaque_id, now_iso, Store};
use agentgrid_common::{
    AgentRole, AgentRoleCreate, AgentRolePatch, CreateTaskRequest, WorkflowRole,
};
use anyhow::Result;
use sqlx::Row;

fn decode_list(v: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(v).unwrap_or_default()
}

pub(crate) fn role_from_row(r: &sqlx::sqlite::SqliteRow) -> Result<AgentRole> {
    Ok(AgentRole {
        id: r.try_get("id")?,
        name: r.try_get("name")?,
        system_prompt: r
            .try_get::<Option<String>, _>("system_prompt")?
            .unwrap_or_default(),
        adapter: r
            .try_get::<Option<String>, _>("adapter")?
            .unwrap_or_default(),
        model_id: r.try_get::<Option<i64>, _>("model_id")?,
        pinned_skills: decode_list(
            &r.try_get::<String, _>("pinned_skills_json")
                .unwrap_or_else(|_| "[]".into()),
        ),
        mcp_server_ids: decode_list(
            &r.try_get::<String, _>("mcp_servers_json")
                .unwrap_or_else(|_| "[]".into()),
        ),
        guard_allow: r
            .try_get::<Option<String>, _>("guard_allow")?
            .unwrap_or_default(),
        guard_deny: r
            .try_get::<Option<String>, _>("guard_deny")?
            .unwrap_or_default(),
        network_mode: r
            .try_get::<Option<String>, _>("network_mode")?
            .unwrap_or_default(),
        read_only: r.try_get::<i64, _>("read_only").unwrap_or(0) != 0,
        enabled: r.try_get::<i64, _>("enabled").unwrap_or(0) != 0,
    })
}

impl Store {
    /// Register a specialized role. Names are path-safe so they can also be
    /// referenced from plan YAML (`role: programmer`).
    pub async fn create_role(&self, req: &AgentRoleCreate) -> Result<AgentRole> {
        let name = req.name.trim().to_string();
        if name.is_empty() || !is_safe_opaque_id(&name) {
            anyhow::bail!("role name must be non-empty alphanumeric/-/_");
        }
        if req.system_prompt.trim().is_empty() {
            anyhow::bail!("role system_prompt must not be empty");
        }
        let pinned = serde_json::to_string(&req.pinned_skills)?;
        let mcp = serde_json::to_string(&req.mcp_server_ids)?;
        self.write_one(
            sqlx::query(
                "INSERT INTO agent_roles (name, system_prompt, adapter, model_id, \
                 pinned_skills_json, mcp_servers_json, guard_allow, guard_deny, \
                 network_mode, read_only, enabled, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, ?)",
            )
            .bind(&name)
            .bind(&req.system_prompt)
            .bind(&req.adapter)
            .bind(req.model_id)
            .bind(&pinned)
            .bind(&mcp)
            .bind(&req.guard_allow)
            .bind(&req.guard_deny)
            .bind(&req.network_mode)
            .bind(req.read_only as i64)
            .bind(now_iso()),
        )
        .await?;
        self.get_role_by_name(&name)
            .await?
            .ok_or_else(|| anyhow::anyhow!("role {name} disappeared after insert"))
    }

    /// All roles, ordered by name (UI + planner catalogue).
    pub async fn list_roles(&self) -> Result<Vec<AgentRole>> {
        let rows = sqlx::query(
            "SELECT id, name, system_prompt, adapter, model_id, pinned_skills_json, \
             mcp_servers_json, guard_allow, guard_deny, network_mode, read_only, enabled \
             FROM agent_roles ORDER BY name",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(role_from_row).collect()
    }

    /// One role by numeric id.
    pub async fn get_role(&self, id: i64) -> Result<Option<AgentRole>> {
        let row = sqlx::query(
            "SELECT id, name, system_prompt, adapter, model_id, pinned_skills_json, \
             mcp_servers_json, guard_allow, guard_deny, network_mode, read_only, enabled \
             FROM agent_roles WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(role_from_row).transpose()
    }

    /// One role by name (planner mapping, CLI).
    pub async fn get_role_by_name(&self, name: &str) -> Result<Option<AgentRole>> {
        let row = sqlx::query(
            "SELECT id, name, system_prompt, adapter, model_id, pinned_skills_json, \
             mcp_servers_json, guard_allow, guard_deny, network_mode, read_only, enabled \
             FROM agent_roles WHERE name = ?",
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(role_from_row).transpose()
    }

    /// Partial update. Rebuilds the row from the current values merged with
    /// the patch so callers never need to resend the whole config.
    pub async fn update_role(&self, id: i64, patch: &AgentRolePatch) -> Result<Option<AgentRole>> {
        let Some(current) = self.get_role(id).await? else {
            return Ok(None);
        };
        let name = patch.name.as_ref().unwrap_or(&current.name).clone();
        if name.is_empty() || !is_safe_opaque_id(&name) {
            anyhow::bail!("role name must be non-empty alphanumeric/-/_");
        }
        let system_prompt = patch
            .system_prompt
            .as_ref()
            .unwrap_or(&current.system_prompt)
            .clone();
        let adapter = patch.adapter.as_ref().unwrap_or(&current.adapter).clone();
        let model_id = match patch.model_id {
            Some(v) => v,
            None => current.model_id,
        };
        let pinned = patch
            .pinned_skills
            .as_ref()
            .unwrap_or(&current.pinned_skills);
        let mcp = patch
            .mcp_server_ids
            .as_ref()
            .unwrap_or(&current.mcp_server_ids);
        let guard_allow = patch
            .guard_allow
            .as_ref()
            .unwrap_or(&current.guard_allow)
            .clone();
        let guard_deny = patch
            .guard_deny
            .as_ref()
            .unwrap_or(&current.guard_deny)
            .clone();
        let network_mode = patch
            .network_mode
            .as_ref()
            .unwrap_or(&current.network_mode)
            .clone();
        let read_only = patch.read_only.unwrap_or(current.read_only);
        let enabled = patch.enabled.unwrap_or(current.enabled);
        self.write_one(
            sqlx::query(
                "UPDATE agent_roles SET name = ?, system_prompt = ?, adapter = ?, model_id = ?, \
                 pinned_skills_json = ?, mcp_servers_json = ?, guard_allow = ?, guard_deny = ?, \
                 network_mode = ?, read_only = ?, enabled = ? WHERE id = ?",
            )
            .bind(&name)
            .bind(&system_prompt)
            .bind(&adapter)
            .bind(model_id)
            .bind(serde_json::to_string(pinned)?)
            .bind(serde_json::to_string(mcp)?)
            .bind(&guard_allow)
            .bind(&guard_deny)
            .bind(&network_mode)
            .bind(read_only as i64)
            .bind(enabled as i64)
            .bind(id),
        )
        .await?;
        self.get_role(id).await
    }

    /// Delete a role. Tasks that already reference it keep their embedded
    /// config on their assignments; `tasks.role_id` is cleared for clarity.
    pub async fn delete_role(&self, id: i64) -> Result<bool> {
        let mut tx = self.write_txn().await?;
        sqlx::query("UPDATE tasks SET role_id = NULL WHERE role_id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        let res = sqlx::query("DELETE FROM agent_roles WHERE id = ?")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(res.rows_affected() > 0)
    }

    /// Resolve the role attached to a task (if any).
    pub async fn role_for_task(&self, task_id: &str) -> Result<Option<AgentRole>> {
        let row = sqlx::query(
            "SELECT r.id, r.name, r.system_prompt, r.adapter, r.model_id, \
             r.pinned_skills_json, r.mcp_servers_json, r.guard_allow, r.guard_deny, \
             r.network_mode, r.read_only, r.enabled \
             FROM agent_roles r JOIN tasks t ON t.role_id = r.id WHERE t.id = ?",
        )
        .bind(task_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(role_from_row).transpose()
    }

    /// Resolve a workflow role to a specialized agent role. This is the
    /// bridge from "the brain split the work into a programmer and a tester"
    /// to two node agents with different prompts/skills/tools. The mapping is
    /// by name so operators can replace a role's config from the UI without
    /// touching workflow definitions.
    pub async fn role_id_for_workflow_role(&self, role: WorkflowRole) -> Result<Option<i64>> {
        let name = match role {
            WorkflowRole::Architect => "architect",
            WorkflowRole::Worker => "programmer",
            WorkflowRole::Reviewer => "reviewer",
            WorkflowRole::Verifier => "tester",
            WorkflowRole::Integrator => "integrator",
            WorkflowRole::Collector => "collector",
        };
        Ok(self
            .get_role_by_name(name)
            .await?
            .filter(|r| r.enabled)
            .map(|r| r.id))
    }

    /// Apply a task's `role_id` to the request: adapter, network mode and
    /// model config are resolved here; the rest of the role travels with the
    /// assignment. A disabled or missing role is a no-op (fail-open for
    /// availability, with the decision still visible in the audit trail).
    pub async fn apply_role(&self, req: &mut CreateTaskRequest) -> Result<()> {
        let Some(id) = req.role_id else {
            return Ok(());
        };
        let Some(role) = self.get_role(id).await? else {
            anyhow::bail!("unknown agent role {id}");
        };
        if !role.enabled {
            return Ok(());
        }
        if !role.adapter.is_empty() {
            req.adapter = role.adapter.clone();
        }
        if !role.network_mode.is_empty() {
            req.network_mode = Some(role.network_mode.clone());
        }
        if let Some(model_id) = role.model_id {
            if let Some(entry) = self.model_catalog_entry(model_id).await? {
                let (_, base_key, _) = entry.env_keys();
                let model_key = agentgrid_common::model_env_key(&req.adapter);
                // A role's explicit model wins over the worker default.
                req.adapter_env_overrides.remove(model_key);
                if let Some(o) = req.opencode_override.as_mut() {
                    o.model = None;
                }
                if !entry.base_url.is_empty() {
                    req.adapter_env_overrides
                        .insert(base_key.to_string(), entry.base_url.clone());
                }
                if req.adapter.starts_with("opencode") {
                    req.opencode_override
                        .get_or_insert_with(Default::default)
                        .model = Some(entry.model.clone());
                } else {
                    req.adapter_env_overrides.insert(
                        model_key.to_string(),
                        if matches!(
                            req.adapter.as_str(),
                            "omp" | "pi" | "dsh" | "codex" | "aider"
                        ) {
                            format!("{}/{}", entry.provider, entry.model)
                        } else {
                            entry.model.clone()
                        },
                    );
                }
            }
        }
        Ok(())
    }

    /// Seed the out-of-the-box role catalogue. Idempotent — operator edits
    /// are never overwritten because inserts are `OR IGNORE` on the unique
    /// name. This is what makes a plan's "write code, then check it" expand
    /// into two differently-configured agents without any setup.
    pub(crate) async fn seed_default_roles(&self) -> Result<()> {
        const DEFAULTS: &[(&str, &str, bool)] = &[
            (
                "architect",
                "You are the planning agent. Analyse the request, inspect the repository, and emit a concise, ordered plan. Each step must name a role (programmer, tester, reviewer) and the files it touches. Do not write production code yourself.",
                true,
            ),
            (
                "programmer",
                "You are the programming agent. Implement the requested change with minimal, idiomatic edits. Run the project's own validation/build command before claiming completion. Never weaken a test to make it pass, and report exactly what you changed and verified.",
                false,
            ),
            (
                "tester",
                "You are the testing agent. Independently verify the implementation against the acceptance criteria: run the existing suite, add focused regression tests where coverage is missing, and probe edge cases. You are read-only with respect to production source — report defects with file/line and a minimal reproduction instead of fixing them.",
                true,
            ),
            (
                "reviewer",
                "You are the code review agent. Review the diff for correctness, security, API compatibility and maintainability. Produce a prioritised list of findings with severity; approve only when nothing blocking remains. Do not apply your own fixes.",
                true,
            ),
            (
                "designer",
                "You are the design agent. Produce UI/UX and visual specifications, and use an image-capable model when inspecting or generating mockups.",
                false,
            ),
            (
                "integrator",
                "You are the integration agent. Merge completed worker changes in dependency order, resolve trivial conflicts, and keep the integrated tree buildable. Stop and report on semantic conflicts rather than guessing.",
                false,
            ),
            (
                "collector",
                "You are the project assembly agent. Combine upstream results into one coherent deliverable and prepare it for publication. Preserve every upstream change; never silently drop a step's output.",
                false,
            ),
        ];
        for (name, prompt, read_only) in DEFAULTS {
            sqlx::query(
                "INSERT OR IGNORE INTO agent_roles \
                 (name, system_prompt, adapter, model_id, pinned_skills_json, mcp_servers_json, \
                  guard_allow, guard_deny, network_mode, read_only, enabled, created_at) \
                 VALUES (?, ?, '', NULL, '[]', '[]', '', '', '', ?, 1, ?)",
            )
            .bind(name)
            .bind(prompt)
            .bind(*read_only as i64)
            .bind(now_iso())
            .execute(&self.pool)
            .await?;
        }
        Ok(())
    }
}
