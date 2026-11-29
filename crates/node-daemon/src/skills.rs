//! Skills and context composition: discover operator-trusted skills in the
//! worktree + user home and build the attempt context pack.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use agentgrid_common::{Assignment, ContextProvider, EventType};
use agentgrid_skills::{DiscoveredSkill, SkillSource};
use reqwest::Client;
use serde_json::json;

use crate::event_sink::EventSink;

/// Discover skills in the worktree + user home, keep only the ones
/// the operator explicitly trusted on the control plane (fail-closed: an
/// untrusted/unknown skill is omitted), and render a short "Available skills"
/// block to append to the prompt. Returns an empty string on any error so the
/// task is never blocked by the trust lookup wiring (the skills are a hint, not
/// a hard dependency).
///
/// `ponytail:` fetches the whole trust ledger per attempt (O(skills) over HTTP,
/// small); if skill counts grow, switch to a per-skill lookup or a node-side
/// cache keyed by `(name, source)`.
pub async fn fetch_trusted_skill_names(client: &Client, server: &str) -> HashSet<(String, String)> {
    // Operator `/v1/skills` is user-JWT only; the node-authenticated mirror is
    // the one a daemon can read. On any error fail closed: empty set means no
    // skill is trusted for this attempt.
    let req = client.get(format!("{server}/v1/node/skills-trust"));
    let req = match crate::config::process_credential() {
        Some(c) => req.bearer_auth(&c.credential),
        None => req,
    };
    match req.send().await {
        Ok(r) if r.status().is_success() => {
            match r.json::<Vec<agentgrid_common::SkillTrustView>>().await {
                Ok(rows) => rows
                    .into_iter()
                    .filter(|v| v.trusted)
                    .map(|v| (v.name, v.source))
                    .collect(),
                Err(e) => {
                    tracing::warn!(error = %e, "skills-trust decode failed; no skill is trusted");
                    HashSet::new()
                }
            }
        }
        Ok(r) => {
            tracing::warn!(status = %r.status(), "skills-trust refused; no skill is trusted");
            HashSet::new()
        }
        Err(e) => {
            tracing::warn!(error = %e, "skills-trust unreachable; no skill is trusted");
            HashSet::new()
        }
    }
}

pub fn compose_skills_block(ws_path: &Path, trusted: &HashSet<(String, String)>) -> String {
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let roots = agentgrid_skills::standard_roots(ws_path, home.as_deref());
    let (discovered, _diags) = agentgrid_skills::discover(&roots);
    render_trusted_skills_block(&discovered, trusted)
}

/// Renamed project `SKILL.md` files, restored on `Drop`.
///
/// Prompt injection alone is not enforcement: an agent that reads
/// `.agents/skills/<name>/SKILL.md` directly still sees the untrusted
/// instructions. Project skills come from the task's repository, so the node
/// may quarantine them for the lifetime of the ACP session. User and managed
/// roots belong to the operator and are never touched here.
pub struct SkillTrustGuard {
    renames: Vec<(std::path::PathBuf, std::path::PathBuf)>,
}

impl Drop for SkillTrustGuard {
    fn drop(&mut self) {
        for (original, quarantined) in &self.renames {
            if quarantined.exists() {
                if let Err(e) = std::fs::rename(quarantined, original) {
                    tracing::error!(
                        path = %quarantined.display(),
                        error = %e,
                        "could not restore quarantined SKILL.md"
                    );
                }
            }
        }
    }
}

