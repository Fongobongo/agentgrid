//! Workflow store tests.

use super::*;

#[tokio::test]
async fn backup_round_trips() {
    let s = temp_store().await;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Hardened backup_to only accepts a plain file name and confines the
    // output to the data dir (parent of the artifact root).
    let name = format!("ag-backup-{stamp}.db");
    assert!(
        s.backup_to(std::env::temp_dir().join("evil.db").to_str().unwrap(),)
            .await
            .is_err(),
        "absolute paths must be rejected"
    );
    assert!(
        s.backup_to("../evil.db").await.is_err(),
        "path separators must be rejected"
    );
    let backup = s.artifact_root().parent().unwrap().join(&name);
    if backup.exists() {
        let _ = std::fs::remove_file(&backup);
    }
    s.backup_to(&name).await.unwrap();
    assert!(backup.exists(), "VACUUM INTO must create the backup file");
    // Re-opening the backup must succeed and yield a usable store.
    let reopened = Store::open(backup.to_str().unwrap()).await.unwrap();
    assert_eq!(reopened.user_count().await.unwrap(), 0);
    let _ = std::fs::remove_file(&backup);
}
#[tokio::test]
async fn cleanup_old_artifacts() {
    let s = temp_store().await;
    // FK-valid attempt (migration 0040) so the artifacts FK accepts rows.
    let (_node_id, _task_id) = seed_task_attempt(&s, "task-att1", "att-1").await;
    // Hardening P1 item 15: plant the backing files so we can assert the
    // reaped row's file is unlinked while the kept row's file survives.
    let old_path = s.artifact_path("att-1", "old.txt").unwrap();
    let new_path = s.artifact_path("att-1", "new.txt").unwrap();
    tokio::fs::create_dir_all(old_path.parent().unwrap())
        .await
        .unwrap();
    tokio::fs::write(&old_path, b"old").await.unwrap();
    tokio::fs::write(&new_path, b"new").await.unwrap();
    sqlx::query(
        "INSERT INTO artifacts (id, attempt_id, name, size_bytes, stored_at) VALUES (?,?,?,?,?)",
    )
    .bind("a-new")
    .bind("att-1")
    .bind("new.txt")
    .bind(3)
    .bind(now_iso())
    .execute(&s.pool)
    .await
    .unwrap();
    let old = iso_plus_secs(-(200 * 3600));
    sqlx::query(
        "INSERT INTO artifacts (id, attempt_id, name, size_bytes, stored_at) VALUES (?,?,?,?,?)",
    )
    .bind("a-old")
    .bind("att-1")
    .bind("old.txt")
    .bind(3)
    .bind(&old)
    .execute(&s.pool)
    .await
    .unwrap();
    let removed = s.cleanup_artifacts(168).await.unwrap();
    assert_eq!(removed, 1, "only the 200h-old artifact should be reaped");
    let remaining = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM artifacts")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(remaining, 1);
    // File-level invariant: the reaped artifact's file is gone; the kept
    // artifact's file survives.
    assert!(
        !tokio::fs::try_exists(&old_path).await.unwrap(),
        "reaped artifact file must be deleted"
    );
    assert!(
        tokio::fs::try_exists(&new_path).await.unwrap(),
        "kept artifact file must survive"
    );
}
#[tokio::test]
async fn log_artifact_stored_zstd_but_serves_logical_bytes() {
    // Plan 6.7: a compressible log upload stores `<name>.zst` on disk
    // (row flag set, size_bytes = UNCOMPRESSED length), the read path
    // decodes transparently, retention unlinks the .zst shape, and
    // storage_reconcile does not mistake the .zst file for an orphan.
    // Isolated DB dir: Store::open derives artifact_root from the DB's
    // parent, and the shared temp root legitimately holds other tests'
    // artifacts (which reconcile WOULD call orphans).
    let dir = std::env::temp_dir().join(format!("ag-zst-test-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let s = Store::open(dir.join("cp.db").to_str().unwrap())
        .await
        .unwrap();
    let (_node_id, _task_id) = seed_task_attempt(&s, "task-att-zst", "att-zst").await;
    let content = "spam spam agentgrid log line\n".repeat(400).into_bytes();
    let resp = s
        .save_artifact_bytes("att-zst", "big.log", &content, Some("text/plain"), None)
        .await
        .unwrap();
    assert_eq!(resp.size_bytes as usize, content.len());
    // On-disk shape: compressed, and smaller than the source.
    let zst = s
        .artifact_path("att-zst", "big.log")
        .unwrap()
        .with_file_name("big.log.zst");
    assert!(tokio::fs::try_exists(&zst).await.unwrap(), ".zst missing");
    let disk = tokio::fs::read(&zst).await.unwrap();
    assert!(
        disk.len() < content.len(),
        "zstd must actually shrink the log"
    );
    let flag: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT stored_compressed FROM artifacts WHERE attempt_id='att-zst' AND name='big.log'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(flag, 1);
    // Logical size served to APIs stays uncompressed.
    let size: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT size_bytes FROM artifacts WHERE attempt_id='att-zst' AND name='big.log'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(size as usize, content.len());
    // Read paths decode transparently.
    let got = s
        .read_artifact_bytes("task-att-zst", "big.log")
        .await
        .unwrap();
    assert_eq!(got.as_deref(), Some(content.as_slice()));
    // Reconcile: the .zst is live, not an orphan; no metadata drift.
    let (orphans, _ob, missing) = s.storage_reconcile(true).await.unwrap();
    assert_eq!(orphans, 0, "zst backing file must not read as orphan");
    assert_eq!(missing, 0);
    // Retention (far past cutoff) removes the .zst shape too.
    sqlx::query("UPDATE artifacts SET stored_at = ? WHERE attempt_id='att-zst'")
        .bind(iso_plus_secs(-(200 * 3600)))
        .execute(&s.pool)
        .await
        .unwrap();
    s.cleanup_artifacts(168).await.unwrap();
    assert!(
        !tokio::fs::try_exists(&zst).await.unwrap(),
        "retention must unlink the .zst backing file"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
#[tokio::test]
async fn plain_artifact_stays_uncompressed() {
    // Plan 6.7 floor: a binary/patch artifact (or an incompressible /
    // small log) keeps the plain on-disk shape — no decode cost, no flag.
    let s = temp_store().await;
    let (_node_id, _task_id) = seed_task_attempt(&s, "task-att-plain", "att-plain").await;
    let payload = vec![0u8; 64 * 1024];
    let noise: Vec<u8> = {
        let mut x: u32 = 0x9E3779B9;
        (0..payload.len())
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x as u8
            })
            .collect()
    };
    // High-entropy log under the 30% win floor → stays plain.
    s.save_artifact_bytes("att-plain", "noise.log", &noise, Some("text/plain"), None)
        .await
        .unwrap();
    let flag: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT stored_compressed FROM artifacts WHERE attempt_id='att-plain' AND name='noise.log'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(flag, 0);
    assert!(
        tokio::fs::try_exists(s.artifact_path("att-plain", "noise.log").unwrap())
            .await
            .unwrap()
    );
    // A patch is never a compression candidate.
    s.save_artifact_bytes(
        "att-plain",
        "changes.patch",
        b"diff --git a/x b/x\n+spam\n".repeat(64).as_slice(),
        Some("text/x-diff"),
        None,
    )
    .await
    .unwrap();
    let flag: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT stored_compressed FROM artifacts WHERE attempt_id='att-plain' AND name='changes.patch'",
    )
    .fetch_one(&s.pool)
    .await
    .unwrap();
    assert_eq!(flag, 0, "patches stay plain regardless of compressibility");
}
#[tokio::test]
async fn artifact_save_rejects_traversal_names() {
    let s = temp_store().await;
    // FK-valid attempt (migration 0040) so the rejected-name assertions
    // test the NAME guard, not the FK.
    let (_node_id, _task_id) = seed_task_attempt(&s, "task-trav", "att-trav").await;
    for bad in ["../x", "..", ".", "/etc/passwd", "a/b", "a\\b", "", "x\0y"] {
        let r = s
            .save_artifact(
                "att-trav",
                &UploadArtifactRequest {
                    name: bad.into(),
                    content: "x".into(),
                    ..Default::default()
                },
            )
            .await;
        assert!(r.is_err(), "traversal name {bad:?} should be rejected");
    }
    // A plain single-segment name is accepted.
    s.save_artifact(
        "att-trav",
        &UploadArtifactRequest {
            name: "ok.txt".into(),
            content: "ok".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
}
#[tokio::test]
async fn artifact_read_traversal_returns_none() {
    // Stage 2.2: a crafted read name must not escape the artifact root;
    // invalid names resolve to None (not found), not an error, so a 404 vs
    // 500 cannot leak whether an artifact exists.
    let s = temp_store().await;
    // Seed a task + attempt (FK-valid, migration 0040) so latest_attempt_id
    // resolves and the artifacts FK accepts the rows.
    let (_node_id, task_id) = seed_task_attempt(&s, "task-art", "att-art").await;
    s.save_artifact(
        "att-art",
        &UploadArtifactRequest {
            name: "real.txt".into(),
            content: "data".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        s.read_artifact(&task_id, "real.txt").await.unwrap(),
        Some("data".to_string()),
        "valid artifact reads back"
    );
    // No traversal name reaches the filesystem as an escape.
    for bad in ["../../../etc/passwd", "..", "/etc/passwd", "sub/dir/secret"] {
        assert_eq!(
            s.read_artifact(&task_id, bad).await.unwrap(),
            None,
            "traversal read {bad:?} must be None"
        );
    }
}
#[tokio::test]
async fn artifact_binary_round_trip_preserves_bytes_media_and_hash() {
    // Stage 2.2: non-UTF-8 artifacts (binary diffs, archives) must round trip
    // byte-for-byte through the binary-safe endpoint, with the stored media
    // type and caller-supplied hash read back unchanged.
    let s = temp_store().await;
    let (_node_id, task_id) = seed_task_attempt(&s, "task-bart", "att-bart").await;
    // 0xFF 0xFE 0x00 invalid as UTF-8; would be mangled by read_to_string.
    let bytes: &[u8] = &[0xFFu8, 0xFEu8, 0x00u8, 0x01u8, 0x02u8];
    let sha = sha256_bytes_hex(bytes);
    s.save_artifact_bytes("att-bart", "blob.bin", bytes, Some("image/png"), Some(&sha))
        .await
        .unwrap();
    assert_eq!(
        s.read_artifact_bytes(&task_id, "blob.bin").await.unwrap(),
        Some(bytes.to_vec()),
        "binary bytes must round trip unchanged"
    );
    let meta = s
        .read_artifact_meta(&task_id, "blob.bin")
        .await
        .unwrap()
        .expect("meta present");
    assert_eq!(meta.size_bytes, bytes.len() as i64);
    assert_eq!(meta.media_type.as_deref(), Some("image/png"));
    // Only the server-computed hash is stored (hardening P0), so it equals
    // the computed hash, not any client value — and for a correct hint it's identical.
    assert_eq!(meta.sha256.as_deref(), Some(sha.as_str()));
}
#[tokio::test]
async fn artifact_list_returns_names_and_meta_in_order() {
    // Plan 1.11 (#8): SDK `artifacts()` lists a task's artifact names +
    // metadata via `list_artifacts` (latest attempt only).
    let s = temp_store().await;
    let (_node_id, task_id) = seed_task_attempt(&s, "task-list", "att-list").await;
    s.save_artifact_bytes(
        "att-list",
        "changes.patch",
        b"diff --git a/x b/x",
        None,
        None,
    )
    .await
    .unwrap();
    s.save_artifact_bytes("att-list", "validation.log", b"all green\n", None, None)
        .await
        .unwrap();
    let list = s.list_artifacts(&task_id).await.unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].name, "changes.patch");
    assert_eq!(list[0].size_bytes, 18);
    assert_eq!(list[1].name, "validation.log");
    assert_eq!(list[1].size_bytes, 10);
    // A task with no attempts lists empty (no panic on missing latest).
    let other = s
        .create_task(&agentgrid_common::CreateTaskRequest {
            fallback_role: None,
            role_id: None,
            prompt: "x".into(),
            repository: "*".into(),
            adapter: "mock".into(),
            requested_node_id: None,
            timeout_secs: None,
            validation_command: None,
            base_commit: None,
            parent_acp_session_id: None,
            security_profile: None,
            network_mode: None,
            group_id: None,
            agent_id: None,
            consensus_group_id: None,
            consensus_member: None,
            opencode_override: None,
            adapter_env_overrides: Default::default(),
            github_push: false,
            github_repo: None,
            github_issue: None,
            github_base_ref: None,
            github_create: false,
            max_attempts: 1,
            retry_on_node_loss: None,
            consensus_mode: None,
            review_of: None,
            max_tokens: None,
            max_cost_cents: None,
        })
        .await
        .unwrap();
    assert!(s.list_artifacts(&other.id).await.unwrap().is_empty());
}
#[tokio::test]
async fn shared_context_round_trip_and_group_isolation() {
    // Plan 1.12 (#7): two attempts of one task group share a note via
    // set/get/list; a different group cannot see it.
    let s = temp_store().await;
    s.set_shared_context("grp-a", "module", "auth.rs")
        .await
        .unwrap();
    s.set_shared_context("grp-a", "convention", "tabs")
        .await
        .unwrap();

    // Second attempt (same group) reads what the first wrote.
    let v = s.get_shared_context("grp-a", "module").await.unwrap();
    assert_eq!(v.as_deref(), Some("auth.rs"));

    // List returns both, ordered by key.
    let all = s.list_shared_context("grp-a").await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0].key, "convention");
    assert_eq!(all[1].key, "module");

    // A different group starts empty (isolation).
    assert!(s.list_shared_context("grp-b").await.unwrap().is_empty());
    assert!(s
        .get_shared_context("grp-b", "module")
        .await
        .unwrap()
        .is_none());

    // Overwrite upserts; delete removes.
    s.set_shared_context("grp-a", "module", "auth2.rs")
        .await
        .unwrap();
    assert_eq!(
        s.get_shared_context("grp-a", "module")
            .await
            .unwrap()
            .as_deref(),
        Some("auth2.rs")
    );
    s.delete_shared_context("grp-a", "module").await.unwrap();
    assert!(s
        .get_shared_context("grp-a", "module")
        .await
        .unwrap()
        .is_none());

    // Invalid keys / groups are rejected, not silently stored.
    assert!(s
        .set_shared_context("grp-a", "bad key!", "x")
        .await
        .is_err());
    assert!(s.set_shared_context("../esc", "k", "x").await.is_err());
}
/// Hardening P0: a malformed attempt_id (traversal/separator) must never
/// reach a filesystem path join. save_artifact_bytes rejects it with
/// InvalidAttemptId before creating any directory.
#[tokio::test]
async fn save_artifact_rejects_traversal_attempt_id() {
    let s = temp_store().await;
    for bad in &["..", "../etc", "a/b", "a\\b", "a.b", "has space", ""] {
        let err = s
            .save_artifact_bytes(bad, "ok.txt", b"x", None, None)
            .await
            .expect_err("malformed attempt_id rejected");
        assert!(
            matches!(err, StoreArtifactError::InvalidAttemptId),
            "{bad:?} -> {err:?}"
        );
    }
    // The store rejected every malformed id at the boundary; no
    // traversal-target directory was created. (We assert the rejection
    // itself above; artifact_root may legitimately hold other test data,
    // so we do not assert emptiness.)
}
/// Hardening P0: a symlinked artifact directory must be rejected — a node
/// (or a prior compromise) must not redirect artifact writes outside root.
#[tokio::test]
async fn save_artifact_rejects_symlink_dir() {
    let s = temp_store().await;
    // Plant a symlink where the attempt dir would live, pointing outside.
    let real_id = "550e8400-e29b-41d4-a716-446655440000";
    let attempt_dir = s.artifact_root.join(real_id);
    tokio::fs::create_dir_all(&s.artifact_root).await.unwrap();
    let outside = std::env::temp_dir().join("ag-symlink-outside");
    tokio::fs::create_dir_all(&outside).await.unwrap();
    // Clean any symlink/dir left by a prior run so the test is repeatable.
    let _ = tokio::fs::remove_file(&attempt_dir).await;
    let _ = tokio::fs::remove_dir_all(&attempt_dir).await;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &attempt_dir).unwrap();
    let err = s
        .save_artifact_bytes(real_id, "ok.txt", b"x", None, None)
        .await
        .expect_err("symlinked attempt dir rejected");
    assert!(matches!(err, StoreArtifactError::Other(_)), "{err:?}");
    // The escape never reached the outside target.
    assert!(tokio::fs::read(outside.join("ok.txt")).await.is_err());
}

