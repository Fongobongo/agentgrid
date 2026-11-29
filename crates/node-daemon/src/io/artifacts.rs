//! Durable artifact staging + upload to the control plane.
//!
//! The spool owns durability; this module only stages, uploads and removes
//! staged copies. Shared by the attempt runner and startup recovery.

use crate::artifact_spool;
use crate::io::send_with_retry;

/// Stage an artifact and upload it (idempotent; re-stages replace). On success
/// the staged copy is removed; on failure the staged file stays for the next
/// daemon startup retry (Hardening P1 item 11).
#[allow(clippy::too_many_arguments)]
pub async fn upload_if_exists(
    client: &reqwest::Client,
    server: &str,
    attempt_id: &str,
    name: &str,
    path: &std::path::Path,
    fence: &str,
    spool_root: &std::path::Path,
    max_artifact_size: u64,
) {
    // Stage into the durable spool first (idempotent; re-stages replace).
    let staged = match artifact_spool::stage(spool_root, attempt_id, name, path, max_artifact_size)
    {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("artifact {name} stage failed for {attempt_id}: {e}");
            return;
        }
    };
    // Check artifact size before upload (Hardening P1 item 11: limit size).
    let metadata = match tokio::fs::metadata(&staged).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("artifact {name} metadata failed for {attempt_id}: {e}");
            return;
        }
    };
    if metadata.len() > max_artifact_size {
        tracing::warn!(
            "artifact {name} for {attempt_id} exceeds max size ({} > {} bytes); skipping",
            metadata.len(),
            max_artifact_size
        );
        let _ = artifact_spool::remove(spool_root, attempt_id, name);
        return;
    }
    // Upload from the spool copy so a mid-upload daemon kill leaves the staged
    // file intact for the startup retry.
    let bytes = match tokio::fs::read(&staged).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("artifact {name} spool read failed for {attempt_id}: {e}");
            return;
        }
    };
    let media = artifact_media_type(name);
    // Hardening P1 item 11: send the server-computed hash so the CP can verify
    // the artifact arrived intact (client hash mismatch → 422).
    let sha = sha256_hex_bytes(&bytes);
    let mut post = client
        .post(format!(
            "{server}/v1/node/attempts/{attempt_id}/artifacts/raw"
        ))
        .header("x-artifact-name", name)
        .header("x-artifact-media-type", media)
        .header("x-artifact-sha256", sha.as_str());
    if !fence.is_empty() {
        post = post.header(agentgrid_common::FENCING_TOKEN_HEADER, fence);
    }
    match send_with_retry(post.body(bytes), 10).await {
        Ok(s) if s.is_success() => {
            let _ = artifact_spool::remove(spool_root, attempt_id, name);
        }
        Ok(s)
            if s == reqwest::StatusCode::CONFLICT
                || s == reqwest::StatusCode::PRECONDITION_FAILED =>
        {
            // Audit ND-8: a fencing rejection is TERMINAL — this writer is
            // stale (the attempt was reverted/reassigned), and no retry can
            // ever succeed. Startup recovery would re-send it with an empty
            // token (guaranteed to fail again for token-bearing attempts)
            // once per restart until the 24h orphan reaper deletes it, with
            // pending_artifacts advertising it the whole time. Drop it now.
            tracing::warn!(
                "artifact {name} for {attempt_id} fenced off by the CP ({s}); dropping staged copy"
            );
            let _ = artifact_spool::remove(spool_root, attempt_id, name);
        }
        Ok(s) => {
            tracing::warn!("artifact {name} upload got {s} for {attempt_id} (staged for retry)")
        }
        Err(e) => {
            tracing::warn!("artifact {name} upload failed: {e} (staged for retry)");
        }
    }
}

/// Best-effort content type for a known artifact name; unknown names fall back
/// to a binary-safe `application/octet-stream`.
fn artifact_media_type(name: &str) -> &'static str {
    match name {
        "changes.patch" => "text/x-diff",
        "validation.log" | "agent-raw-output.log" => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Hex SHA-256 of a byte slice (hardening P1 item 11: artifact upload
/// verification header).
fn sha256_hex_bytes(bytes: &[u8]) -> String {
    agentgrid_common::sha256_hex(bytes)
}