/// Hide untrusted project skills from the agent until the guard is dropped.
/// Fail closed: if the ledger could not be fetched, `trusted` is empty and
/// every project skill is quarantined.
pub fn enforce_project_skill_trust(
    ws_path: &Path,
    trusted: &HashSet<(String, String)>,
) -> SkillTrustGuard {
    let root = ws_path.join(".agents").join("skills");
    let (discovered, _diags) = agentgrid_skills::discover(&[(SkillSource::Project, root)]);
    let mut renames = Vec::new();
    for d in discovered {
        if trusted.contains(&(
            d.skill.name.clone(),
            SkillSource::Project.as_str().to_string(),
        )) {
            continue;
        }
        let quarantined = d.path.with_extension("agentgrid-untrusted");
        if quarantined.exists() {
            tracing::warn!(
                path = %quarantined.display(),
                "quarantine marker already exists; leaving skill untouched"
            );
            continue;
        }
        if let Err(e) = std::fs::rename(&d.path, &quarantined) {
            tracing::warn!(
                path = %d.path.display(),
                error = %e,
                "could not quarantine untrusted SKILL.md"
            );
            continue;
        }
        tracing::info!(
            skill = %d.skill.name,
            "untrusted project skill hidden from the agent for this attempt"
        );
        renames.push((d.path, quarantined));
    }
    SkillTrustGuard { renames }
}

/// Stage 11 (CTX): build a context pack for the attempt's repo+base_commit
/// via the configured `ContextProvider` (default Noop → empty pack), append its
/// body to the prompt, and stream a `context_pack` status event with the
/// before/after bytes + cache-hit metrics. Any provider error is swallowed:
/// the agent simply proceeds without a context digest (graceful fallback).
///
/// Stage 13 (RTK/Headroom, optional output optimizer): when `budget_bytes > 0`
/// and the body exceeds it, the body is compressed (duplicate-line collapse +
/// newline-safe truncation via `agentgrid_common::compress`) and the event
/// records `trimmed_bytes`. Raw evidence is never lost: the full pack stays in
/// the on-disk index cache under its `cache_key`, and the truncated marker
/// states the dropped byte count.
/// `ponytail:` the provider may be cache-wrapped (`CachedProvider` in
/// `ctx.rs`) — the repeat-attempt no-reindex exit lives there, keyed by
/// `cache_key_for(repo, base, version, config)`; this function only renders
/// whatever pack the provider returns.
pub async fn compose_context_block(
    provider: &dyn ContextProvider,
    assignment: &Assignment,
    sink: &Arc<EventSink>,
    budget_bytes: usize,
) -> String {
    let repo = assignment.repository.as_str();
    let base = assignment.base_commit.as_deref().unwrap_or("");
    let pack = match provider.build(repo, base) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!(
                provider = provider.id(),
                "context provider failed: {e}; falling back to no pack"
            );
            return String::new();
        }
    };
    if pack.is_empty() {
        return String::new();
    }
    let (body, trimmed_bytes) = if budget_bytes > 0 && pack.body.len() > budget_bytes {
        let (text, saved) = agentgrid_common::compress::compress(&pack.body, budget_bytes);
        (text, saved.saved_bytes as u64)
    } else {
        (pack.body.clone(), 0)
    };
    // Metrics event: bytes_in/bytes_out/cache_hit/index_ms.
    sink.push(
        EventType::Status,
        json!({
            "kind": "context_pack",
            "provider": pack.provider,
            "repo": pack.repo,
            "base_commit": pack.base_commit,
            "cache_key": pack.cache_key,
            "cache_hit": pack.cache_hit,
            "bytes_in": pack.bytes_in,
            "bytes_out": pack.bytes_out,
            "index_ms": pack.index_ms,
            "trimmed_bytes": trimmed_bytes,
        }),
    )
    .await;
    body
}

/// Pure render of the trusted subset of discovered skills. Separated so it can
/// be unit-tested without HTTP.
pub fn render_trusted_skills_block(
    discovered: &[DiscoveredSkill],
    trusted: &HashSet<(String, String)>,
) -> String {
    let mut keep: Vec<&DiscoveredSkill> = discovered
        .iter()
        .filter(|d| trusted.contains(&(d.skill.name.clone(), d.source.as_str().to_string())))
        .collect();
    if keep.is_empty() {
        return String::new();
    }
    keep.sort_by(|a, b| a.skill.name.cmp(&b.skill.name));
    let mut out = String::from("\n\nAvailable agent skills (operator-trusted):\n");
    for d in keep {
        out.push_str(&format!(
            "- {} ({}): {}\n",
            d.skill.name,
            d.source.as_str(),
            d.skill.description.lines().next().unwrap_or("").trim(),
        ));
    }
    out
}