#[tokio::test]
async fn compressed_events_round_trip_and_remain_searchable() {
    use agentgrid_common::EventType;
    let s = temp_store().await;
    seed_task_attempt(&s, "t-codec", "a-codec").await;
    sqlx::query("UPDATE attempts SET status='running' WHERE id='a-codec'")
        .execute(s.pool())
        .await
        .unwrap();
    let payload = serde_json::json!({"text": "needle проверка ".repeat(512)});
    let req = IngestEventsRequest {
        events: [
            EventType::Stdout,
            EventType::Tool,
            EventType::Stderr,
            EventType::Status,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, kind)| IncomingEvent {
            sequence: i as u64 + 1,
            r#type: kind,
            payload: if i == 3 {
                serde_json::json!({"text":"small"})
            } else {
                payload.clone()
            },
        })
        .collect(),
    };
    s.ingest_events("a-codec", &req).await.unwrap();
    s.ingest_events("a-codec", &req).await.unwrap();
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM task_events WHERE typeof(payload)='blob' AND length(payload)<1024",
    )
    .fetch_one(s.pool())
    .await
    .unwrap();
    assert_eq!(n, 3);
    let events = s.get_events("t-codec", None, 0, None, None).await.unwrap();
    assert_eq!(events.len(), 4);
    for (event, expected) in events.iter().zip(&req.events) {
        assert_eq!(event.payload, expected.payload);
    }
    let hits = s.search_events("needle", None).await.unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].payload, payload.to_string());
    assert!(s
        .resume_digest("a-codec", "needle")
        .await
        .unwrap()
        .unwrap()
        .contains("проверка"));
    sqlx::query("UPDATE task_events SET payload='{}' WHERE sequence=1")
        .execute(s.pool())
        .await
        .unwrap();
    assert_eq!(s.search_events("needle", None).await.unwrap().len(), 2);
    sqlx::query("DELETE FROM task_events")
        .execute(s.pool())
        .await
        .unwrap();
    assert!(s.search_events("needle", None).await.unwrap().is_empty());
}