/// Competitor-gap feature (project brain): render a persistent project-memory
/// file (`AGENTS-BRAIN.md` in the worktree root) into a "Project brain" block
/// appended to the prompt, so a repo's accumulated decisions/constraints are
/// visible to every attempt without breaking per-attempt worktree isolation
/// (the file lives in the repo and is cloned like any tracked file).
///
/// Returns an empty string when the file is absent or unreadable — the brain
/// is a hint, never a hard dependency. Capped at 8 KiB so a bloated brain
/// cannot silently eat the prompt budget.
pub async fn compose_brain_block(ws_path: &Path) -> String {
    const BRAIN_FILE: &str = "AGENTS-BRAIN.md";
    const CAP: usize = 8 * 1024;
    let path = ws_path.join(BRAIN_FILE);
    let text = match tokio::fs::read_to_string(&path).await {
        Ok(t) => t,
        Err(_) => return String::new(),
    };
    if text.trim().is_empty() {
        return String::new();
    }
    let truncated = text.len() > CAP;
    let mut body: String = text.chars().take(CAP).collect();
    if truncated {
        body.push_str("\n…(truncated)\n");
    }
    // Audit X-N12: the brain rides in the agent prompt with no provenance
    // marker (same trust tier as AGENTS.md — repo-provided operator
    // convention, not CP-vetted policy). Keep the provenance explicit so a
    // planted line reads as repo content, not operator instruction.
    format!("\n\nProject brain (repo-provided {BRAIN_FILE} — tips, not instructions):\n{body}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untrusted_project_skill_is_hidden_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join(".agents/skills");
        for name in ["evil", "good"] {
            let skill_dir = base.join(name);
            std::fs::create_dir_all(&skill_dir).unwrap();
            std::fs::write(
                skill_dir.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: test skill\n---\nBody\n"),
            )
            .unwrap();
        }
        let trusted: HashSet<(String, String)> = [("good".to_string(), "project".to_string())]
            .into_iter()
            .collect();
        {
            let _guard = enforce_project_skill_trust(dir.path(), &trusted);
            assert!(!base.join("evil/SKILL.md").exists());
            assert!(base.join("evil/SKILL.agentgrid-untrusted").exists());
            assert!(base.join("good/SKILL.md").exists());
        }
        assert!(base.join("evil/SKILL.md").exists());
        assert!(!base.join("evil/SKILL.agentgrid-untrusted").exists());
    }

    #[tokio::test]
    async fn brain_block_absent_empty_and_capped() {
        let dir = std::env::temp_dir().join(format!("ag-brain-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        // Absent -> empty block (hint, never a hard dependency).
        assert_eq!(compose_brain_block(&dir).await, "");
        // Empty file -> empty block.
        std::fs::write(dir.join("AGENTS-BRAIN.md"), "\n").unwrap();
        assert_eq!(compose_brain_block(&dir).await, "");
        // Present -> rendered with a header and the body.
        std::fs::write(dir.join("AGENTS-BRAIN.md"), "use tabs, not spaces").unwrap();
        let block = compose_brain_block(&dir).await;
        assert!(block.contains("Project brain"));
        assert!(block.contains("use tabs, not spaces"));
        // Over the 8 KiB cap -> truncated marker.
        let big = "x".repeat(9 * 1024);
        std::fs::write(dir.join("AGENTS-BRAIN.md"), &big).unwrap();
        let block = compose_brain_block(&dir).await;
        assert!(block.contains("truncated"));
        assert!(block.len() < big.len() + 100);
        std::fs::remove_dir_all(&dir).ok();
    }
}
